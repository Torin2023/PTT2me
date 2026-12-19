//! Orderly quit and post-run cleanup of the pinned application owner.
use super::*;

pub(super) const ASR_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Default)]
pub(super) struct AsrShutdown {
    pub(super) started: Option<Instant>,
    failure_reported: bool,
}
impl AsrShutdown {
    pub(super) fn begin(&mut self, now: Instant) -> bool {
        if self.started.is_some() {
            return false;
        }
        self.started = Some(now);
        true
    }
    pub(super) fn report_failure(
        &mut self,
        now: Instant,
        cleaned: bool,
        cleanup_failed: bool,
    ) -> bool {
        if cleaned || self.failure_reported {
            return false;
        }
        if cleanup_failed
            || self
                .started
                .is_some_and(|start| now.saturating_duration_since(start) >= ASR_SHUTDOWN_TIMEOUT)
        {
            self.failure_reported = true;
            return true;
        }
        false
    }
}

/// Completes shutdown after the application's outer run loop has returned.
/// Borrow only the pinned allocation's owner handle across callback pumping:
/// no `&mut Runtime` (including one nested in `Pin`) may span a nested run loop
/// that can invoke the event source through its stored Runtime pointer.
pub fn finish_after_run(owner: &mut Pin<Box<Runtime>>) {
    let source = owner.as_ref().event_source.clone();
    pump_until_cleanup_guarded(
        owner,
        || source.suspend(),
        Runtime::shutdown_after_run_step,
        || {
            CFRunLoop::run_in_mode(
                unsafe { core_foundation::runloop::kCFRunLoopDefaultMode },
                Duration::from_millis(20),
                true,
            );
        },
    );
}

/// Every pointee borrow is created for one step and ends when that call returns.
/// The higher-ranked step returns only a boolean, so it cannot retain its
/// temporary `Pin<&mut T>` for use while the following pump invokes callbacks.
/// The outer function retains only a reference to the stable owner handle.
#[cfg(test)]
pub(super) fn pump_until_cleanup<T>(
    owner: &mut Pin<Box<T>>,
    mut step: impl for<'access> FnMut(Pin<&'access mut T>) -> bool,
    mut pump: impl FnMut(),
) {
    pump_until_cleanup_guarded(owner, || (), &mut step, &mut pump);
}

pub(super) fn pump_until_cleanup_guarded<T, G>(
    owner: &mut Pin<Box<T>>,
    mut guard: impl FnMut() -> G,
    mut step: impl for<'access> FnMut(Pin<&'access mut T>) -> bool,
    mut pump: impl FnMut(),
) {
    loop {
        let complete = {
            let _guard = guard();
            step(owner.as_mut())
        };
        if complete {
            return;
        }
        pump();
    }
}

// Retire foreground work before stopping producers. Their already queued
// completions and keyboard markers must not publish text or reopen an update.
fn discard_pending_dictation(
    capture: &mut DictationCapture,
    asr_generation: &mut Option<u64>,
    queue: &mut InsertionQueue,
    preflight: &mut HotkeyPreflight,
) {
    capture.abandon();
    *asr_generation = None;
    queue.0 = None;
    *preflight = HotkeyPreflight::default();
}

impl Runtime {
    pub(super) fn begin_shutdown(&mut self) {
        if !self.asr_shutdown.begin(Instant::now()) {
            return;
        }
        self.menu_readiness.set_ready(false);
        discard_pending_dictation(
            &mut self.dictation_capture,
            &mut self.recognition.generation,
            &mut self.insertion.queue,
            &mut self.preflight,
        );
        self.capture.audio_preparation.stop();
        self.capture.recorder.abort();
        self.hotkey.take();
        self.cancel_finish_timer();
        self.cancel_capture_limit_timer();
        cancel_timer(&self.run_loop, &mut self.permissions.timer);
        cancel_timer(&self.run_loop, &mut self.updater_timer);
        cancel_timer(&self.run_loop, &mut self.error_timer);
        cancel_timer(&self.run_loop, &mut self.insertion.timer);
        if self.insertion.restore_pending().is_err() {
            tracing::warn!(error_category = "pasteboard_restore_on_shutdown");
        }
        self.recognition.cancel_watchdog(&self.run_loop);
        self.recognition.task.stop();
    }

    pub(super) fn try_orderly_quit(&mut self) {
        if self.asr_shutdown.started.is_none()
            && self
                .orderly_quit
                .take_if_ready(self.controller.status(), self.clipboard_busy())
        {
            self.begin_shutdown();
        }
        if self.asr_shutdown.started.is_none() {
            return;
        }
        let cleaned = self.recognition.task.cleanup_complete();
        if self.asr_shutdown.report_failure(
            Instant::now(),
            cleaned,
            self.recognition.task.cleanup_failed(),
        ) {
            tracing::error!(error_category = "asr_shutdown_cleanup_pending");
        }
        if cleaned {
            #[cfg(feature = "test-support")]
            if self.fixture_focus.is_some() {
                return; // The isolated runner owns the report and process exit.
            }
            let mtm = unsafe { MainThreadMarker::new_unchecked() };
            let application = NSApplication::sharedApplication(mtm);
            unsafe { application.terminate(None) };
        }
    }

    /// One scoped pointee access for the owner-handle shutdown pump. This
    /// function never explicitly pumps callbacks. Native restoration may pump;
    /// the owner-handle caller holds the shared source guard for that interval.
    pub(super) fn shutdown_after_run_step(self: Pin<&mut Self>) -> bool {
        let runtime = unsafe { self.get_unchecked_mut() };
        runtime.begin_shutdown();
        runtime.refresh_asr_watchdog();
        let cleaned = runtime.recognition.task.cleanup_complete();
        if runtime.asr_shutdown.report_failure(
            Instant::now(),
            cleaned,
            runtime.recognition.task.cleanup_failed(),
        ) {
            tracing::error!(error_category = "asr_shutdown_cleanup_pending");
        }
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_discards_both_outcomes_before_the_keyboard_boundary() {
        let mut capture = DictationCapture::default();
        capture.begin();
        let generation = capture.expect_preparation().unwrap();
        assert!(capture.accept(generation, &AppStatus::Recognizing));
        let mut asr_generation = Some(generation);
        assert!(capture.accept_recognition(asr_generation.take()));
        let mut preflight = HotkeyPreflight::default();
        let marker = preflight.marker();
        preflight.await_paste(marker, generation, PasteOutcome::Delivered);
        assert!(preflight
            .defer_restore(
                generation,
                PasteOutcome::Restored(Err(InsertError::PasteboardRestore))
            )
            .is_none());
        discard_pending_dictation(
            &mut capture,
            &mut asr_generation,
            &mut InsertionQueue::default(),
            &mut preflight,
        );
        assert!(preflight.take_paste(marker).is_none());
    }

    #[test]
    fn shutdown_invalidates_late_audio_recognition_and_keyboard_markers() {
        for phase in [
            CapturePhase::Recording,
            CapturePhase::Preparing,
            CapturePhase::Submitted,
            CapturePhase::Inserting,
        ] {
            let mut capture = DictationCapture::default();
            capture.begin();
            let generation = capture.generation();
            if phase != CapturePhase::Recording {
                assert_eq!(capture.expect_preparation(), Some(generation));
            }
            let mut asr_generation = None;
            if matches!(phase, CapturePhase::Submitted | CapturePhase::Inserting) {
                assert!(capture.accept(generation, &AppStatus::Recognizing));
                asr_generation = Some(generation);
            }
            let mut queue = InsertionQueue::default();
            if phase == CapturePhase::Inserting {
                assert!(capture.accept_recognition(asr_generation.take()));
                assert!(queue.park(QueuedInsertion {
                    generation,
                    text: "queued".into(),
                    append_space: false
                }));
            }
            assert!(capture.phase() == &phase);
            let mut preflight = HotkeyPreflight::default();
            let marker = preflight.marker();
            preflight.open = Some((marker, UpdaterState::Current));
            discard_pending_dictation(
                &mut capture,
                &mut asr_generation,
                &mut queue,
                &mut preflight,
            );
            assert_ne!(capture.generation(), generation);
            assert!(capture.expect_preparation().is_none());
            assert!(!capture.accept(generation, &AppStatus::Recognizing));
            assert!(!capture.accept_recognition(Some(generation)));
            assert!(asr_generation.is_none());
            assert!(queue.take_if_unblocked(false).is_none());
            assert!(preflight.take_open(marker).is_none());
        }
    }

    #[test]
    fn shutdown_retry_does_not_extend_the_deadline() {
        let now = Instant::now();
        let mut shutdown = AsrShutdown::default();
        let deadline = now + ASR_SHUTDOWN_TIMEOUT;
        assert!(shutdown.begin(now));
        assert!(!shutdown.begin(deadline - Duration::from_millis(1)));
        assert!(!shutdown.report_failure(deadline - Duration::from_millis(1), false, false));
        assert!(shutdown.report_failure(deadline, false, false));
        assert!(!shutdown.report_failure(deadline, false, true));
    }

    #[test]
    fn cleanup_error_is_immediate_but_completed_cleanup_wins() {
        let now = Instant::now();
        let mut shutdown = AsrShutdown::default();
        assert!(shutdown.begin(now));
        assert!(!shutdown.report_failure(now, true, true));
        assert!(shutdown.report_failure(now, false, true));
        assert!(!shutdown.report_failure(now + ASR_SHUTDOWN_TIMEOUT, false, false));
    }
}
