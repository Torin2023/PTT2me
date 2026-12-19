mod scheduling;
use scheduling::{asr_wake_deadline, drain_event_lanes, PermissionRetry};
#[cfg(test)]
use scheduling::{EVENTS_PER_LANE, EVENTS_PER_PASS, EVENT_BUDGET, PERMISSION_POLL_MS};

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::marker::PhantomPinned;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::pin::Pin;
use std::process::{Child, Command};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use core_foundation::base::TCFType;
use core_foundation::date::CFDate;
use core_foundation::runloop::{
    kCFRunLoopCommonModes, CFRunLoop, CFRunLoopTimer, CFRunLoopTimerContext, CFRunLoopTimerRef,
};
use objc2_app_kit::NSApplication;
use objc2_foundation::MainThreadMarker;

use crate::asr::{spawn_asr_worker, AsrCommand, AsrEvent};
use crate::asr_preferences::{AsrPreferenceController, SystemAsrPreferenceStore};
use crate::asr_task::{AsrTask, AsrTaskError};
use crate::audio::{AudioError, AudioRecorder};
use crate::audio_task::AudioPreparationTask;
use crate::constants::{MAX_CAPTURE_MS, RELEASE_GRACE_MS};
use crate::event_wake::{EventNotifier, EventSource, TerminalSender};
use crate::hotkey::{AssignmentEpoch, HotkeyControl, HotkeyListener, HotkeySignal};
use crate::inserter::{InsertError, PASTEBOARD_SETTLE_DELAY_MS};
use crate::menu::{MenuAction, UpdaterMenuAction};
use crate::menu::{MenuBar, MenuCommand, MenuReadiness};
use crate::model::{resources_dir_from_executable, ModelPaths};
use crate::model_store::{
    application_support_root, bundled_model_directory, embedded_model_manifest, resolve_model,
    verify_model_directory, ModelStoreError, VerifiedModel,
};
use crate::output_preferences::{
    ClipboardRestoreDelay, OutputPreferenceController, OutputPreferenceError,
    OutputPreferenceRepository, RawOutputPreferenceStore, SystemOutputPreferenceStore,
};
use crate::performance_diagnostics;
use crate::permission_migration::{
    persist_setup_completion_if_granted, run_system_permission_migration, BuildIdentity,
    PermissionMigrationRunError, PermissionMigrationSuccess, SystemPermissionMigrationStore,
};
use crate::permissions::{
    self, MicrophoneAuthorization, MicrophonePermissionBoundary, MicrophonePermissionFlow,
    SystemPermissionProbe,
};
use crate::preferences::{
    PreferenceError, PreferenceRepository, Preferences, RawPreferenceStore, SystemPreferenceStore,
    TriggerKey,
};
use crate::state::{
    AppController, AppEvent, AppStatus, Effect, ModelPreparationFailure, PermissionSnapshot,
};
use crate::text_inserter::{self, PendingTextInsertion};
use crate::updater::{RetryAction, SystemClock, UpdateClock, UpdaterState};
use crate::updater_runtime::{
    load_production_updater_config, updater_open_allowed, OrderlyQuitGate, SystemUpdaterLane,
    UpdaterLaunchConfig, UpdaterRuntimeEffect,
};

const INSERTION_PROBE_RETRY_MS: u64 = 10;
const SMOKE_MODEL_TIMEOUT: Duration = Duration::from_secs(180);
const SMOKE_CHILD_POLL_INTERVAL: Duration = Duration::from_millis(10);
const SMOKE_TIMEOUT_EXIT_CODE: i32 = 124;

#[derive(Debug)]
enum ModelPreparationPlan {
    BeginPermissionMigration(ModelPaths),
    Failed(ModelPreparationFailure),
}

impl ModelPreparationPlan {
    const fn starts_permission_migration(&self) -> bool {
        matches!(self, Self::BeginPermissionMigration(_))
    }
}

fn model_preparation_plan(result: Result<VerifiedModel, ModelStoreError>) -> ModelPreparationPlan {
    match result {
        Ok(verified) => ModelPreparationPlan::BeginPermissionMigration(verified.into_paths()),
        Err(ModelStoreError::RepairRequired) => {
            ModelPreparationPlan::Failed(ModelPreparationFailure::RepairRequired)
        }
        Err(_) => ModelPreparationPlan::Failed(ModelPreparationFailure::Storage),
    }
}

#[cfg(test)]
fn spawn_model_preparation_worker_with<F>(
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
fn spawn_model_preparation_notified<F>(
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
fn spawn_model_preparation_worker(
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
struct ModelPreparationTask {
    events: Receiver<Result<VerifiedModel, ModelStoreError>>,
    _worker: Option<JoinHandle<()>>,
}

impl ModelPreparationTask {
    fn new(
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

struct PermissionMigrationWorkerResult {
    paths: ModelPaths,
    migration: Result<PermissionMigrationSuccess, PermissionMigrationRunError>,
}

#[cfg(test)]
fn spawn_permission_migration_worker_with<F>(
    paths: ModelPaths,
    migrate: F,
) -> (Receiver<PermissionMigrationWorkerResult>, JoinHandle<()>)
where
    F: FnOnce() -> Result<PermissionMigrationSuccess, PermissionMigrationRunError> + Send + 'static,
{
    spawn_permission_migration_notified(paths, migrate, EventNotifier::default())
}
fn spawn_permission_migration_notified<F>(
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

fn spawn_permission_migration_worker(
    paths: ModelPaths,
    notifier: EventNotifier,
) -> (Receiver<PermissionMigrationWorkerResult>, JoinHandle<()>) {
    spawn_permission_migration_notified(paths, run_system_permission_migration, notifier)
}

/// Owns one permission migration attempt. Dropping an unfinished task
/// deliberately detaches its worker so AppKit teardown never waits for TCC.
struct PermissionMigrationTask {
    events: Receiver<PermissionMigrationWorkerResult>,
    _worker: Option<JoinHandle<()>>,
}

impl PermissionMigrationTask {
    fn new(events: Receiver<PermissionMigrationWorkerResult>, worker: JoinHandle<()>) -> Self {
        Self {
            events,
            _worker: Some(worker),
        }
    }

    fn try_recv(&self) -> Result<PermissionMigrationWorkerResult, TryRecvError> {
        self.events.try_recv()
    }
}

fn prepare_runtime_model() -> Result<VerifiedModel, ModelStoreError> {
    let application_support = application_support_root()?;
    let executable =
        std::env::current_exe().map_err(|error| ModelStoreError::Environment(error.to_string()))?;
    let resources =
        resources_dir_from_executable(&executable).map_err(ModelStoreError::Environment)?;
    let bundled = bundled_model_directory(&resources);
    resolve_model(&application_support, Some(&bundled))
}

struct RuntimePreferences<R: RawPreferenceStore> {
    current: Preferences,
    repository: PreferenceRepository<R>,
}

impl<R: RawPreferenceStore> RuntimePreferences<R> {
    fn new(current: Preferences, repository: PreferenceRepository<R>) -> Self {
        Self {
            current,
            repository,
        }
    }

    fn current(&self) -> Preferences {
        self.current
    }

    // The live UI splits mutation from persistence so menu and gate state are
    // updated before synchronous user-defaults I/O; this combined form is the
    // repository-level command contract exercised by the focused unit test.
    #[allow(dead_code)]
    fn apply(&mut self, command: MenuCommand) -> Result<(), ()> {
        self.apply_in_memory(command)?;
        self.persist().map_err(|_| ())
    }

    fn apply_in_memory(&mut self, command: MenuCommand) -> Result<(), ()> {
        match command {
            MenuCommand::ResetTrigger => self.current.trigger = TriggerKey::FnGlobe,
            MenuCommand::SetThreshold(threshold) => self.current.threshold = threshold,
            MenuCommand::BeginTriggerAssignment { .. }
            | MenuCommand::SetAppendSpace(_)
            | MenuCommand::SetClipboardRestoreDelay(_)
            | MenuCommand::SetAsrProfile(_)
            | MenuCommand::Boundary(_) => return Err(()),
        }
        Ok(())
    }

    fn select_trigger(&mut self, trigger: TriggerKey) {
        self.current.trigger = trigger;
    }

    fn persist(&mut self) -> Result<(), PreferenceError> {
        self.repository.save(self.current)
    }

    #[cfg(test)]
    fn saved(&self) -> Preferences {
        self.repository.load()
    }
}

fn apply_output_menu_command<R: RawOutputPreferenceStore>(
    command: MenuCommand,
    preferences: &mut OutputPreferenceController<R>,
) -> Result<(), OutputPreferenceError> {
    match command {
        MenuCommand::SetAppendSpace(value) => preferences.set_append_space(value),
        MenuCommand::SetClipboardRestoreDelay(value) => preferences.set_restore_delay(value),
        _ => Ok(()),
    }
}

struct MicrophonePermissionRuntime {
    flow: MicrophonePermissionFlow,
    completion_sender: Sender<()>,
    completions: Receiver<()>,
}

impl Default for MicrophonePermissionRuntime {
    fn default() -> Self {
        let (completion_sender, completions) = mpsc::channel();
        Self {
            flow: MicrophonePermissionFlow::default(),
            completion_sender,
            completions,
        }
    }
}

impl MicrophonePermissionRuntime {
    fn completion_sender(&self) -> Sender<()> {
        self.completion_sender.clone()
    }

    fn permission_needed(
        &mut self,
        authorization: MicrophoneAuthorization,
        boundary: &mut impl MicrophonePermissionBoundary,
    ) {
        self.flow.permission_needed(authorization, boundary);
    }

    fn drain_completions(
        &mut self,
        mut authorization: impl FnMut() -> MicrophoneAuthorization,
        boundary: &mut impl MicrophonePermissionBoundary,
    ) -> bool {
        if self.completions.try_recv().is_err() {
            return false;
        }
        self.flow.request_completed(authorization(), boundary);
        true
    }
}

struct SystemMicrophonePermissionBoundary {
    notifier: EventNotifier,
    completion_sender: Sender<()>,
}

impl SystemMicrophonePermissionBoundary {
    fn completion(&self) -> impl Fn() + Send + Sync + 'static {
        let completion_sender = self.completion_sender.clone();
        let notifier = self.notifier.clone();
        move || {
            notifier.send(&completion_sender, ());
        }
    }
}
impl MicrophonePermissionBoundary for SystemMicrophonePermissionBoundary {
    fn request_access(&mut self) -> bool {
        permissions::request_microphone_access(self.completion())
    }

    fn open_settings(&mut self) -> bool {
        permissions::open_settings(crate::state::PermissionKind::Microphone)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TapState {
    Lost,
    Restored,
}

impl TapState {
    const fn event(self) -> AppEvent {
        match self {
            Self::Lost => AppEvent::EventTapLost,
            Self::Restored => AppEvent::EventTapRestored,
        }
    }
}

#[derive(Default)]
struct DeferredTapState {
    pending: Option<TapState>,
}

impl DeferredTapState {
    fn observe(&mut self, status: &AppStatus, state: TapState) -> Option<AppEvent> {
        if is_dictation_in_flight(status) {
            self.pending = Some(state);
            None
        } else {
            Some(state.event())
        }
    }

    fn take_when_idle(&mut self, status: &AppStatus) -> Option<AppEvent> {
        if is_dictation_in_flight(status) {
            None
        } else {
            self.pending.take().map(TapState::event)
        }
    }
}

#[derive(Default)]
struct AssignmentTracker {
    active_epoch: Option<AssignmentEpoch>,
}

impl AssignmentTracker {
    fn begin(&mut self, epoch: AssignmentEpoch) {
        self.active_epoch = Some(epoch);
    }

    fn cancel_unless_ready(&mut self, status: &AppStatus, control: &HotkeyControl) {
        if status == &AppStatus::Ready {
            return;
        }
        if let Some(epoch) = self.active_epoch.take() {
            control.cancel_assignment(epoch);
        }
        control.cancel_current_assignment();
    }

    fn accept_selection(
        &mut self,
        trigger: TriggerKey,
        epoch: AssignmentEpoch,
        status: &AppStatus,
    ) -> Option<TriggerKey> {
        if status == &AppStatus::Ready && self.active_epoch == Some(epoch) {
            self.active_epoch = None;
            Some(trigger)
        } else {
            None
        }
    }

    fn accept_cancellation(&mut self, epoch: AssignmentEpoch) -> bool {
        if self.active_epoch == Some(epoch) {
            self.active_epoch = None;
            true
        } else {
            false
        }
    }

    #[cfg(test)]
    fn is_active(&self) -> bool {
        self.active_epoch.is_some()
    }
}

const fn is_dictation_in_flight(status: &AppStatus) -> bool {
    matches!(status, AppStatus::Recording | AppStatus::Recognizing)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimerKind {
    AsrWatchdog,
    AutomaticUpdateCheck,
    PollPermissions,
    FinishCapture,
    CaptureLimit,
    RetryInsertion,
    PasteCommand(u64),
    ConfirmPaste(u64),
    RestorePasteboard(u64),
    ResetError,
}

trait PasteInsertion {
    fn paste(&mut self) -> Result<(), InsertError>;
    fn can_confirm_paste(&self) -> bool {
        false
    }
    fn check_paste_confirmation(&self, _budget: Duration) -> Option<bool> {
        None
    }
    fn restore(&mut self) -> Result<(), InsertError>;
    fn restore_after_paste_failure(&mut self, primary: InsertError) -> InsertError;
}

impl PasteInsertion for PendingTextInsertion {
    fn paste(&mut self) -> Result<(), InsertError> {
        PendingTextInsertion::paste(self)
    }

    fn can_confirm_paste(&self) -> bool {
        PendingTextInsertion::can_confirm_paste(self)
    }

    fn check_paste_confirmation(&self, budget: Duration) -> Option<bool> {
        // Do not overlap the AX worker's preparation or block for its lease.
        let Some(_lease) = crate::accessibility_preparation::try_acquire_insertion_probe() else {
            return Some(false);
        };
        PendingTextInsertion::check_paste_confirmation(self, budget)
    }

    fn restore(&mut self) -> Result<(), InsertError> {
        PendingTextInsertion::restore(self)
    }

    fn restore_after_paste_failure(&mut self, primary: InsertError) -> InsertError {
        PendingTextInsertion::restore_after_paste_failure(self, primary)
    }
}

// The lease covers both fresh AX security probes. Clipboard restoration does
// not use AX, so the initial lease ends after paste. Confirmation takes a
// fresh nonblocking lease for each short optional read.
struct ProbeLeasedInsertion<I, G> {
    insertion: I,
    lease: Option<G>,
}

type LeasedTextInsertion = ProbeLeasedInsertion<
    PendingTextInsertion,
    crate::accessibility_preparation::AxProbeLease<'static>,
>;

impl<I, G> ProbeLeasedInsertion<I, G> {
    fn new(insertion: I, lease: G) -> Self {
        Self {
            insertion,
            lease: Some(lease),
        }
    }
}

impl<I: PasteInsertion, G> PasteInsertion for ProbeLeasedInsertion<I, G> {
    fn paste(&mut self) -> Result<(), InsertError> {
        let result = self.insertion.paste();
        self.lease.take();
        result
    }

    fn can_confirm_paste(&self) -> bool {
        self.insertion.can_confirm_paste()
    }

    fn check_paste_confirmation(&self, budget: Duration) -> Option<bool> {
        self.insertion.check_paste_confirmation(budget)
    }

    fn restore(&mut self) -> Result<(), InsertError> {
        let result = self.insertion.restore();
        self.lease.take();
        result
    }

    fn restore_after_paste_failure(&mut self, primary: InsertError) -> InsertError {
        let result = self.insertion.restore_after_paste_failure(primary);
        self.lease.take();
        result
    }
}

enum ProbeAdmission<G> {
    Idle,
    Retry,
    TimedOut(u64),
    Ready(QueuedInsertion, G),
}

fn remember_preparation_deadline(current: &mut Option<Instant>, started: Option<Instant>) {
    // A rejected second capture request must retain the first worker's bound.
    if let Some(deadline) = started {
        *current = Some(deadline);
    }
}

const PASTE_CONFIRM_POLL_MS: u64 = 30;

trait PasteFlowBoundary {
    fn schedule(&mut self, kind: TimerKind, delay_ms: u64);

    fn now(&self) -> Instant {
        Instant::now()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PasteFlowState {
    AwaitingPaste,
    AwaitingRestore,
    Finished,
}

#[derive(Debug, PartialEq, Eq)]
enum PasteOutcome {
    Delivered,
    PasteFailed(InsertError),
    Restored(Result<(), InsertError>),
}

impl PasteOutcome {
    fn foreground_event(&self, generation: u64, capture: &DictationCapture) -> Option<AppEvent> {
        match self {
            Self::Delivered if generation == capture.generation => {
                Some(AppEvent::PasteFinished(Ok(())))
            }
            Self::PasteFailed(error) if generation == capture.generation => {
                Some(AppEvent::PasteFinished(Err(*error)))
            }
            Self::Restored(Err(_))
                if generation == capture.latest_started_generation
                    && capture.phase == CapturePhase::Inactive =>
            {
                Some(AppEvent::ClipboardRestoreFailed)
            }
            _ => None,
        }
    }
}

struct PasteFlow<I> {
    insertion: I,
    generation: u64,
    state: PasteFlowState,
    restore_delay: ClipboardRestoreDelay,
    restore_deadline: Option<Instant>,
}

impl<I: PasteInsertion> PasteFlow<I> {
    fn begin(
        generation: u64,
        insertion: I,
        restore_delay: ClipboardRestoreDelay,
        boundary: &mut impl PasteFlowBoundary,
    ) -> Self {
        boundary.schedule(
            TimerKind::PasteCommand(generation),
            PASTEBOARD_SETTLE_DELAY_MS,
        );
        Self {
            insertion,
            generation,
            state: PasteFlowState::AwaitingPaste,
            restore_delay,
            restore_deadline: None,
        }
    }

    fn expects_timer(&self, kind: TimerKind) -> bool {
        matches!((self.state, kind),
            (PasteFlowState::AwaitingPaste, TimerKind::PasteCommand(generation))
            | (PasteFlowState::AwaitingRestore, TimerKind::ConfirmPaste(generation) | TimerKind::RestorePasteboard(generation))
            if generation == self.generation)
    }

    fn handle_timer(
        &mut self,
        kind: TimerKind,
        boundary: &mut impl PasteFlowBoundary,
    ) -> Option<PasteOutcome> {
        if !self.expects_timer(kind) {
            return None;
        }
        match self.state {
            PasteFlowState::AwaitingPaste => match self.insertion.paste() {
                Ok(()) => {
                    self.state = PasteFlowState::AwaitingRestore;
                    let now = boundary.now();
                    let delay_ms = self.restore_delay.millis();
                    self.restore_deadline = Some(now + Duration::from_millis(delay_ms));
                    if self.insertion.can_confirm_paste() {
                        boundary.schedule(
                            TimerKind::ConfirmPaste(self.generation),
                            PASTE_CONFIRM_POLL_MS,
                        );
                    } else {
                        boundary.schedule(TimerKind::RestorePasteboard(self.generation), delay_ms);
                    }
                    Some(PasteOutcome::Delivered)
                }
                Err(primary) => {
                    let error = self.insertion.restore_after_paste_failure(primary);
                    self.state = PasteFlowState::Finished;
                    Some(PasteOutcome::PasteFailed(error))
                }
            },
            PasteFlowState::AwaitingRestore => {
                if matches!(kind, TimerKind::ConfirmPaste(_)) {
                    return self.poll_confirmation(boundary);
                }
                Some(self.finish_restore())
            }
            PasteFlowState::Finished => None,
        }
    }

    fn poll_confirmation(&mut self, boundary: &mut impl PasteFlowBoundary) -> Option<PasteOutcome> {
        let deadline = self
            .restore_deadline
            .expect("paste sets the restore deadline");
        let remaining = deadline.saturating_duration_since(boundary.now());
        if remaining.is_zero() {
            return Some(self.finish_restore());
        }
        let confirmed = self.insertion.check_paste_confirmation(remaining);
        if confirmed == Some(true) {
            return Some(self.finish_restore());
        }
        let remaining = deadline.saturating_duration_since(boundary.now());
        if remaining.is_zero() {
            return Some(self.finish_restore());
        }
        if confirmed == Some(false) && remaining > Duration::from_millis(PASTE_CONFIRM_POLL_MS) {
            boundary.schedule(
                TimerKind::ConfirmPaste(self.generation),
                PASTE_CONFIRM_POLL_MS,
            );
        } else {
            let delay_ms = remaining.as_nanos().div_ceil(1_000_000) as u64;
            boundary.schedule(TimerKind::RestorePasteboard(self.generation), delay_ms);
        }
        None
    }

    fn finish_restore(&mut self) -> PasteOutcome {
        let result = self.insertion.restore();
        self.state = PasteFlowState::Finished;
        PasteOutcome::Restored(result)
    }

    fn is_finished(&self) -> bool {
        self.state == PasteFlowState::Finished
    }

    fn restore_on_shutdown(&mut self) -> Result<(), InsertError> {
        if self.is_finished() {
            return Ok(());
        }
        let result = self.insertion.restore();
        self.state = PasteFlowState::Finished;
        result
    }
}

// Only recognized text waits here; no audio, native objects or hotkeys are queued.
struct QueuedInsertion {
    generation: u64,
    text: String,
    append_space: bool,
}

#[derive(Default)]
struct InsertionQueue(Option<QueuedInsertion>);

impl InsertionQueue {
    fn park(&mut self, insertion: QueuedInsertion) -> bool {
        if self.0.is_some() {
            return false;
        }
        self.0 = Some(insertion);
        true
    }

    fn discard_unless_current(&mut self, capture: &DictationCapture, status: &AppStatus) {
        if self.0.as_ref().is_some_and(|queued| {
            queued.generation != capture.generation
                || capture.phase != CapturePhase::Inserting
                || *status != AppStatus::Recognizing
        }) {
            self.0 = None;
        }
    }

    fn take_with_probe<G>(
        &mut self,
        paste_pending: bool,
        preparation_deadline: Option<Instant>,
        now: Instant,
        acquire: impl FnOnce() -> Option<G>,
    ) -> ProbeAdmission<G> {
        if paste_pending || self.0.is_none() {
            return ProbeAdmission::Idle;
        }
        if let Some(lease) = acquire() {
            return ProbeAdmission::Ready(self.take_if_unblocked(false).unwrap(), lease);
        }
        // Never start AX while preparation owns the global timeout. A stalled
        // OS call must not keep recognized text pending beyond its deadline.
        if preparation_deadline.is_none_or(|deadline| now >= deadline) {
            ProbeAdmission::TimedOut(self.take_if_unblocked(false).unwrap().generation)
        } else {
            ProbeAdmission::Retry
        }
    }

    fn take_if_unblocked(&mut self, paste_pending: bool) -> Option<QueuedInsertion> {
        if paste_pending {
            None
        } else {
            self.0.take()
        }
    }
}

fn capture_start_allowed(
    status: &AppStatus,
    paste_state: Option<PasteFlowState>,
    queued: bool,
) -> bool {
    *status == AppStatus::Ready && paste_state != Some(PasteFlowState::AwaitingPaste) && !queued
}

struct TimerContext {
    kind: TimerKind,
    active: Cell<bool>,
    fired: Cell<bool>,
    queue: Rc<RefCell<VecDeque<Rc<TimerContext>>>>,
    notifier: EventNotifier,
}
struct ScheduledTimer {
    timer: CFRunLoopTimer,
    context: Rc<TimerContext>,
}
impl ScheduledTimer {
    fn new(
        run_loop: &CFRunLoop,
        queue: Rc<RefCell<VecDeque<Rc<TimerContext>>>>,
        notifier: EventNotifier,
        kind: TimerKind,
        delay_ms: u64,
    ) -> Self {
        let context = Rc::new(TimerContext {
            kind,
            active: Cell::new(true),
            fired: Cell::new(false),
            queue,
            notifier,
        });
        let mut cf_context = CFRunLoopTimerContext {
            version: 0,
            info: Rc::as_ptr(&context).cast_mut().cast(),
            retain: Some(retain_timer_context),
            release: Some(release_timer_context),
            copyDescription: None,
        };
        let timer = CFRunLoopTimer::new(
            CFDate::now().abs_time() + milliseconds_to_seconds(delay_ms),
            0.0,
            0,
            0,
            timer_fired,
            &mut cf_context,
        );
        run_loop.add_timer(&timer, unsafe { kCFRunLoopCommonModes });
        Self { timer, context }
    }
    fn remove(self, run_loop: &CFRunLoop) {
        self.context.active.set(false);
        unsafe {
            core_foundation::runloop::CFRunLoopTimerInvalidate(self.timer.as_concrete_TypeRef())
        };
        run_loop.remove_timer(&self.timer, unsafe { kCFRunLoopCommonModes });
    }
}
impl Drop for ScheduledTimer {
    fn drop(&mut self) {
        self.context.active.set(false);
        unsafe {
            core_foundation::runloop::CFRunLoopTimerInvalidate(self.timer.as_concrete_TypeRef())
        };
    }
}
extern "C" fn retain_timer_context(info: *const c_void) -> *const c_void {
    unsafe { Rc::increment_strong_count(info.cast::<TimerContext>()) };
    info
}
extern "C" fn release_timer_context(info: *const c_void) {
    unsafe { drop(Rc::from_raw(info.cast::<TimerContext>())) };
}
const fn milliseconds_to_seconds(milliseconds: u64) -> f64 {
    milliseconds as f64 / 1_000.0
}
extern "C" fn timer_fired(_timer: CFRunLoopTimerRef, raw_context: *mut c_void) {
    let result = catch_unwind(AssertUnwindSafe(|| unsafe {
        let ptr = raw_context.cast::<TimerContext>();
        Rc::increment_strong_count(ptr);
        let context = Rc::from_raw(ptr);
        // Timer callbacks never borrow Runtime, including during initialization
        // and nested AppKit loops. Each token fires once and is invalidated on
        // cancellation; a deferred old generation cannot cancel a newer timer.
        if context.active.get() && !context.fired.replace(true) {
            context.queue.borrow_mut().push_back(context.clone());
            context.notifier.notify();
        }
    }));
    if result.is_err() {
        tracing::error!(error_category = "timer_callback_panic");
    }
}

// FIFO fences bound the prefix without copying it or allowing later arrivals
// to prolong it. At most one clipboard completion and one open preflight exist.
#[derive(Default)]
struct HotkeyPreflight {
    next: u64,
    paste: Option<(u64, u64, PasteOutcome)>,
    restored: Option<(u64, PasteOutcome)>,
    open: Option<(u64, UpdaterState)>,
    assignment: Option<(u64, HotkeySignal)>,
}
impl HotkeyPreflight {
    // Restoration may complete before the keyboard queue reaches the paste marker.
    fn defer_restore(&mut self, generation: u64, outcome: PasteOutcome) -> Option<PasteOutcome> {
        if matches!(outcome, PasteOutcome::Restored(_))
            && self
                .paste
                .as_ref()
                .is_some_and(|(_, origin, _)| *origin == generation)
        {
            self.restored = Some((generation, outcome));
            None
        } else {
            Some(outcome)
        }
    }

    fn take_paste(&mut self, marker: u64) -> Option<(u64, PasteOutcome)> {
        if self.paste.as_ref().is_none_or(|(id, _, _)| *id != marker) {
            return None;
        }
        self.paste
            .take()
            .map(|(_, generation, outcome)| (generation, outcome))
    }
    fn take_open(&mut self, marker: u64) -> Option<UpdaterState> {
        if self.open.as_ref().is_none_or(|(id, _)| *id != marker) {
            return None;
        }
        self.open.take().map(|(_, state)| state)
    }
    fn marker(&mut self) -> u64 {
        self.next = self
            .next
            .checked_add(1)
            .expect("hotkey boundary identity exhausted");
        self.next
    }
}

#[derive(Default, PartialEq, Eq)]
enum CapturePhase {
    #[default]
    Inactive,
    Recording,
    Preparing,
    Submitted,
    Inserting,
}

/// Dictation identity survives controller status changes. Recognizing alone is
/// insufficient: a later dictation can have the same status as a cancelled one.
#[derive(Default)]
struct DictationCapture {
    generation: u64,
    latest_started_generation: u64,
    phase: CapturePhase,
}

impl DictationCapture {
    fn begin(&mut self) {
        self.abandon();
        self.latest_started_generation = self.generation;
        self.phase = CapturePhase::Recording;
    }

    fn abandon(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.phase = CapturePhase::Inactive;
    }

    fn abandon_unless_active(&mut self, status: &AppStatus) -> bool {
        if self.phase != CapturePhase::Inactive
            && !matches!(status, AppStatus::Recording | AppStatus::Recognizing)
        {
            self.abandon();
            true
        } else {
            false
        }
    }

    fn accept_recognition(&mut self, generation: Option<u64>) -> bool {
        if generation != Some(self.generation) || self.phase != CapturePhase::Submitted {
            return false;
        }
        self.phase = CapturePhase::Inserting;
        true
    }

    fn expect_preparation(&mut self) -> Option<u64> {
        if self.phase != CapturePhase::Recording {
            return None;
        }
        self.phase = CapturePhase::Preparing;
        Some(self.generation)
    }

    fn accept(&mut self, generation: u64, status: &AppStatus) -> bool {
        if self.phase != CapturePhase::Preparing
            || self.generation != generation
            || *status != AppStatus::Recognizing
        {
            return false;
        }
        self.phase = CapturePhase::Submitted;
        true
    }
}

#[derive(Default)]
struct AsrRecovery {
    paths: Option<ModelPaths>,
    attempted: bool,
    unavailable: bool,
}

impl AsrRecovery {
    fn failure(&mut self) -> Option<ModelPaths> {
        if self.attempted || self.unavailable {
            self.unavailable = true;
            return None;
        }
        self.attempted = true;
        let paths = self.paths.clone();
        self.unavailable = paths.is_none();
        paths
    }

    fn retry(&mut self) -> Option<ModelPaths> {
        if !self.unavailable {
            return None;
        }
        let paths = self.paths.clone()?;
        self.unavailable = false;
        self.attempted = true;
        Some(paths)
    }

    fn loaded(&mut self) {
        self.attempted = false;
        self.unavailable = false;
    }
}

const ASR_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Default)]
struct AsrShutdown {
    started: Option<Instant>,
    failure_reported: bool,
}
impl AsrShutdown {
    fn begin(&mut self, now: Instant) -> bool {
        if self.started.is_some() {
            return false;
        }
        self.started = Some(now);
        true
    }
    fn report_failure(&mut self, now: Instant, cleaned: bool, cleanup_failed: bool) -> bool {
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

/// Main-thread owner of the reducer and every macOS UI/input component.
pub struct Runtime {
    controller: AppController,
    menu: MenuBar,
    preferences: RuntimePreferences<SystemPreferenceStore>,
    output_preferences: OutputPreferenceController<SystemOutputPreferenceStore>,
    asr_preferences: AsrPreferenceController<SystemAsrPreferenceStore>,
    menu_commands: Receiver<MenuCommand>,
    menu_sender: Sender<MenuCommand>,
    hotkey_control: HotkeyControl,
    assignment: AssignmentTracker,
    menu_readiness: MenuReadiness,
    recorder: AudioRecorder,
    audio_preparation: AudioPreparationTask,
    dictation_capture: DictationCapture,
    hotkey: Option<HotkeyListener>,
    hotkey_sender: Sender<HotkeySignal>,
    hotkey_events: Receiver<HotkeySignal>,
    asr: AsrTask,
    asr_recovery: AsrRecovery,
    asr_generation: Option<u64>,
    asr_phase_started: Option<(&'static str, Instant)>,
    asr_shutdown: AsrShutdown,
    model_preparation: Option<ModelPreparationTask>,
    permission_migration: Option<PermissionMigrationTask>,
    prepared_model_paths: Option<ModelPaths>,
    permission_build_identity: Option<BuildIdentity>,
    updater: Option<SystemUpdaterLane>,
    orderly_quit: OrderlyQuitGate,
    run_loop: CFRunLoop,
    event_source: Rc<EventSource>,
    notifier: EventNotifier,
    timer_events: Rc<RefCell<VecDeque<Rc<TimerContext>>>>,
    next_lane: usize,
    preflight: HotkeyPreflight,
    asr_timer: Option<ScheduledTimer>,
    asr_timer_deadline: Option<Instant>,
    cleanup_check_ms: u64,
    permission_retry: PermissionRetry,
    permission_setup_started: bool,
    updater_timer: Option<ScheduledTimer>,
    permission_timer: Option<ScheduledTimer>,
    finish_timer: Option<ScheduledTimer>,
    capture_limit_timer: Option<ScheduledTimer>,
    insertion_timer: Option<ScheduledTimer>,
    error_timer: Option<ScheduledTimer>,
    pending_insertion: Option<PasteFlow<LeasedTextInsertion>>,
    insertion_queue: InsertionQueue,
    accessibility_preparation_deadline: Option<Instant>,
    applied_permissions: PermissionSnapshot,
    microphone_permissions: MicrophonePermissionRuntime,
    tap_needs_retry: bool,
    deferred_tap_state: DeferredTapState,
    _pin: PhantomPinned,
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
fn pump_until_cleanup<T>(
    owner: &mut Pin<Box<T>>,
    mut step: impl for<'access> FnMut(Pin<&'access mut T>) -> bool,
    mut pump: impl FnMut(),
) {
    pump_until_cleanup_guarded(owner, || (), &mut step, &mut pump);
}

fn pump_until_cleanup_guarded<T, G>(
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

impl Runtime {
    /// Creates and starts the complete runtime. The returned box must remain
    /// alive until `NSApplication::run` returns.
    pub fn start(mtm: MainThreadMarker) -> Pin<Box<Self>> {
        let updater_config = match load_production_updater_config() {
            Ok(config) => config,
            Err(error) => {
                tracing::error!(
                    error_category = "updater_production_config",
                    error = %error
                );
                None
            }
        };
        Self::start_with_updater_config(mtm, updater_config)
    }

    pub(crate) fn start_with_updater_config(
        _mtm: MainThreadMarker,
        updater_config: Option<UpdaterLaunchConfig>,
    ) -> Pin<Box<Self>> {
        // Source allocation fails before any worker is launched. It is not
        // callable until attach after the initialization pointee borrow ends.
        let event_source = Rc::new(EventSource::new(CFRunLoop::get_main()));
        let notifier = event_source.notifier();
        let (hotkey_sender, hotkey_events) = mpsc::channel();
        let (menu_sender, menu_commands) = mpsc::channel();
        let asr_preferences = AsrPreferenceController::load(SystemAsrPreferenceStore::standard());
        let asr = AsrTask::spawn_notified(notifier.clone(), asr_preferences.snapshot().active);
        let (model_preparation_events, model_preparation_worker) =
            spawn_model_preparation_worker(notifier.clone());
        let model_preparation =
            ModelPreparationTask::new(model_preparation_events, model_preparation_worker);
        let preference_repository = PreferenceRepository::new(SystemPreferenceStore::new());
        let preferences = preference_repository.load();
        let output_preferences = OutputPreferenceController::load(OutputPreferenceRepository::new(
            SystemOutputPreferenceStore::standard(),
        ));
        let append_space = output_preferences.current().append_space;
        let hotkey_control = HotkeyControl::new(preferences);
        let menu_readiness = MenuReadiness::new(false);
        let updater =
            updater_config.map(|config| SystemUpdaterLane::production(config, notifier.clone()));

        let mut runtime = Box::pin(Self {
            controller: AppController::new(),
            menu: MenuBar::new_notified(
                preferences,
                append_space,
                menu_sender.clone(),
                hotkey_control.clone(),
                menu_readiness.clone(),
                notifier.clone(),
            ),
            preferences: RuntimePreferences::new(preferences, preference_repository),
            output_preferences,
            asr_preferences,
            menu_commands,
            menu_sender,
            hotkey_control,
            assignment: AssignmentTracker::default(),
            menu_readiness,
            recorder: AudioRecorder::new(),
            audio_preparation: AudioPreparationTask::spawn_notified(notifier.clone()),
            dictation_capture: DictationCapture::default(),
            hotkey: None,
            hotkey_sender,
            hotkey_events,
            asr,
            asr_recovery: AsrRecovery::default(),
            asr_generation: None,
            asr_phase_started: None,
            asr_shutdown: AsrShutdown::default(),
            model_preparation: Some(model_preparation),
            permission_migration: None,
            prepared_model_paths: None,
            permission_build_identity: None,
            updater,
            orderly_quit: OrderlyQuitGate::default(),
            run_loop: CFRunLoop::get_main(),
            event_source: event_source.clone(),
            notifier,
            timer_events: Rc::default(),
            next_lane: 0,
            preflight: HotkeyPreflight::default(),
            asr_timer: None,
            asr_timer_deadline: None,
            cleanup_check_ms: 10,
            permission_retry: PermissionRetry::default(),
            permission_setup_started: false,
            updater_timer: None,
            permission_timer: None,
            finish_timer: None,
            capture_limit_timer: None,
            insertion_timer: None,
            error_timer: None,
            pending_insertion: None,
            insertion_queue: InsertionQueue::default(),
            accessibility_preparation_deadline: None,
            applied_permissions: PermissionSnapshot::default(),
            microphone_permissions: MicrophonePermissionRuntime::default(),
            tap_needs_retry: false,
            deferred_tap_state: DeferredTapState::default(),
            _pin: PhantomPinned,
        });

        // SAFETY: The runtime has just been pinned, contains `PhantomPinned`,
        // and is never exposed without its `Pin`. Its source may therefore
        // retain this address until `Drop` closes the event source.
        let initialization_guard = event_source.suspend();
        let runtime_ref = unsafe { Pin::as_mut(&mut runtime).get_unchecked_mut() };
        let pointer = runtime_ref as *mut Runtime;
        runtime_ref
            .menu
            .render_asr_profile(runtime_ref.asr_preferences.snapshot());
        runtime_ref
            .menu
            .render_clipboard_restore_delay(runtime_ref.output_preferences.current().restore_delay);
        runtime_ref.initialize_updater();
        tracing::info!(
            lifecycle = "started",
            state = status_name(runtime_ref.controller.status())
        );
        event_source.set_handler(move || unsafe { (*pointer).drain_events() });
        // runtime_ref's last use is above. Release the setup guard only after
        // initialization access ends, then register through the separate owner.
        drop(initialization_guard);
        event_source.attach();
        runtime
    }

    fn initialize_updater(&mut self) {
        let effects = self
            .updater
            .as_mut()
            .map(SystemUpdaterLane::launch)
            .unwrap_or_default();
        self.apply_updater_effects(effects);
        self.render_updater_menu();
    }

    fn start_permission_setup(&mut self) {
        self.permission_setup_started = true;
        self.permission_retry.restart();
        self.poll_permissions();
    }

    fn handle_timer(&mut self, kind: TimerKind) {
        match kind {
            TimerKind::AsrWatchdog => {
                cancel_timer(&self.run_loop, &mut self.asr_timer);
                self.asr_timer_deadline = None;
            }
            TimerKind::AutomaticUpdateCheck => self.handle_automatic_update_timer(),
            TimerKind::PollPermissions => {
                cancel_timer(&self.run_loop, &mut self.permission_timer);
                self.poll_permissions();
            }
            TimerKind::FinishCapture => self.finish_capture(),
            TimerKind::CaptureLimit => {
                self.dispatch(AppEvent::CaptureLimitReached);
            }
            TimerKind::RetryInsertion => self.drain_insertion_queue(),
            TimerKind::PasteCommand(_)
            | TimerKind::ConfirmPaste(_)
            | TimerKind::RestorePasteboard(_) => {
                self.advance_pending_paste(kind);
            }
            TimerKind::ResetError => self.dispatch(AppEvent::ErrorTimerFired),
        }
    }

    fn handle_automatic_update_timer(&mut self) {
        cancel_timer(&self.run_loop, &mut self.updater_timer);
        let effects = self
            .updater
            .as_mut()
            .map(SystemUpdaterLane::automatic_check_due)
            .unwrap_or_default();
        self.apply_updater_effects(effects);
        self.render_updater_menu();
    }

    fn apply_updater_effects(&mut self, effects: Vec<UpdaterRuntimeEffect>) {
        for effect in effects {
            match effect {
                UpdaterRuntimeEffect::ScheduleAt(deadline) => {
                    self.replace_updater_timer(deadline);
                }
                UpdaterRuntimeEffect::RequestOrderlyQuit => self.orderly_quit.request(),
            }
        }
    }

    fn replace_updater_timer(&mut self, deadline: u64) {
        cancel_timer(&self.run_loop, &mut self.updater_timer);
        let delay_ms = deadline
            .saturating_sub(SystemClock.now())
            .saturating_mul(1_000);
        self.updater_timer = Some(ScheduledTimer::new(
            &self.run_loop,
            self.timer_events.clone(),
            self.notifier.clone(),
            TimerKind::AutomaticUpdateCheck,
            delay_ms,
        ));
    }

    fn drain_events(&mut self) {
        let started = Instant::now();
        let mut next_lane = self.next_lane;
        let continuation = drain_event_lanes(
            &mut next_lane,
            |lane| self.drain_lane(lane),
            || started.elapsed(),
        );
        self.next_lane = next_lane;
        if self.controller.status() == &AppStatus::AsrCleanupPending && self.asr.retry_ready() {
            self.dispatch(AppEvent::AsrUnavailable);
        }
        self.try_orderly_quit();
        self.refresh_asr_watchdog();
        if continuation {
            self.notifier.notify();
        }
    }

    fn drain_lane(&mut self, lane: usize) -> bool {
        if lane == 0 {
            let event = self.timer_events.borrow_mut().pop_front();
            if let Some(event) = event {
                if event.active.get() {
                    self.handle_timer(event.kind);
                }
                return true;
            }
            return false;
        }
        if self.asr_shutdown.started.is_some() {
            return false;
        }
        match lane {
            1 => self.drain_menu_actions(),
            2 => self.drain_updater_worker_results(),
            3 => self.drain_updater_actions(),
            4 => self.drain_model_preparation(),
            5 => self.drain_permission_migration(),
            6 => self.drain_microphone_permission_completions(),
            7 => match self.menu_commands.try_recv() {
                Ok(command) => {
                    self.handle_menu_command(command);
                    true
                }
                Err(_) => false,
            },
            8 if self.preflight.assignment.is_some() => false,
            8 => match self.hotkey_events.try_recv() {
                Ok(signal) => {
                    if matches!(
                        signal,
                        HotkeySignal::AssignmentSelected { .. }
                            | HotkeySignal::AssignmentCancelled { .. }
                    ) {
                        let marker = self.preflight.marker();
                        if self
                            .notifier
                            .send(&self.menu_sender, MenuCommand::Boundary(marker))
                        {
                            self.preflight.assignment = Some((marker, signal));
                        } else {
                            self.begin_shutdown();
                        }
                    } else {
                        self.handle_hotkey(signal);
                    }
                    true
                }
                Err(_) => false,
            },
            9 => self.drain_audio_preparation(),
            10 => self.drain_asr_result(),
            _ => unreachable!(),
        }
    }

    fn drain_asr_result(&mut self) -> bool {
        let Some(result) = self.asr.poll_one(Instant::now()) else {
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
            if let Some((phase, started)) = self.asr_phase_started.take() {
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
                    .accept_recognition(self.asr_generation.take())
                {
                    self.dispatch(AppEvent::RecognitionFinished(result));
                }
            }
            Some(Err(error)) => self.handle_asr_error(error),
            None => {} // consumed stale completion still counts toward budget
        }
        true
    }

    fn refresh_asr_watchdog(&mut self) {
        let cleanup_pending = (self.controller.status() == &AppStatus::AsrCleanupPending
            && !self.asr.retry_ready())
            || (self.asr_shutdown.started.is_some() && !self.asr.cleanup_complete());
        let now = Instant::now();
        let deadline = asr_wake_deadline(
            now,
            self.asr.next_deadline(),
            cleanup_pending,
            self.asr_timer_deadline,
            &mut self.cleanup_check_ms,
        );
        if deadline == self.asr_timer_deadline {
            return;
        }
        cancel_timer(&self.run_loop, &mut self.asr_timer);
        self.asr_timer_deadline = deadline;
        if let Some(deadline) = deadline {
            // Ceiling, minimum 1 ms: an early CF firing cannot create a spin.
            let delay = deadline
                .saturating_duration_since(now)
                .as_nanos()
                .div_ceil(1_000_000)
                .max(1) as u64;
            self.asr_timer = Some(ScheduledTimer::new(
                &self.run_loop,
                self.timer_events.clone(),
                self.notifier.clone(),
                TimerKind::AsrWatchdog,
                delay,
            ));
        }
    }

    fn handle_asr_error(&mut self, error: AsrTaskError) {
        tracing::error!(error_category = "asr_worker", error = ?error);
        self.asr_phase_started = None;
        // Cleanup checks must not inherit the retired operation's (possibly
        // minutes-away) watchdog deadline.
        cancel_timer(&self.run_loop, &mut self.asr_timer);
        self.asr_timer_deadline = None;
        self.asr.invalidate();
        self.asr_generation = None;
        cancel_timer(&self.run_loop, &mut self.error_timer);
        self.dispatch(AppEvent::AsrUnavailable);
        if let Some(paths) = self.asr_recovery.failure() {
            self.reload_asr(paths);
        } else if !self.asr.retry_ready() {
            self.dispatch(AppEvent::AsrCleanupPending);
        }
    }

    fn reload_asr(&mut self, paths: ModelPaths) {
        if self.asr_shutdown.started.is_some() {
            return;
        }
        self.dispatch(AppEvent::AsrRecoveryStarted);
        if let Err(error) = self.send_asr(
            AsrCommand::Load(paths),
            performance_diagnostics::ASR_WORKER_LOAD,
        ) {
            tracing::error!(error_category = "asr_reload", error = ?error);
            self.asr_recovery.unavailable = true;
            self.dispatch(if self.asr.retry_ready() {
                AppEvent::AsrUnavailable
            } else {
                AppEvent::AsrCleanupPending
            });
        }
    }

    fn retry_asr(&mut self) {
        if self.controller.status() != &AppStatus::AsrUnavailable {
            return;
        }
        if self.asr.prepare_explicit_retry() {
            if let Some(paths) = self.asr_recovery.retry() {
                self.reload_asr(paths);
            }
        } else {
            self.dispatch(AppEvent::AsrCleanupPending);
        }
    }

    fn drain_model_preparation(&mut self) -> bool {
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

    fn retry_permission_migration(&mut self) {
        if self.permission_migration.is_some() {
            return;
        }
        let Some(paths) = self.prepared_model_paths.take() else {
            return;
        };
        self.begin_permission_migration(paths);
    }

    fn drain_permission_migration(&mut self) -> bool {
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
                if let Err(error) = self.send_asr(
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

    fn begin_model_preparation(&mut self) {
        if self.model_preparation.is_some() {
            return;
        }
        self.dispatch(AppEvent::ModelPreparationStarted);
        let (events, worker) = spawn_model_preparation_worker(self.notifier.clone());
        self.model_preparation = Some(ModelPreparationTask::new(events, worker));
    }

    fn drain_menu_actions(&mut self) -> bool {
        let Some(action) = self.menu.take_action() else {
            return false;
        };
        match action {
            MenuAction::Quit => self.begin_shutdown(),
            MenuAction::RefreshPermissions => self.refresh_permissions_from_interaction(),
            MenuAction::RetryAsr => {
                self.refresh_permissions_from_interaction();
                self.retry_asr();
            }
            MenuAction::OpenPermission(permission) => {
                self.refresh_permissions_from_interaction();
                if !permissions::open_settings(permission) {
                    tracing::warn!(error_category = "open_permission_settings");
                }
            }
            MenuAction::RetryModelPreparation => self.begin_model_preparation(),
            MenuAction::RetryPermissionMigration => self.retry_permission_migration(),
        }
        true
    }

    fn drain_updater_worker_results(&mut self) -> bool {
        let Some(updater) = self.updater.as_mut() else {
            return false;
        };
        let (effects, handled) = updater.poll_worker_result();
        self.apply_updater_effects(effects);
        if handled {
            self.render_updater_menu();
        }
        handled
    }

    fn drain_updater_actions(&mut self) -> bool {
        // Park only the already-queued open preflight, preserving FIFO actions.
        if self.preflight.open.is_some() {
            return false;
        }
        if let Some(action) = self.menu.take_updater_action() {
            if self.updater.is_none() {
                return true;
            }
            let effects = match action {
                UpdaterMenuAction::CheckForUpdates => self
                    .updater
                    .as_mut()
                    .map(SystemUpdaterLane::manual_check)
                    .unwrap_or_default(),
                UpdaterMenuAction::DownloadUpdate => self
                    .updater
                    .as_mut()
                    .map(SystemUpdaterLane::request_download)
                    .unwrap_or_default(),
                UpdaterMenuAction::RetryUpdate => {
                    let retry_is_manual_check = matches!(
                        self.updater.as_ref().map(SystemUpdaterLane::state),
                        Some(UpdaterState::Failed {
                            retry: RetryAction::ManualCheck,
                            ..
                        })
                    );
                    if retry_is_manual_check {
                        self.updater
                            .as_mut()
                            .map(SystemUpdaterLane::manual_check)
                            .unwrap_or_default()
                    } else {
                        self.updater
                            .as_mut()
                            .map(SystemUpdaterLane::retry)
                            .unwrap_or_default()
                    }
                }
                UpdaterMenuAction::OpenDownloadedUpdate => {
                    if !updater_open_allowed(self.controller.status(), self.clipboard_busy()) {
                        return true;
                    }
                    let marker = self.preflight.marker();
                    let state = self.updater.as_ref().unwrap().state().clone();
                    if self
                        .notifier
                        .send(&self.hotkey_sender, HotkeySignal::Boundary(marker))
                    {
                        self.preflight.open = Some((marker, state));
                    }
                    Vec::new()
                }
            };
            self.apply_updater_effects(effects);
            self.render_updater_menu();
            true
        } else {
            false
        }
    }

    fn clipboard_busy(&self) -> bool {
        self.pending_insertion.is_some() || self.insertion_queue.0.is_some()
    }

    fn render_updater_menu(&self) {
        let open_enabled = updater_open_allowed(self.controller.status(), self.clipboard_busy());
        self.menu.render_updater(
            self.updater.as_ref().map(SystemUpdaterLane::state),
            open_enabled,
            self.updater
                .as_ref()
                .and_then(SystemUpdaterLane::last_open_failure),
        );
    }

    fn begin_shutdown(&mut self) {
        if !self.asr_shutdown.begin(Instant::now()) {
            return;
        }
        self.menu_readiness.set_ready(false);
        self.dictation_capture.abandon();
        self.asr_generation = None;
        self.insertion_queue.0 = None;
        self.preflight = HotkeyPreflight::default();
        self.audio_preparation.stop();
        self.recorder.abort();
        self.hotkey.take();
        self.cancel_finish_timer();
        self.cancel_capture_limit_timer();
        cancel_timer(&self.run_loop, &mut self.permission_timer);
        cancel_timer(&self.run_loop, &mut self.updater_timer);
        cancel_timer(&self.run_loop, &mut self.error_timer);
        cancel_timer(&self.run_loop, &mut self.insertion_timer);
        if let Some(mut flow) = self.pending_insertion.take() {
            if flow.restore_on_shutdown().is_err() {
                tracing::warn!(error_category = "pasteboard_restore_on_shutdown");
            }
        }
        cancel_timer(&self.run_loop, &mut self.asr_timer);
        self.asr_timer_deadline = None;
        self.asr.stop();
    }

    fn try_orderly_quit(&mut self) {
        if self.asr_shutdown.started.is_none()
            && self.orderly_quit.take_if_ready(
                self.controller.status(),
                self.pending_insertion.is_some() || self.insertion_queue.0.is_some(),
            )
        {
            self.begin_shutdown();
        }
        if self.asr_shutdown.started.is_none() {
            return;
        }
        let cleaned = self.asr.cleanup_complete();
        if self
            .asr_shutdown
            .report_failure(Instant::now(), cleaned, self.asr.cleanup_failed())
        {
            tracing::error!(error_category = "asr_shutdown_cleanup_pending");
        }
        if cleaned {
            let mtm = unsafe { MainThreadMarker::new_unchecked() };
            let application = NSApplication::sharedApplication(mtm);
            unsafe { application.terminate(None) };
        }
    }

    /// One scoped pointee access for the owner-handle shutdown pump. This
    /// function never explicitly pumps callbacks. Native restoration may pump;
    /// the owner-handle caller holds the shared source guard for that interval.
    fn shutdown_after_run_step(self: Pin<&mut Self>) -> bool {
        let runtime = unsafe { self.get_unchecked_mut() };
        runtime.begin_shutdown();
        runtime.refresh_asr_watchdog();
        let cleaned = runtime.asr.cleanup_complete();
        if runtime.asr_shutdown.report_failure(
            Instant::now(),
            cleaned,
            runtime.asr.cleanup_failed(),
        ) {
            tracing::error!(error_category = "asr_shutdown_cleanup_pending");
        }
        cleaned
    }

    fn drain_microphone_permission_completions(&mut self) -> bool {
        let mut boundary = SystemMicrophonePermissionBoundary {
            notifier: self.notifier.clone(),
            completion_sender: self.microphone_permissions.completion_sender(),
        };
        let should_repoll = self.microphone_permissions.drain_completions(
            SystemPermissionProbe::microphone_authorization,
            &mut boundary,
        );
        if should_repoll {
            self.refresh_permissions_from_interaction();
        }
        should_repoll
    }

    fn handle_hotkey(&mut self, signal: HotkeySignal) {
        match signal {
            HotkeySignal::Boundary(marker) => self.complete_hotkey_preflight(marker),
            HotkeySignal::Pressed => {
                // Probe before TriggerPressed changes Ready to Recording.
                if self.controller.status() == &AppStatus::Ready
                    || matches!(self.controller.status(), AppStatus::PermissionBlocked(_))
                {
                    self.refresh_permissions_from_interaction();
                }
                if capture_start_allowed(
                    self.controller.status(),
                    self.pending_insertion.as_ref().map(|flow| flow.state),
                    self.insertion_queue.0.is_some(),
                ) {
                    self.dispatch(AppEvent::TriggerPressed);
                }
            }
            HotkeySignal::Released { short } => {
                self.dispatch(AppEvent::TriggerReleased { short });
            }
            HotkeySignal::Cancelled => {
                self.dispatch(AppEvent::TriggerCancelled);
            }
            HotkeySignal::TapLost => {
                self.tap_needs_retry = true;
                self.observe_tap_state(TapState::Lost);
                self.refresh_permissions_from_interaction();
            }
            HotkeySignal::TapRestored => {
                self.tap_needs_retry = false;
                self.observe_tap_state(TapState::Restored);
                self.refresh_permissions_from_interaction();
            }
            HotkeySignal::AssignmentSelected { trigger, epoch } => {
                if let Some(trigger) =
                    self.assignment
                        .accept_selection(trigger, epoch, self.controller.status())
                {
                    self.preferences.select_trigger(trigger);
                    self.publish_preferences();
                    self.menu.render(self.controller.status());
                }
            }
            HotkeySignal::AssignmentCancelled { epoch }
                if self.assignment.accept_cancellation(epoch) =>
            {
                self.menu.render(self.controller.status());
            }
            HotkeySignal::AssignmentCancelled { .. } => {}
        }
    }

    fn handle_menu_command(&mut self, command: MenuCommand) {
        if let MenuCommand::Boundary(marker) = command {
            if self
                .preflight
                .assignment
                .as_ref()
                .is_some_and(|(id, _)| *id == marker)
            {
                let (_, signal) = self.preflight.assignment.take().unwrap();
                self.handle_hotkey(signal);
                self.notifier.notify();
            }
            return;
        }
        if command == MenuCommand::ResetTrigger {
            let pending_epoch =
                self.preflight
                    .assignment
                    .as_ref()
                    .and_then(|(_, signal)| match signal {
                        HotkeySignal::AssignmentSelected { epoch, .. }
                        | HotkeySignal::AssignmentCancelled { epoch } => Some(*epoch),
                        _ => None,
                    });
            if pending_epoch.is_some() && pending_epoch == self.assignment.active_epoch {
                self.preflight.assignment = None;
                self.notifier.notify();
            }
            self.assignment.active_epoch = None;
        }
        if let MenuCommand::BeginTriggerAssignment { epoch } = command {
            if self.controller.status() == &AppStatus::Ready {
                self.assignment.begin(epoch);
                self.menu.render_assignment();
            } else {
                self.hotkey_control.cancel_assignment(epoch);
            }
            return;
        }

        if matches!(
            command,
            MenuCommand::SetAppendSpace(_) | MenuCommand::SetClipboardRestoreDelay(_)
        ) {
            if apply_output_menu_command(command, &mut self.output_preferences).is_err() {
                tracing::warn!(error_category = "output_preference_persistence");
            }
            self.menu
                .render_append_space(self.output_preferences.current().append_space);
            self.menu
                .render_clipboard_restore_delay(self.output_preferences.current().restore_delay);
            return;
        }

        if let MenuCommand::SetAsrProfile(profile) = command {
            if self.asr_preferences.select(profile).is_err() {
                tracing::warn!(error_category = "asr_profile_persistence");
            }
            self.menu
                .render_asr_profile(self.asr_preferences.snapshot());
            return;
        }

        if self.preferences.apply_in_memory(command).is_ok() {
            self.publish_preferences();
        }
    }

    fn publish_preferences(&mut self) {
        let preferences = self.preferences.current();
        self.menu.render_preferences(preferences);
        self.hotkey_control.set_preferences(preferences);
        if self.preferences.persist().is_err() {
            tracing::warn!(error_category = "preference_persistence");
        }
    }

    fn refresh_permissions_from_interaction(&mut self) {
        self.permission_retry.restart();
        self.poll_permissions();
    }

    fn poll_permissions(&mut self) {
        if !self.permission_setup_started || self.asr_shutdown.started.is_some() {
            return;
        }
        cancel_timer(&self.run_loop, &mut self.permission_timer);
        let permissions = SystemPermissionProbe::check();
        if let Some(identity) = self.permission_build_identity.as_ref() {
            let mut marker_store = SystemPermissionMigrationStore::standard();
            if persist_setup_completion_if_granted(identity, permissions, &mut marker_store)
                .is_err()
            {
                tracing::warn!(error_category = "permission_setup_marker_persistence");
            }
        }
        if permissions.microphone {
            let mut boundary = SystemMicrophonePermissionBoundary {
                notifier: self.notifier.clone(),
                completion_sender: self.microphone_permissions.completion_sender(),
            };
            self.microphone_permissions
                .permission_needed(MicrophoneAuthorization::Authorized, &mut boundary);
        }
        let may_change_idle_state = !matches!(
            self.controller.status(),
            AppStatus::Recording | AppStatus::Recognizing
        );
        if permissions != self.applied_permissions && may_change_idle_state {
            self.applied_permissions = permissions;
            self.dispatch(AppEvent::PermissionsChanged(permissions));
        }

        if !permissions.input_monitoring {
            self.tap_needs_retry = false;
            reset_hotkey_before_drop_notified(
                &self.hotkey_control,
                &self.hotkey_sender,
                &self.notifier,
            );
            self.hotkey.take();
            self.schedule_permission_retry(permissions);
            return;
        }

        if self.tap_needs_retry {
            reset_hotkey_before_drop_notified(
                &self.hotkey_control,
                &self.hotkey_sender,
                &self.notifier,
            );
            self.hotkey.take();
        }
        if self.hotkey.is_none() {
            match HotkeyListener::install_notified(
                self.hotkey_sender.clone(),
                self.hotkey_control.clone(),
                self.notifier.clone(),
            ) {
                Ok(listener) => {
                    self.hotkey = Some(listener);
                    self.tap_needs_retry = false;
                    self.observe_tap_state(TapState::Restored);
                }
                Err(_) => {
                    self.tap_needs_retry = true;
                    self.observe_tap_state(TapState::Lost);
                }
            }
        }
        self.schedule_permission_retry(permissions);
    }

    fn schedule_permission_retry(&mut self, permissions: PermissionSnapshot) {
        if let Some(delay) = self
            .permission_retry
            .next(permissions != PermissionSnapshot::all() || self.tap_needs_retry)
        {
            self.permission_timer = Some(ScheduledTimer::new(
                &self.run_loop,
                self.timer_events.clone(),
                self.notifier.clone(),
                TimerKind::PollPermissions,
                delay,
            ));
        }
    }

    fn dispatch(&mut self, event: AppEvent) {
        let effects = self.controller.handle(event);
        if self
            .dictation_capture
            .abandon_unless_active(self.controller.status())
        {
            self.audio_preparation.cancel();
            self.cancel_finish_timer();
            self.cancel_capture_limit_timer();
            self.recorder.abort();
        }
        if self
            .preflight
            .paste
            .as_ref()
            .is_some_and(|(_, generation, _)| *generation != self.dictation_capture.generation)
        {
            self.preflight.paste = None;
            self.preflight.restored = None;
        }
        self.insertion_queue
            .discard_unless_current(&self.dictation_capture, self.controller.status());
        self.menu_readiness.set_ready(capture_start_allowed(
            self.controller.status(),
            self.pending_insertion.as_ref().map(|flow| flow.state),
            self.insertion_queue.0.is_some(),
        ));
        self.assignment
            .cancel_unless_ready(self.controller.status(), &self.hotkey_control);
        self.menu.render(self.controller.status());
        self.render_updater_menu();
        tracing::debug!(state = status_name(self.controller.status()));
        for effect in effects {
            self.execute(effect);
        }
        self.flush_deferred_tap_state();
    }

    fn observe_tap_state(&mut self, state: TapState) {
        if let Some(event) = self
            .deferred_tap_state
            .observe(self.controller.status(), state)
        {
            self.dispatch(event);
        }
    }

    fn flush_deferred_tap_state(&mut self) {
        if let Some(event) = self
            .deferred_tap_state
            .take_when_idle(self.controller.status())
        {
            self.dispatch(event);
        }
    }

    fn execute(&mut self, effect: Effect) {
        match effect {
            Effect::OpenPermission(permission) => {
                if permission == crate::state::PermissionKind::Microphone {
                    let authorization = SystemPermissionProbe::microphone_authorization();
                    let mut boundary = SystemMicrophonePermissionBoundary {
                        notifier: self.notifier.clone(),
                        completion_sender: self.microphone_permissions.completion_sender(),
                    };
                    self.microphone_permissions
                        .permission_needed(authorization, &mut boundary);
                } else if !permissions::open_settings(permission) {
                    tracing::warn!(error_category = "open_permission_settings");
                }
            }
            Effect::StartCapture => {
                self.audio_preparation.cancel();
                self.dictation_capture.begin();
                match capture_start_result_event(self.recorder.start(), &self.hotkey_control) {
                    Ok(()) => {
                        remember_preparation_deadline(
                            &mut self.accessibility_preparation_deadline,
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
            Effect::AbortCapture => {
                self.dictation_capture.abandon();
                self.audio_preparation.cancel();
                self.cancel_finish_timer();
                self.cancel_capture_limit_timer();
                self.recorder.abort();
                tracing::debug!(lifecycle = "capture_aborted");
            }
            Effect::FinishCaptureAfter { delay_ms } => {
                self.cancel_capture_limit_timer();
                if delay_ms == 0 {
                    self.finish_capture();
                } else {
                    debug_assert_eq!(delay_ms, RELEASE_GRACE_MS);
                    self.replace_finish_timer(delay_ms);
                }
            }
            Effect::Recognize(samples) => {
                self.asr_generation = Some(self.dictation_capture.generation);
                tracing::debug!(
                    sample_count = samples.len(),
                    lifecycle = "recognition_started"
                );
                if let Err(error) = self.send_asr(
                    AsrCommand::Transcribe(samples),
                    performance_diagnostics::ASR_WORKER_TRANSCRIPTION,
                ) {
                    self.handle_asr_error(error);
                }
            }
            Effect::InsertText(text) => {
                let queued = QueuedInsertion {
                    generation: self.dictation_capture.generation,
                    text,
                    append_space: self.output_preferences.current().append_space,
                };
                if !self.insertion_queue.park(queued) {
                    tracing::error!(error_category = "insertion_queue_occupied");
                }
                self.drain_insertion_queue();
            }
            Effect::ScheduleErrorReset { delay_ms } => {
                self.replace_error_timer(delay_ms);
            }
        }
    }

    fn finish_capture(&mut self) {
        self.cancel_finish_timer();
        if self.controller.status() != &AppStatus::Recognizing {
            return;
        }
        let Some(generation) = self.dictation_capture.expect_preparation() else {
            return;
        };
        match self.recorder.finish() {
            Ok(capture) => {
                if let Err(error) = self.audio_preparation.submit(generation, capture) {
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

    fn drain_audio_preparation(&mut self) -> bool {
        let Some(prepared) = self.audio_preparation.poll_one() else {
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
            self.dispatch(capture_result_event(prepared.result));
        }
        true
    }

    fn replace_finish_timer(&mut self, delay_ms: u64) {
        cancel_timer(&self.run_loop, &mut self.finish_timer);
        self.finish_timer = Some(ScheduledTimer::new(
            &self.run_loop,
            self.timer_events.clone(),
            self.notifier.clone(),
            TimerKind::FinishCapture,
            delay_ms,
        ));
    }

    fn replace_capture_limit_timer(&mut self, delay_ms: u64) {
        cancel_timer(&self.run_loop, &mut self.capture_limit_timer);
        self.capture_limit_timer = Some(ScheduledTimer::new(
            &self.run_loop,
            self.timer_events.clone(),
            self.notifier.clone(),
            TimerKind::CaptureLimit,
            delay_ms,
        ));
    }

    fn replace_error_timer(&mut self, delay_ms: u64) {
        cancel_timer(&self.run_loop, &mut self.error_timer);
        self.error_timer = Some(ScheduledTimer::new(
            &self.run_loop,
            self.timer_events.clone(),
            self.notifier.clone(),
            TimerKind::ResetError,
            delay_ms,
        ));
    }

    fn replace_insertion_timer(&mut self, kind: TimerKind, delay_ms: u64) {
        cancel_timer(&self.run_loop, &mut self.insertion_timer);
        self.insertion_timer = Some(ScheduledTimer::new(
            &self.run_loop,
            self.timer_events.clone(),
            self.notifier.clone(),
            kind,
            delay_ms,
        ));
    }

    fn drain_insertion_queue(&mut self) {
        self.insertion_queue
            .discard_unless_current(&self.dictation_capture, self.controller.status());
        if self.asr_shutdown.started.is_some() {
            return;
        }
        let now = Instant::now();
        let (queued, probe_lease) = match self.insertion_queue.take_with_probe(
            self.pending_insertion.is_some(),
            self.accessibility_preparation_deadline,
            now,
            crate::accessibility_preparation::try_acquire_insertion_probe,
        ) {
            ProbeAdmission::Idle => return,
            ProbeAdmission::Retry => {
                // Existing one-entry queue remains untouched. Never wait for AX
                // on the main loop or start a second clipboard transaction.
                let remaining_ms = self
                    .accessibility_preparation_deadline
                    .unwrap()
                    .saturating_duration_since(now)
                    .as_millis();
                self.replace_insertion_timer(
                    TimerKind::RetryInsertion,
                    remaining_ms.clamp(1, u128::from(INSERTION_PROBE_RETRY_MS)) as u64,
                );
                return;
            }
            ProbeAdmission::TimedOut(generation) => {
                cancel_timer(&self.run_loop, &mut self.insertion_timer);
                self.handle_paste_outcome(
                    generation,
                    PasteOutcome::PasteFailed(InsertError::accessibility(
                        "preparation_busy_timeout",
                        None,
                        None,
                    )),
                );
                return;
            }
            ProbeAdmission::Ready(queued, lease) => (queued, lease),
        };
        self.accessibility_preparation_deadline = None;
        let started = Instant::now();
        let insertion = text_inserter::begin(&queued.text, queued.append_space);
        performance_diagnostics::log(
            performance_diagnostics::INSERTION_PREPARATION,
            started.elapsed(),
            if insertion.is_ok() { "ok" } else { "error" },
        );
        match insertion {
            Ok(insertion) => {
                let insertion = ProbeLeasedInsertion::new(insertion, probe_lease);
                let flow = PasteFlow::begin(
                    queued.generation,
                    insertion,
                    self.output_preferences.current().restore_delay,
                    self,
                );
                self.pending_insertion = Some(flow);
                self.render_updater_menu();
            }
            Err(error) => {
                drop(probe_lease);
                self.handle_paste_outcome(queued.generation, PasteOutcome::PasteFailed(error))
            }
        }
    }

    fn advance_pending_paste(&mut self, kind: TimerKind) {
        let Some(mut flow) = self.pending_insertion.take() else {
            return;
        };
        if !flow.expects_timer(kind) {
            self.pending_insertion = Some(flow);
            return;
        }
        cancel_timer(&self.run_loop, &mut self.insertion_timer);
        let generation = flow.generation;
        let outcome = flow.handle_timer(kind, self);
        if flow.is_finished() {
            // A failed restore can retry in Drop. Finish that ownership scope
            // before taking the next snapshot or mutating the clipboard again.
            drop(flow);
        } else {
            self.pending_insertion = Some(flow);
        }
        if let Some(outcome) = outcome {
            self.handle_paste_outcome(generation, outcome);
        }
        self.drain_insertion_queue();
        self.render_updater_menu();
        self.try_orderly_quit();
    }

    fn handle_paste_outcome(&mut self, generation: u64, outcome: PasteOutcome) {
        match &outcome {
            PasteOutcome::Delivered => {
                tracing::debug!(
                    method = "clipboard",
                    lifecycle = "text_inserted",
                    generation
                );
                // Consume the busy prefix before Ready. Never replay a press
                // made before Command-V, even when a source pass was delayed.
            }
            PasteOutcome::PasteFailed(error) | PasteOutcome::Restored(Err(error)) => {
                tracing::warn!(
                    error_category = "dictation_clipboard",
                    generation,
                    stage = if matches!(outcome, PasteOutcome::PasteFailed(_)) {
                        "paste"
                    } else {
                        "restore"
                    }
                );
                log_text_insertion_error(*error);
            }
            PasteOutcome::Restored(Ok(())) => {}
        }
        let Some(outcome) = self.preflight.defer_restore(generation, outcome) else {
            return;
        };
        if matches!(
            outcome,
            PasteOutcome::Delivered | PasteOutcome::PasteFailed(_)
        ) {
            let marker = self.preflight.marker();
            if self
                .notifier
                .send(&self.hotkey_sender, HotkeySignal::Boundary(marker))
            {
                debug_assert!(self.preflight.paste.is_none());
                self.preflight.paste = Some((marker, generation, outcome));
                return;
            }
            // A broken local hotkey channel cannot establish a safe prefix.
            // Fail closed, without leaving clipboard/shutdown ownership parked.
            self.begin_shutdown();
            return;
        }
        if let Some(event) = outcome.foreground_event(generation, &self.dictation_capture) {
            self.dispatch(event);
        }
    }

    fn complete_hotkey_preflight(&mut self, marker: u64) {
        if let Some((generation, outcome)) = self.preflight.take_paste(marker) {
            if let Some(event) = outcome.foreground_event(generation, &self.dictation_capture) {
                self.dispatch(event);
            }
            if let Some((origin, restored)) = self.preflight.restored.take() {
                if let Some(event) = restored.foreground_event(origin, &self.dictation_capture) {
                    self.dispatch(event);
                }
            }
            self.drain_insertion_queue();
        }
        if let Some(state) = self.preflight.take_open(marker) {
            if updater_open_allowed(self.controller.status(), self.clipboard_busy())
                && self
                    .updater
                    .as_ref()
                    .is_some_and(|updater| updater.state() == &state)
            {
                let effects = self.updater.as_mut().unwrap().request_open();
                self.apply_updater_effects(effects);
            }
            self.notifier.notify();
        }
        self.render_updater_menu();
    }

    fn cancel_finish_timer(&mut self) {
        cancel_timer(&self.run_loop, &mut self.finish_timer);
    }

    fn send_asr(&mut self, command: AsrCommand, phase: &'static str) -> Result<(), AsrTaskError> {
        let started = Instant::now();
        match self.asr.send(command, started) {
            Ok(()) => {
                self.asr_phase_started = Some((phase, started));
                Ok(())
            }
            Err(error) => {
                performance_diagnostics::log(phase, started.elapsed(), "error");
                Err(error)
            }
        }
    }

    fn cancel_capture_limit_timer(&mut self) {
        cancel_timer(&self.run_loop, &mut self.capture_limit_timer);
    }
}

#[cfg(test)]
fn reset_hotkey_before_drop(control: &HotkeyControl, sender: &Sender<HotkeySignal>) {
    reset_hotkey_before_drop_notified(control, sender, &EventNotifier::default());
}
fn reset_hotkey_before_drop_notified(
    control: &HotkeyControl,
    sender: &Sender<HotkeySignal>,
    notifier: &EventNotifier,
) {
    if control.reset_for_listener_removal() {
        notifier.send(sender, HotkeySignal::Cancelled);
    }
}

fn capture_start_result_event(
    result: Result<(), AudioError>,
    control: &HotkeyControl,
) -> Result<(), AppEvent> {
    result.map_err(|_| {
        control.guard_pending_release_after_capture_failure();
        AppEvent::CaptureFailed
    })
}

impl PasteFlowBoundary for Runtime {
    fn schedule(&mut self, kind: TimerKind, delay_ms: u64) {
        self.replace_insertion_timer(kind, delay_ms);
    }
}

fn log_text_insertion_error(error: InsertError) {
    tracing::warn!(
        error_category = "text_insertion",
        error_kind = error.kind(),
        diagnostic_stage = ?error.diagnostic_stage(),
        ax_attribute = ?error.ax_attribute(),
        ax_error_code = ?error.ax_error_code(),
        error = %error,
    );
}

pub(crate) fn capture_result_event<E>(result: Result<Option<Vec<f32>>, E>) -> AppEvent {
    match result {
        Ok(samples) => AppEvent::AudioReady(samples),
        Err(_) => AppEvent::CaptureFailed,
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.event_source.close();
        self.dictation_capture.abandon();
        self.audio_preparation.stop();
        cancel_timer(&self.run_loop, &mut self.asr_timer);
        cancel_timer(&self.run_loop, &mut self.updater_timer);
        cancel_timer(&self.run_loop, &mut self.permission_timer);
        cancel_timer(&self.run_loop, &mut self.finish_timer);
        cancel_timer(&self.run_loop, &mut self.capture_limit_timer);
        cancel_timer(&self.run_loop, &mut self.insertion_timer);
        cancel_timer(&self.run_loop, &mut self.error_timer);
        self.timer_events.borrow_mut().clear();
        if let Some(mut flow) = self.pending_insertion.take() {
            if flow.restore_on_shutdown().is_err() {
                tracing::warn!(error_category = "pasteboard_restore_on_shutdown");
            }
        }
        self.recorder.abort();
        self.hotkey.take();
        self.asr.stop();
        self.model_preparation.take();
        self.permission_migration.take();
        self.updater.take();
        tracing::info!(lifecycle = "terminated");
    }
}

fn cancel_timer(run_loop: &CFRunLoop, slot: &mut Option<ScheduledTimer>) {
    if let Some(timer) = slot.take() {
        timer.remove(run_loop);
    }
}

const fn status_name(status: &AppStatus) -> &'static str {
    match status {
        AppStatus::PreparingModel => "preparing_model",
        AppStatus::AsrUnavailable => "asr_unavailable",
        AppStatus::AsrCleanupPending => "asr_cleanup_pending",
        AppStatus::ModelRepairRequired => "model_repair_required",
        AppStatus::ModelPreparationFailed => "model_preparation_failed",
        AppStatus::ResettingPermissions => "resetting_permissions",
        AppStatus::PermissionResetFailed => "permission_reset_failed",
        AppStatus::PermissionBlocked(_) => "permission_blocked",
        AppStatus::Ready => "ready",
        AppStatus::Recording => "recording",
        AppStatus::Recognizing => "recognizing",
        AppStatus::Error { .. } => "error",
    }
}

pub fn bundled_model_paths() -> Result<ModelPaths, String> {
    let executable =
        std::env::current_exe().map_err(|_| "current executable unavailable".to_owned())?;
    bundled_model_paths_from_executable(executable)
}

fn bundled_model_paths_from_executable(executable: PathBuf) -> Result<ModelPaths, String> {
    let resources = resources_dir_from_executable(&executable)?;
    let bundled = bundled_model_directory(&resources);
    let manifest = embedded_model_manifest().map_err(|error| error.to_string())?;
    verify_model_directory(&bundled, &manifest)
        .map(VerifiedModel::into_paths)
        .map_err(|error| error.to_string())
}

/// Starts a bounded child process that initializes the embedded model.
pub fn smoke_bundled_model() -> i32 {
    let Ok(executable) = std::env::current_exe() else {
        tracing::error!(error_category = "current_executable");
        return 1;
    };
    let Ok(mut child) = Command::new(executable).arg("--smoke-model-child").spawn() else {
        tracing::error!(error_category = "model_smoke_spawn");
        return 1;
    };
    wait_for_smoke_child(&mut child, SMOKE_MODEL_TIMEOUT)
}

/// Initializes the embedded model inside the watchdog child process.
pub fn smoke_bundled_model_child() -> i32 {
    let Ok(paths) = bundled_model_paths() else {
        tracing::error!(error_category = "model_resources");
        return 1;
    };

    let (commands, command_receiver) = mpsc::channel();
    let (event_sender, events) = mpsc::channel();
    let worker = spawn_asr_worker(command_receiver, event_sender);
    let load_sent = commands.send(AsrCommand::Load(paths)).is_ok();
    let loaded = load_sent && matches!(events.recv(), Ok(AsrEvent::Loaded(Ok(()))));
    let _ = commands.send(AsrCommand::Shutdown);
    let joined = worker.join().is_ok();

    if loaded && joined {
        0
    } else {
        tracing::error!(error_category = "model_load");
        1
    }
}

fn wait_for_smoke_child(child: &mut Child, timeout: Duration) -> i32 {
    let deadline = Instant::now().checked_add(timeout);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.code().unwrap_or(1),
            Ok(None) => {}
            Err(_) => {
                tracing::error!(error_category = "model_smoke_wait");
                let _ = child.kill();
                let _ = child.wait();
                return 1;
            }
        }

        if deadline.is_none_or(|deadline| Instant::now() >= deadline) {
            tracing::error!(error_category = "model_load_timeout");
            let _ = child.kill();
            let _ = child.wait();
            return SMOKE_TIMEOUT_EXIT_CODE;
        }
        thread::sleep(SMOKE_CHILD_POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod event_tests;

#[cfg(test)]
mod producer_wake_tests;
