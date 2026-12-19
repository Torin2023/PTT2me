//! Capture from microphone admission through asynchronous preparation.
use super::*;
use crate::audio::{AudioError, AudioRecorder};
use crate::audio_task::AudioPreparationTask;
use crate::constants::{MAX_CAPTURE_MS, RELEASE_GRACE_MS};

pub(super) struct CaptureRuntime {
    pub(super) recorder: AudioRecorder,
    pub(super) audio_preparation: AudioPreparationTask,
    pub(super) finish_timer: Option<ScheduledTimer>,
    pub(super) capture_limit_timer: Option<ScheduledTimer>,
}

impl CaptureRuntime {
    pub(super) fn new(notifier: EventNotifier) -> Self {
        Self {
            recorder: AudioRecorder::new(),
            audio_preparation: AudioPreparationTask::spawn_notified(notifier),
            finish_timer: None,
            capture_limit_timer: None,
        }
    }
}

impl Runtime {
    pub(super) fn start_capture(&mut self) {
        self.capture.audio_preparation.cancel();
        self.dictation_capture.begin();
        match capture_start_result_event(self.capture.recorder.start(), &self.hotkey_control) {
            Ok(()) => {
                remember_preparation_deadline(
                    &mut self.insertion.preparation_deadline,
                    crate::accessibility_preparation::prepare_focused_application(),
                );
                self.replace_capture_limit_timer(MAX_CAPTURE_MS);
                tracing::debug!(lifecycle = "capture_started");
            }
            Err(event) => {
                tracing::warn!(error_category = "microphone_start");
                self.dispatch(event);
            }
        }
    }

    pub(super) fn abort_capture(&mut self) {
        self.dictation_capture.abandon();
        self.capture.audio_preparation.cancel();
        self.cancel_finish_timer();
        self.cancel_capture_limit_timer();
        self.capture.recorder.abort();
        tracing::debug!(lifecycle = "capture_aborted");
    }

    pub(super) fn finish_capture_after(&mut self, delay_ms: u64) {
        self.cancel_capture_limit_timer();
        if delay_ms == 0 {
            self.finish_capture();
        } else {
            debug_assert_eq!(delay_ms, RELEASE_GRACE_MS);
            self.replace_finish_timer(delay_ms);
        }
    }

    pub(super) fn finish_capture(&mut self) {
        self.cancel_finish_timer();
        if self.controller.status() != &AppStatus::Recognizing {
            return;
        }
        let Some(generation) = self.dictation_capture.expect_preparation() else {
            return;
        };
        match self.capture.recorder.finish() {
            Ok(capture) => {
                if let Err(error) = self.capture.audio_preparation.submit(generation, capture) {
                    tracing::warn!(error_category = "audio_preparation_submit", error = ?error);
                    self.dispatch(AppEvent::CaptureFailed);
                }
            }
            Err(_) => {
                tracing::warn!(error_category = "microphone_stop");
                self.dispatch(AppEvent::CaptureFailed);
            }
        }
    }

    pub(super) fn drain_audio_preparation(&mut self) -> bool {
        let Some(prepared) = self.capture.audio_preparation.poll_one() else {
            return false;
        };
        if let Some(prepared) = prepared {
            if !self
                .dictation_capture
                .accept(prepared.generation, self.controller.status())
            {
                return true;
            }
            tracing::debug!(
                native_sample_count = prepared.native_sample_count,
                sample_count = prepared
                    .result
                    .as_ref()
                    .ok()
                    .and_then(Option::as_ref)
                    .map_or(0, Vec::len),
                elapsed_ms = prepared.elapsed.as_millis() as u64,
                lifecycle = "capture_prepared"
            );
            performance_diagnostics::log(
                performance_diagnostics::AUDIO_PREPARATION,
                prepared.elapsed,
                if prepared.result.is_ok() {
                    "ok"
                } else {
                    "error"
                },
            );
            if let Err(error) = &prepared.result {
                tracing::warn!(error_category = "audio_preparation", error = ?error);
            }
            self.dispatch(super::capture_result_event(prepared.result));
        }
        true
    }

    fn replace_finish_timer(&mut self, delay_ms: u64) {
        cancel_timer(&self.run_loop, &mut self.capture.finish_timer);
        self.capture.finish_timer = Some(ScheduledTimer::new(
            &self.run_loop,
            self.timer_events.clone(),
            self.notifier.clone(),
            TimerKind::FinishCapture,
            delay_ms,
        ));
    }

    fn replace_capture_limit_timer(&mut self, delay_ms: u64) {
        cancel_timer(&self.run_loop, &mut self.capture.capture_limit_timer);
        self.capture.capture_limit_timer = Some(ScheduledTimer::new(
            &self.run_loop,
            self.timer_events.clone(),
            self.notifier.clone(),
            TimerKind::CaptureLimit,
            delay_ms,
        ));
    }

    pub(super) fn cancel_finish_timer(&mut self) {
        cancel_timer(&self.run_loop, &mut self.capture.finish_timer);
    }

    pub(super) fn cancel_capture_limit_timer(&mut self) {
        cancel_timer(&self.run_loop, &mut self.capture.capture_limit_timer);
    }
}

pub(super) fn capture_start_result_event(
    result: Result<(), AudioError>,
    control: &HotkeyControl,
) -> Result<(), AppEvent> {
    result.map_err(|_| {
        control.guard_pending_release_after_capture_failure();
        AppEvent::CaptureFailed
    })
}

pub(crate) fn capture_result_event<E>(result: Result<Option<Vec<f32>>, E>) -> AppEvent {
    match result {
        Ok(samples) => AppEvent::AudioReady(samples),
        Err(_) => AppEvent::CaptureFailed,
    }
}
