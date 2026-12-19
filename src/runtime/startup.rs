//! Verify the model before beginning the permission migration.
use super::*;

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
        let received = self
            .model_preparation
            .as_ref()
            .map(ModelPreparationTask::try_recv);
        let result = match received {
            Some(Ok(result)) => Some(result),
            Some(Err(TryRecvError::Disconnected)) => Some(Err(ModelStoreError::Environment(
                "model preparation worker disconnected".to_owned(),
            ))),
            Some(Err(TryRecvError::Empty)) | None => None,
        };
        let Some(result) = result else {
            return false;
        };

        self.model_preparation.take();

        let plan = model_preparation_plan(result);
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
        if self.permission_migration.is_some() {
            return;
        }
        self.dispatch(AppEvent::PermissionMigrationStarted);
        self.prepared_model_paths = Some(paths.clone());
        let (events, worker) = spawn_permission_migration_worker(paths, self.notifier.clone());
        self.permission_migration = Some(PermissionMigrationTask::new(events, worker));
    }

    pub(super) fn retry_permission_migration(&mut self) {
        if self.permission_migration.is_some() {
            return;
        }
        let Some(paths) = self.prepared_model_paths.take() else {
            return;
        };
        self.begin_permission_migration(paths);
    }

    pub(super) fn drain_permission_migration(&mut self) -> bool {
        let received = self
            .permission_migration
            .as_ref()
            .map(PermissionMigrationTask::try_recv);
        let completed = match received {
            Some(Ok(result)) => Some(Some(result)),
            Some(Err(TryRecvError::Disconnected)) => Some(None),
            Some(Err(TryRecvError::Empty)) | None => None,
        };
        let Some(completed) = completed else {
            return false;
        };

        self.permission_migration.take();

        let Some(result) = completed else {
            tracing::error!(error_category = "permission_migration_worker_disconnected");
            self.dispatch(AppEvent::PermissionMigrationFailed);
            return true;
        };
        match result.migration {
            Ok(success) => {
                self.prepared_model_paths = None;
                self.permission_build_identity = match success {
                    PermissionMigrationSuccess::Release(identity) => Some(identity),
                    PermissionMigrationSuccess::DevelopmentBypass => None,
                };
                self.dispatch(AppEvent::PermissionMigrationCompleted);
                self.start_permission_setup();
                self.asr_recovery.paths = Some(result.paths.clone());
                if let Err(error) = self.recognition.send(
                    AsrCommand::Load(result.paths),
                    performance_diagnostics::ASR_WORKER_LOAD,
                ) {
                    self.handle_asr_error(error);
                }
            }
            Err(error) => {
                tracing::error!(error = ?error, error_category = "permission_migration");
                self.prepared_model_paths = Some(result.paths);
                self.dispatch(AppEvent::PermissionMigrationFailed);
            }
        }
        true
    }

    pub(super) fn begin_model_preparation(&mut self) {
        if self.model_preparation.is_some() {
            return;
        }
        self.dispatch(AppEvent::ModelPreparationStarted);
        let (events, worker) = spawn_model_preparation_worker(self.notifier.clone());
        self.model_preparation = Some(ModelPreparationTask::new(events, worker));
    }
}
