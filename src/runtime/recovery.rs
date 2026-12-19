//! Retry a verified model load without replaying a failed transcription.
use super::*;

#[derive(Default)]
pub(super) struct AsrRecovery {
    pub(super) paths: Option<ModelPaths>,
    pub(super) attempted: bool,
    pub(super) unavailable: bool,
}

impl AsrRecovery {
    pub(super) fn failure(&mut self) -> Option<ModelPaths> {
        if self.attempted || self.unavailable {
            self.unavailable = true;
            return None;
        }
        self.attempted = true;
        let paths = self.paths.clone();
        self.unavailable = paths.is_none();
        paths
    }

    pub(super) fn retry(&mut self) -> Option<ModelPaths> {
        if !self.unavailable {
            return None;
        }
        let paths = self.paths.clone()?;
        self.unavailable = false;
        self.attempted = true;
        Some(paths)
    }

    pub(super) fn loaded(&mut self) {
        self.attempted = false;
        self.unavailable = false;
    }

    fn reload_rejected(&mut self, retry_ready: impl FnOnce() -> bool) -> AppEvent {
        self.unavailable = true;
        if retry_ready() {
            AppEvent::AsrUnavailable
        } else {
            AppEvent::AsrCleanupPending
        }
    }
}

fn reload_command(shutdown: &AsrShutdown, paths: ModelPaths) -> Option<AsrCommand> {
    shutdown
        .started
        .is_none()
        .then_some(AsrCommand::Load(paths))
}

impl Runtime {
    pub(super) fn handle_asr_error(&mut self, error: AsrTaskError) {
        tracing::error!(error_category = "asr_worker", error = ?error);
        self.recognition.invalidate(&self.run_loop);
        cancel_timer(&self.run_loop, &mut self.error_timer);
        self.dispatch(AppEvent::AsrUnavailable);
        #[cfg(feature = "test-support")]
        self.record_fixture_recovery(&error);
        if let Some(paths) = self.asr_recovery.failure() {
            self.reload_asr(paths);
        } else if !self.recognition.task.retry_ready() {
            self.dispatch(AppEvent::AsrCleanupPending);
        }
    }

    fn reload_asr(&mut self, paths: ModelPaths) {
        let Some(command) = reload_command(&self.asr_shutdown, paths) else {
            return;
        };
        self.dispatch(AppEvent::AsrRecoveryStarted);
        if let Err(error) = self
            .recognition
            .send(command, performance_diagnostics::ASR_WORKER_LOAD)
        {
            tracing::error!(error_category = "asr_reload", error = ?error);
            let event = self
                .asr_recovery
                .reload_rejected(|| self.recognition.task.retry_ready());
            self.dispatch(event);
        }
    }

    pub(super) fn retry_asr(&mut self) {
        if self.controller.status() != &AppStatus::AsrUnavailable {
            return;
        }
        if self.recognition.task.prepare_explicit_retry() {
            if let Some(paths) = self.asr_recovery.retry() {
                self.reload_asr(paths);
            }
        } else {
            self.dispatch(AppEvent::AsrCleanupPending);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_reload_waits_for_cleanup_and_cannot_restart_after_shutdown() {
        for (ready, expected) in [
            (false, AppEvent::AsrCleanupPending),
            (true, AppEvent::AsrUnavailable),
        ] {
            let paths = ModelPaths::from_verified_directory(std::path::Path::new("/tmp/model"));
            let mut recovery = AsrRecovery {
                paths: Some(paths),
                ..Default::default()
            };
            let mut shutdown = AsrShutdown::default();
            let reload = recovery.failure().unwrap();
            assert!(matches!(
                reload_command(&shutdown, reload),
                Some(AsrCommand::Load(_))
            ));
            assert_eq!(recovery.reload_rejected(|| ready), expected);
            assert!(recovery.unavailable);
            assert!(recovery.failure().is_none());

            // Even if a retry was already admitted, shutdown must win before send.
            if ready {
                let retry = recovery.retry().unwrap();
                assert!(shutdown.begin(Instant::now()));
                assert!(reload_command(&shutdown, retry).is_none());
            }
        }
    }

    #[test]
    fn no_verified_paths_prevents_automatic_and_explicit_reload() {
        let mut recovery = AsrRecovery::default();
        assert!(recovery.retry().is_none());
        assert!(recovery.failure().is_none());
        assert!(recovery.unavailable);
        assert!(recovery.retry().is_none());
    }

    #[test]
    fn failed_explicit_retry_does_not_rearm_automatic_reload() {
        let paths = ModelPaths::from_verified_directory(std::path::Path::new("/tmp/model"));
        let mut recovery = AsrRecovery {
            paths: Some(paths),
            ..Default::default()
        };
        assert!(recovery.failure().is_some());
        assert!(recovery.failure().is_none());
        assert!(recovery.retry().is_some());
        assert!(recovery.failure().is_none());
        assert!(recovery.unavailable);
        assert!(recovery.retry().is_some());
        recovery.loaded();
        assert!(recovery.failure().is_some());
    }
}
