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

    fn transcribe(&mut self, generation: u64, samples: Vec<f32>) -> Result<(), AsrTaskError> {
        self.generation = Some(generation);
        tracing::debug!(
            sample_count = samples.len(),
            lifecycle = "recognition_started"
        );
        self.send(
            AsrCommand::Transcribe(samples),
            performance_diagnostics::ASR_WORKER_TRANSCRIPTION,
        )
    }

    fn transcription_event(
        &mut self,
        capture: &mut DictationCapture,
        result: Result<String, String>,
    ) -> Option<AppEvent> {
        capture
            .accept_recognition(self.generation.take())
            .then_some(AppEvent::RecognitionFinished(result))
    }
}

impl Runtime {
    pub(super) fn recognize(&mut self, samples: Vec<f32>) {
        if let Err(error) = self
            .recognition
            .transcribe(self.dictation_capture.generation(), samples)
        {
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
                self.permissions.retry.restart();
                self.poll_permissions();
                self.dispatch(AppEvent::ModelLoaded(Ok(())));
                if self.permissions.tap_needs_retry {
                    self.observe_tap_state(TapState::Lost);
                }
            }
            Some(Ok(AsrEvent::Loaded(Err(_)))) => self.handle_asr_error(AsrTaskError::WorkerFailed),
            Some(Ok(AsrEvent::Recognized(result))) => {
                if let Some(event) = self
                    .recognition
                    .transcription_event(&mut self.dictation_capture, result)
                {
                    self.dispatch(event);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn stopped_recognition() -> RecognitionRuntime {
        // No Load is sent, so the supervisor never launches a model process.
        let mut task =
            AsrTask::spawn_notified(EventNotifier::default(), crate::asr::AsrProfile::default());
        task.stop();
        RecognitionRuntime::new(task)
    }

    fn submit(capture: &mut DictationCapture) -> u64 {
        capture.begin();
        let generation = capture.expect_preparation().unwrap();
        assert!(capture.accept(generation, &AppStatus::Recognizing));
        generation
    }

    #[test]
    fn failed_transcription_send_retires_identity_and_watchdog_before_cleanup() {
        let mut op = stopped_recognition();
        let mut capture = DictationCapture::default();
        let generation = submit(&mut capture);
        let run_loop = CFRunLoop::get_current();
        let timer = ScheduledTimer::new(
            &run_loop,
            Rc::default(),
            EventNotifier::default(),
            TimerKind::AsrWatchdog,
            60_000,
        );
        let token = timer.context.clone();
        op.timer = Some(timer);
        let now = Instant::now();
        op.timer_deadline = Some(now + Duration::from_secs(60));
        assert_eq!(
            op.transcribe(generation, vec![0.1]),
            Err(AsrTaskError::Disconnected)
        );
        assert!(op.phase_started.is_none());
        op.invalidate(&run_loop);
        assert!(op.generation.is_none());
        assert!(!token.active.get());
        assert!(op.timer.is_none() && op.timer_deadline.is_none());
        assert_eq!(
            asr_wake_deadline(
                now,
                op.task.next_deadline(),
                true,
                op.timer_deadline,
                &mut op.cleanup_check_ms
            ),
            Some(now + Duration::from_millis(10))
        );
        assert!(op
            .transcription_event(&mut capture, Ok("late".into()))
            .is_none());
    }

    #[test]
    fn only_the_current_submission_can_publish_one_transcription_event() {
        let mut op = stopped_recognition();
        let mut capture = DictationCapture::default();
        for result in [
            Ok("current".to_owned()),
            Ok(String::new()),
            Err("failure".to_owned()),
        ] {
            op.generation = Some(submit(&mut capture));
            let current = submit(&mut capture);
            assert!(op
                .transcription_event(&mut capture, Ok("old".into()))
                .is_none());
            assert!(op.generation.is_none());
            op.generation = Some(current);
            assert_eq!(
                op.transcription_event(&mut capture, result.clone()),
                Some(AppEvent::RecognitionFinished(result))
            );
            assert!(op.generation.is_none());
            assert!(op
                .transcription_event(&mut capture, Ok("duplicate".into()))
                .is_none());
        }
    }
}
