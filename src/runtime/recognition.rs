//! Active ASR operation, dictation identity and main-loop deadline.
use super::*;

pub(super) struct RecognitionRuntime {
    pub(super) task: AsrTask,
    pub(super) generation: Option<u64>,
    phase_started: Option<(&'static str, Instant)>,
    timer: Option<ScheduledTimer>,
    timer_deadline: Option<Instant>,
    cleanup_check_ms: u64,
}

impl RecognitionRuntime {
    pub(super) fn new(task: AsrTask) -> Self {
        Self {
            task,
            generation: None,
            phase_started: None,
            timer: None,
            timer_deadline: None,
            cleanup_check_ms: 10,
        }
    }

    pub(super) fn cancel_watchdog(&mut self, run_loop: &CFRunLoop) {
        cancel_timer(run_loop, &mut self.timer);
        self.timer_deadline = None;
    }

    pub(super) fn invalidate(&mut self, run_loop: &CFRunLoop) {
        self.phase_started = None;
        // Cleanup checks must never inherit a retired operation's long deadline.
        self.cancel_watchdog(run_loop);
        self.task.invalidate();
        self.generation = None;
    }

    pub(super) fn send(
        &mut self,
        command: AsrCommand,
        phase: &'static str,
    ) -> Result<(), AsrTaskError> {
        let started = Instant::now();
        match self.task.send(command, started) {
            Ok(()) => {
                self.phase_started = Some((phase, started));
                Ok(())
            }
            Err(error) => {
                performance_diagnostics::log(phase, started.elapsed(), "error");
                Err(error)
            }
        }
    }
}

impl Runtime {
    pub(super) fn recognize(&mut self, samples: Vec<f32>) {
        self.recognition.generation = Some(self.dictation_capture.generation());
        tracing::debug!(
            sample_count = samples.len(),
            lifecycle = "recognition_started"
        );
        if let Err(error) = self.recognition.send(
            AsrCommand::Transcribe(samples),
            performance_diagnostics::ASR_WORKER_TRANSCRIPTION,
        ) {
            self.handle_asr_error(error);
        }
    }

    pub(super) fn drain_asr_result(&mut self) -> bool {
        let Some(result) = self.recognition.task.poll_one(Instant::now()) else {
            return false;
        };
        if result.is_some() {
            let outcome = if matches!(
                &result,
                Some(Ok(AsrEvent::Loaded(Ok(())) | AsrEvent::Recognized(Ok(_))))
            ) {
                "ok"
            } else {
                "error"
            };
            if let Some((phase, started)) = self.recognition.phase_started.take() {
                performance_diagnostics::log(phase, started.elapsed(), outcome);
            }
        }
        match result {
            Some(Ok(AsrEvent::Loaded(Ok(())))) => {
                self.asr_recovery.loaded();
                self.permission_retry.restart();
                self.poll_permissions();
                self.dispatch(AppEvent::ModelLoaded(Ok(())));
                if self.tap_needs_retry {
                    self.observe_tap_state(TapState::Lost);
                }
            }
            Some(Ok(AsrEvent::Loaded(Err(_)))) => self.handle_asr_error(AsrTaskError::WorkerFailed),
            Some(Ok(AsrEvent::Recognized(result))) => {
                if self
                    .dictation_capture
                    .accept_recognition(self.recognition.generation.take())
                {
                    self.dispatch(AppEvent::RecognitionFinished(result));
                }
            }
            Some(Err(error)) => self.handle_asr_error(error),
            None => {} // consumed stale completion still counts toward budget
        }
        true
    }

    pub(super) fn refresh_asr_watchdog(&mut self) {
        let op = &mut self.recognition;
        let cleanup_pending = (self.controller.status() == &AppStatus::AsrCleanupPending
            && !op.task.retry_ready())
            || (self.asr_shutdown.started.is_some() && !op.task.cleanup_complete());
        let now = Instant::now();
        let deadline = asr_wake_deadline(
            now,
            op.task.next_deadline(),
            cleanup_pending,
            op.timer_deadline,
            &mut op.cleanup_check_ms,
        );
        if deadline == op.timer_deadline {
            return;
        }
        cancel_timer(&self.run_loop, &mut op.timer);
        op.timer_deadline = deadline;
        if let Some(deadline) = deadline {
            // Ceiling, minimum 1 ms: an early CF firing cannot create a spin.
            let delay = deadline
                .saturating_duration_since(now)
                .as_nanos()
                .div_ceil(1_000_000)
                .max(1) as u64;
            op.timer = Some(ScheduledTimer::new(
                &self.run_loop,
                self.timer_events.clone(),
                self.notifier.clone(),
                TimerKind::AsrWatchdog,
                delay,
            ));
        }
    }
}
