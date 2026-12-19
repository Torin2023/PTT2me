//! Verify the model before beginning the permission migration.
use super::*;

pub(super) struct StartupRuntime {
    pub(super) model_preparation: Option<ModelPreparationTask>,
    pub(super) permission_migration: Option<PermissionMigrationTask>,
    pub(super) prepared_model_paths: Option<ModelPaths>,
    pub(super) permission_build_identity: Option<BuildIdentity>,
}

#[derive(Debug)]
pub(super) enum ModelPreparationPlan {
    BeginPermissionMigration(ModelPaths),
    Failed(ModelPreparationFailure),
}

impl ModelPreparationPlan {
    pub(super) const fn starts_permission_migration(&self) -> bool {
        matches!(self, Self::BeginPermissionMigration(_))
    }
}

pub(super) fn model_preparation_plan(
    result: Result<VerifiedModel, ModelStoreError>,
) -> ModelPreparationPlan {
    match result {
        Ok(verified) => ModelPreparationPlan::BeginPermissionMigration(verified.into_paths()),
        Err(ModelStoreError::RepairRequired) => {
            ModelPreparationPlan::Failed(ModelPreparationFailure::RepairRequired)
        }
        Err(_) => ModelPreparationPlan::Failed(ModelPreparationFailure::Storage),
    }
}

#[cfg(test)]
pub(super) fn spawn_model_preparation_worker_with<F>(
    prepare: F,
) -> (
    Receiver<Result<VerifiedModel, ModelStoreError>>,
    JoinHandle<()>,
)
where
    F: FnOnce() -> Result<VerifiedModel, ModelStoreError> + Send + 'static,
{
    spawn_model_preparation_notified(prepare, EventNotifier::default())
}
pub(super) fn spawn_model_preparation_notified<F>(
    prepare: F,
    notifier: EventNotifier,
) -> (
    Receiver<Result<VerifiedModel, ModelStoreError>>,
    JoinHandle<()>,
)
where
    F: FnOnce() -> Result<VerifiedModel, ModelStoreError> + Send + 'static,
{
    let (sender, receiver) = mpsc::channel();
    let worker = thread::spawn(move || {
        let sender = TerminalSender::new(sender, notifier.clone());
        notifier.send(&sender, prepare());
    });
    (receiver, worker)
}
pub(super) fn spawn_model_preparation_worker(
    notifier: EventNotifier,
) -> (
    Receiver<Result<VerifiedModel, ModelStoreError>>,
    JoinHandle<()>,
) {
    spawn_model_preparation_notified(prepare_runtime_model, notifier)
}

/// Owns one preparation attempt. Dropping an unfinished task deliberately
/// detaches its `JoinHandle`; the transactional model store is restart-safe,
/// and AppKit teardown must never wait for model I/O.
pub(super) struct ModelPreparationTask {
    events: Receiver<Result<VerifiedModel, ModelStoreError>>,
    _worker: Option<JoinHandle<()>>,
}

impl ModelPreparationTask {
    pub(super) fn new(
        events: Receiver<Result<VerifiedModel, ModelStoreError>>,
        worker: JoinHandle<()>,
    ) -> Self {
        Self {
            events,
            _worker: Some(worker),
        }
    }

    fn try_recv(&self) -> Result<Result<VerifiedModel, ModelStoreError>, TryRecvError> {
        self.events.try_recv()
    }

    fn start_event(active: Option<&Self>) -> Option<AppEvent> {
        active
            .is_none()
            .then_some(AppEvent::ModelPreparationStarted)
    }

    fn poll(active: &mut Option<Self>) -> Option<ModelPreparationPlan> {
        let result = match active.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Disconnected) => Err(ModelStoreError::Environment(
                "model preparation worker disconnected".to_owned(),
            )),
            Err(TryRecvError::Empty) => return None,
        };
        active.take();
        Some(model_preparation_plan(result))
    }
}

pub(super) struct PermissionMigrationWorkerResult {
    pub(super) paths: ModelPaths,
    pub(super) migration: Result<PermissionMigrationSuccess, PermissionMigrationRunError>,
}

#[cfg(test)]
pub(super) fn spawn_permission_migration_worker_with<F>(
    paths: ModelPaths,
    migrate: F,
) -> (Receiver<PermissionMigrationWorkerResult>, JoinHandle<()>)
where
    F: FnOnce() -> Result<PermissionMigrationSuccess, PermissionMigrationRunError> + Send + 'static,
{
    spawn_permission_migration_notified(paths, migrate, EventNotifier::default())
}
pub(super) fn spawn_permission_migration_notified<F>(
    paths: ModelPaths,
    migrate: F,
    notifier: EventNotifier,
) -> (Receiver<PermissionMigrationWorkerResult>, JoinHandle<()>)
where
    F: FnOnce() -> Result<PermissionMigrationSuccess, PermissionMigrationRunError> + Send + 'static,
{
    let (sender, receiver) = mpsc::channel();
    let worker = thread::spawn(move || {
        let sender = TerminalSender::new(sender, notifier.clone());
        let migration = migrate();
        notifier.send(
            &sender,
            PermissionMigrationWorkerResult { paths, migration },
        );
    });
    (receiver, worker)
}

pub(super) fn spawn_permission_migration_worker(
    paths: ModelPaths,
    notifier: EventNotifier,
) -> (Receiver<PermissionMigrationWorkerResult>, JoinHandle<()>) {
    spawn_permission_migration_notified(paths, run_system_permission_migration, notifier)
}

/// Owns one permission migration attempt. Dropping an unfinished task
/// deliberately detaches its worker so AppKit teardown never waits for TCC.
pub(super) struct PermissionMigrationTask {
    events: Receiver<PermissionMigrationWorkerResult>,
    _worker: Option<JoinHandle<()>>,
}

enum PermissionMigrationOutcome {
    Completed(ModelPaths, PermissionMigrationSuccess),
    Failed,
}

impl PermissionMigrationTask {
    pub(super) fn new(
        events: Receiver<PermissionMigrationWorkerResult>,
        worker: JoinHandle<()>,
    ) -> Self {
        Self {
            events,
            _worker: Some(worker),
        }
    }

    fn try_recv(&self) -> Result<PermissionMigrationWorkerResult, TryRecvError> {
        self.events.try_recv()
    }

    fn retry_paths(active: Option<&Self>, prepared: &mut Option<ModelPaths>) -> Option<ModelPaths> {
        if active.is_some() {
            return None;
        }
        prepared.take()
    }

    fn poll(
        active: &mut Option<Self>,
        prepared: &mut Option<ModelPaths>,
    ) -> Option<PermissionMigrationOutcome> {
        let completed = match active.as_ref()?.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Disconnected) => None,
            Err(TryRecvError::Empty) => return None,
        };
        active.take();
        let Some(result) = completed else {
            // Keep the verified paths saved at launch for a migration-only retry.
            tracing::error!(error_category = "permission_migration_worker_disconnected");
            return Some(PermissionMigrationOutcome::Failed);
        };
        Some(match result.migration {
            Ok(success) => {
                *prepared = None;
                PermissionMigrationOutcome::Completed(result.paths, success)
            }
            Err(error) => {
                tracing::error!(error = ?error, error_category = "permission_migration");
                *prepared = Some(result.paths);
                PermissionMigrationOutcome::Failed
            }
        })
    }
}

pub(super) fn prepare_runtime_model() -> Result<VerifiedModel, ModelStoreError> {
    let application_support = application_support_root()?;
    let executable =
        std::env::current_exe().map_err(|error| ModelStoreError::Environment(error.to_string()))?;
    let resources =
        resources_dir_from_executable(&executable).map_err(ModelStoreError::Environment)?;
    let bundled = bundled_model_directory(&resources);
    resolve_model(&application_support, Some(&bundled))
}

impl Runtime {
    pub(super) fn drain_model_preparation(&mut self) -> bool {
        let Some(plan) = ModelPreparationTask::poll(&mut self.startup.model_preparation) else {
            return false;
        };
        debug_assert_eq!(
            plan.starts_permission_migration(),
            matches!(&plan, ModelPreparationPlan::BeginPermissionMigration(_))
        );
        match plan {
            ModelPreparationPlan::BeginPermissionMigration(paths) => {
                self.begin_permission_migration(paths);
            }
            ModelPreparationPlan::Failed(failure) => {
                self.dispatch(AppEvent::ModelPreparationFailed(failure));
            }
        }
        true
    }

    fn begin_permission_migration(&mut self, paths: ModelPaths) {
        if self.startup.permission_migration.is_some() {
            return;
        }
        self.dispatch(AppEvent::PermissionMigrationStarted);
        self.startup.prepared_model_paths = Some(paths.clone());
        let (events, worker) = spawn_permission_migration_worker(paths, self.notifier.clone());
        self.startup.permission_migration = Some(PermissionMigrationTask::new(events, worker));
    }

    pub(super) fn retry_permission_migration(&mut self) {
        let Some(paths) = PermissionMigrationTask::retry_paths(
            self.startup.permission_migration.as_ref(),
            &mut self.startup.prepared_model_paths,
        ) else {
            return;
        };
        self.begin_permission_migration(paths);
    }

    pub(super) fn drain_permission_migration(&mut self) -> bool {
        let Some(outcome) = PermissionMigrationTask::poll(
            &mut self.startup.permission_migration,
            &mut self.startup.prepared_model_paths,
        ) else {
            return false;
        };
        match outcome {
            PermissionMigrationOutcome::Completed(paths, success) => {
                self.startup.permission_build_identity = match success {
                    PermissionMigrationSuccess::Release(identity) => Some(identity),
                    PermissionMigrationSuccess::DevelopmentBypass => None,
                };
                self.dispatch(AppEvent::PermissionMigrationCompleted);
                self.start_permission_setup();
                self.asr_recovery.paths = Some(paths.clone());
                if let Err(error) = self.recognition.send(
                    AsrCommand::Load(paths),
                    performance_diagnostics::ASR_WORKER_LOAD,
                ) {
                    self.handle_asr_error(error);
                }
            }
            PermissionMigrationOutcome::Failed => {
                self.dispatch(AppEvent::PermissionMigrationFailed);
            }
        }
        true
    }

    pub(super) fn begin_model_preparation(&mut self) {
        let Some(event) =
            ModelPreparationTask::start_event(self.startup.model_preparation.as_ref())
        else {
            return;
        };
        self.dispatch(event);
        let (events, worker) = spawn_model_preparation_worker(self.notifier.clone());
        self.startup.model_preparation = Some(ModelPreparationTask::new(events, worker));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permission_migration::PermissionMigrationError;

    #[test]
    fn preparation_retry_waits_until_the_previous_result_is_consumed() {
        let mut active = None;
        for (error, expected) in [
            (
                Some(ModelStoreError::RepairRequired),
                ModelPreparationFailure::RepairRequired,
            ),
            (
                Some(ModelStoreError::Environment("unavailable".into())),
                ModelPreparationFailure::Storage,
            ),
            (None, ModelPreparationFailure::Storage),
        ] {
            assert_eq!(
                ModelPreparationTask::start_event(active.as_ref()),
                Some(AppEvent::ModelPreparationStarted)
            );
            let (sender, events) = mpsc::channel();
            active = Some(ModelPreparationTask {
                events,
                _worker: None,
            });
            assert!(ModelPreparationTask::poll(&mut active).is_none());
            assert!(ModelPreparationTask::start_event(active.as_ref()).is_none());
            if let Some(error) = error {
                sender.send(Err(error)).unwrap();
            }
            drop(sender);
            // A completed or disconnected worker still owns its slot until drained.
            assert!(ModelPreparationTask::start_event(active.as_ref()).is_none());
            assert!(matches!(
                ModelPreparationTask::poll(&mut active),
                Some(ModelPreparationPlan::Failed(failure)) if failure == expected
            ));
            assert!(active.is_none());
            assert!(ModelPreparationTask::poll(&mut active).is_none());
        }
    }

    #[test]
    fn migration_failure_or_disconnect_allows_one_retry_with_the_verified_paths() {
        let original = ModelPaths::from_verified_directory(std::path::Path::new("/verified"));
        for disconnected in [false, true] {
            let mut prepared = Some(original.clone());
            let (sender, events) = mpsc::channel();
            let mut active = Some(PermissionMigrationTask {
                events,
                _worker: None,
            });
            assert!(PermissionMigrationTask::poll(&mut active, &mut prepared).is_none());
            assert!(PermissionMigrationTask::retry_paths(active.as_ref(), &mut prepared).is_none());
            assert!(prepared.is_some());
            if !disconnected {
                sender
                    .send(PermissionMigrationWorkerResult {
                        paths: original.clone(),
                        migration: Err(PermissionMigrationRunError::Migration(
                            PermissionMigrationError::ResetMarkerWriteFailed,
                        )),
                    })
                    .unwrap();
            }
            drop(sender);
            assert!(matches!(
                PermissionMigrationTask::poll(&mut active, &mut prepared),
                Some(PermissionMigrationOutcome::Failed)
            ));
            let retry =
                PermissionMigrationTask::retry_paths(active.as_ref(), &mut prepared).unwrap();
            assert_eq!(retry.encoder(), original.encoder());
            assert_eq!(retry.decoder(), original.decoder());
            assert_eq!(retry.joiner(), original.joiner());
            assert_eq!(retry.tokens(), original.tokens());
            assert!(PermissionMigrationTask::retry_paths(active.as_ref(), &mut prepared).is_none());

            prepared = Some(retry.clone());
            let (events, worker) = spawn_permission_migration_worker_with(retry, || {
                Ok(PermissionMigrationSuccess::DevelopmentBypass)
            });
            worker.join().unwrap();
            active = Some(PermissionMigrationTask {
                events,
                _worker: None,
            });
            assert!(PermissionMigrationTask::retry_paths(active.as_ref(), &mut prepared).is_none());
            assert!(matches!(
                PermissionMigrationTask::poll(&mut active, &mut prepared),
                Some(PermissionMigrationOutcome::Completed(paths, PermissionMigrationSuccess::DevelopmentBypass))
                    if paths.encoder() == original.encoder()
            ));
            assert!(active.is_none());
            assert!(PermissionMigrationTask::retry_paths(active.as_ref(), &mut prepared).is_none());
        }
    }
}
