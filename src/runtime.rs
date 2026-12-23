#[cfg(feature = "test-support")]
#[doc(hidden)]
pub mod gui_fixture;
mod preflight;
mod smoke;
mod timers;

use preflight::HotkeyPreflight;
#[cfg(test)]
use smoke::wait_for_smoke_child;
pub use smoke::{bundled_model_paths, smoke_bundled_model, smoke_bundled_model_child};
use timers::{cancel_timer, ScheduledTimer, TimerContext, TimerKind};
#[cfg(test)]
use timers::{milliseconds_to_seconds, timer_fired};

mod shutdown;

pub use shutdown::finish_after_run;
use shutdown::AsrShutdown;
#[cfg(test)]
use shutdown::{pump_until_cleanup, pump_until_cleanup_guarded};

mod preferences;

#[cfg(test)]
use preferences::apply_output_menu_command;
use preferences::{AssignmentTracker, PreferenceState, RuntimePreferences};

mod permissions;
mod startup;

#[cfg(test)]
use permissions::{DeferredTapState, MicrophonePermissionRuntime};
use permissions::{PermissionRuntime, SystemMicrophonePermissionBoundary, TapState};
#[cfg(test)]
use startup::{
    model_preparation_plan, spawn_model_preparation_notified, spawn_model_preparation_worker_with,
    spawn_permission_migration_notified, spawn_permission_migration_worker_with,
    ModelPreparationPlan, PermissionMigrationTask,
};
use startup::{spawn_model_preparation_worker, ModelPreparationTask, StartupRuntime};

mod insertion;
use insertion::*;
mod paste_flow;
use paste_flow::*;
mod recovery;
use recovery::AsrRecovery;
mod recognition;
use recognition::RecognitionRuntime;
mod capture;
pub(crate) use capture::capture_result_event;
#[cfg(test)]
use capture::capture_start_result_event;
use capture::CaptureRuntime;
mod dictation;
use dictation::{CapturePhase, DictationCapture};
mod scheduling;
use scheduling::{asr_wake_deadline, drain_event_lanes, PermissionRetry};
#[cfg(test)]
use scheduling::{EVENTS_PER_LANE, EVENTS_PER_PASS, EVENT_BUDGET, PERMISSION_POLL_MS};

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::marker::PhantomPinned;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use core_foundation::runloop::CFRunLoop;
use objc2::MainThreadMarker;
use objc2_app_kit::NSApplication;

use crate::asr::{spawn_asr_worker, AsrCommand, AsrEvent};
use crate::asr_preferences::{AsrPreferenceController, SystemAsrPreferenceStore};
use crate::asr_task::{AsrTask, AsrTaskError};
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
    self as os_permissions, MicrophoneAuthorization, MicrophonePermissionBoundary,
    MicrophonePermissionFlow, SystemPermissionProbe,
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

const fn is_dictation_in_flight(status: &AppStatus) -> bool {
    matches!(status, AppStatus::Recording | AppStatus::Recognizing)
}

fn capture_start_allowed(
    status: &AppStatus,
    paste_state: Option<PasteFlowState>,
    queued: bool,
) -> bool {
    *status == AppStatus::Ready && paste_state != Some(PasteFlowState::AwaitingPaste) && !queued
}

enum RuntimeStartup {
    Production,
    #[cfg(feature = "test-support")]
    GuiFixture {
        model: ModelPaths,
        owns_focus: Box<dyn Fn() -> bool>,
    },
}

/// Main-thread owner of the reducer and every macOS UI/input component.
pub struct Runtime {
    controller: AppController,
    menu: MenuBar,
    settings: PreferenceState,
    menu_commands: Receiver<MenuCommand>,
    menu_sender: Sender<MenuCommand>,
    hotkey_control: HotkeyControl,
    assignment: AssignmentTracker,
    menu_readiness: MenuReadiness,
    capture: CaptureRuntime,
    dictation_capture: DictationCapture,
    hotkey: Option<HotkeyListener>,
    hotkey_sender: Sender<HotkeySignal>,
    hotkey_events: Receiver<HotkeySignal>,
    recognition: RecognitionRuntime,
    asr_recovery: AsrRecovery,
    asr_shutdown: AsrShutdown,
    startup: StartupRuntime,
    updater: Option<SystemUpdaterLane>,
    orderly_quit: OrderlyQuitGate,
    run_loop: CFRunLoop,
    event_source: Rc<EventSource>,
    notifier: EventNotifier,
    timer_events: Rc<RefCell<VecDeque<Rc<TimerContext>>>>,
    next_lane: usize,
    preflight: HotkeyPreflight,
    permissions: PermissionRuntime,
    updater_timer: Option<ScheduledTimer>,
    error_timer: Option<ScheduledTimer>,
    insertion: InsertionRuntime,
    #[cfg(feature = "test-support")]
    fixture_focus: Option<Box<dyn Fn() -> bool>>,
    #[cfg(feature = "test-support")]
    fixture_fault: gui_fixture::FaultProbe,
    _pin: PhantomPinned,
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
        mtm: MainThreadMarker,
        updater_config: Option<UpdaterLaunchConfig>,
    ) -> Pin<Box<Self>> {
        Self::start_inner(mtm, updater_config, RuntimeStartup::Production)
    }

    fn start_inner(
        _mtm: MainThreadMarker,
        updater_config: Option<UpdaterLaunchConfig>,
        startup: RuntimeStartup,
    ) -> Pin<Box<Self>> {
        // Source allocation fails before any worker is launched. It is not
        // callable until attach after the initialization pointee borrow ends.
        let event_source = Rc::new(EventSource::new(CFRunLoop::get_main()));
        let notifier = event_source.notifier();
        let (hotkey_sender, hotkey_events) = mpsc::channel();
        let (menu_sender, menu_commands) = mpsc::channel();
        let asr_preferences = AsrPreferenceController::load(SystemAsrPreferenceStore::standard());
        let asr = AsrTask::spawn_notified(notifier.clone(), asr_preferences.snapshot().active);
        let model_preparation = match &startup {
            RuntimeStartup::Production => {
                let (events, worker) = spawn_model_preparation_worker(notifier.clone());
                Some(ModelPreparationTask::new(events, worker))
            }
            #[cfg(feature = "test-support")]
            RuntimeStartup::GuiFixture { .. } => None,
        };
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
            settings: PreferenceState {
                input: RuntimePreferences::new(preferences, preference_repository),
                output: output_preferences,
                asr: asr_preferences,
            },
            menu_commands,
            menu_sender,
            hotkey_control,
            assignment: AssignmentTracker::default(),
            menu_readiness,
            capture: CaptureRuntime::new(notifier.clone()),
            dictation_capture: DictationCapture::default(),
            hotkey: None,
            hotkey_sender,
            hotkey_events,
            recognition: RecognitionRuntime::new(asr),
            asr_recovery: AsrRecovery::default(),
            asr_shutdown: AsrShutdown::default(),
            startup: StartupRuntime {
                model_preparation,
                permission_migration: None,
                prepared_model_paths: None,
                permission_build_identity: None,
            },
            updater,
            orderly_quit: OrderlyQuitGate::default(),
            run_loop: CFRunLoop::get_main(),
            event_source: event_source.clone(),
            notifier,
            timer_events: Rc::default(),
            next_lane: 0,
            preflight: HotkeyPreflight::default(),
            permissions: PermissionRuntime::default(),
            updater_timer: None,
            error_timer: None,
            insertion: InsertionRuntime::new(),
            #[cfg(feature = "test-support")]
            fixture_focus: None,
            #[cfg(feature = "test-support")]
            fixture_fault: gui_fixture::FaultProbe::default(),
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
            .render_asr_profile(runtime_ref.settings.asr.snapshot());
        runtime_ref
            .menu
            .render_clipboard_restore_delay(runtime_ref.settings.output.current().restore_delay);
        runtime_ref
            .menu
            .render_postprocess(runtime_ref.settings.output.current().postprocess);
        runtime_ref.initialize_updater();
        #[cfg(feature = "test-support")]
        if let RuntimeStartup::GuiFixture { model, owns_focus } = startup {
            runtime_ref.fixture_focus = Some(owns_focus);
            runtime_ref.initialize_gui_fixture(model);
        }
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

    fn handle_timer(&mut self, kind: TimerKind) {
        match kind {
            TimerKind::AsrWatchdog => {
                self.recognition.cancel_watchdog(&self.run_loop);
            }
            TimerKind::AutomaticUpdateCheck => self.handle_automatic_update_timer(),
            TimerKind::PollPermissions => {
                cancel_timer(&self.run_loop, &mut self.permissions.timer);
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
        if self.controller.status() == &AppStatus::AsrCleanupPending
            && self.recognition.task.retry_ready()
        {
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
                if let Some(kind) = event.active_kind() {
                    self.handle_timer(kind);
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

    fn drain_menu_actions(&mut self) -> bool {
        let Some(action) = self.menu.take_action() else {
            return false;
        };
        #[cfg(feature = "test-support")]
        if self.fixture_focus.is_some() {
            return true; // Never open system settings from the fixture.
        }
        match action {
            MenuAction::Quit => self.begin_shutdown(),
            MenuAction::RefreshPermissions => self.refresh_permissions_from_interaction(),
            MenuAction::RetryAsr => {
                self.refresh_permissions_from_interaction();
                self.retry_asr();
            }
            MenuAction::OpenPermission(permission) => {
                self.refresh_permissions_from_interaction();
                if !os_permissions::open_settings(permission) {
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
            if matches!(
                action,
                UpdaterMenuAction::CheckForUpdates
                    | UpdaterMenuAction::ShowUpdateWindow
                    | UpdaterMenuAction::DownloadUpdate
            ) {
                self.menu.show_update_window();
            }
            let effects = match action {
                UpdaterMenuAction::ShowUpdateWindow => Vec::new(),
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

    fn render_updater_menu(&self) {
        let open_enabled = updater_open_allowed(self.controller.status(), self.clipboard_busy());
        self.menu.render_updater(
            self.updater.as_ref().map(SystemUpdaterLane::state),
            open_enabled,
            self.updater
                .as_ref()
                .and_then(SystemUpdaterLane::last_open_failure),
            self.updater
                .as_ref()
                .and_then(SystemUpdaterLane::transfer_progress),
        );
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
                    self.insertion.pending.as_ref().map(|flow| flow.state),
                    self.insertion.queue.0.is_some(),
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
                self.permissions.tap_needs_retry = true;
                self.observe_tap_state(TapState::Lost);
                self.refresh_permissions_from_interaction();
            }
            HotkeySignal::TapRestored => {
                self.permissions.tap_needs_retry = false;
                self.observe_tap_state(TapState::Restored);
                self.refresh_permissions_from_interaction();
            }
            HotkeySignal::AssignmentSelected { trigger, epoch } => {
                if let Some(trigger) =
                    self.assignment
                        .accept_selection(trigger, epoch, self.controller.status())
                {
                    self.settings.input.select_trigger(trigger);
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
        #[cfg(feature = "test-support")]
        if self.fixture_focus.is_some() {
            return; // No preference writes during hosted QA.
        }
        self.handle_preference_command(command);
    }

    fn dispatch(&mut self, event: AppEvent) {
        let effects = self.controller.handle(event);
        if self
            .dictation_capture
            .abandon_unless_active(self.controller.status())
        {
            self.capture.audio_preparation.cancel();
            self.cancel_finish_timer();
            self.cancel_capture_limit_timer();
            self.capture.recorder.abort();
        }
        if self
            .preflight
            .paste
            .as_ref()
            .is_some_and(|pending| pending.generation != self.dictation_capture.generation())
        {
            self.preflight.paste = None;
        }
        self.insertion.discard_unless_current(
            &self.dictation_capture,
            self.controller.status(),
            &self.run_loop,
        );
        self.menu_readiness.set_ready(capture_start_allowed(
            self.controller.status(),
            self.insertion.pending.as_ref().map(|flow| flow.state),
            self.insertion.queue.0.is_some(),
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

    fn execute(&mut self, effect: Effect) {
        match effect {
            Effect::OpenPermission(permission) => {
                if permission == crate::state::PermissionKind::Microphone {
                    let authorization = SystemPermissionProbe::microphone_authorization();
                    let mut boundary = SystemMicrophonePermissionBoundary {
                        notifier: self.notifier.clone(),
                        completion_sender: self.permissions.microphone.completion_sender(),
                    };
                    self.permissions
                        .microphone
                        .permission_needed(authorization, &mut boundary);
                } else if !os_permissions::open_settings(permission) {
                    tracing::warn!(error_category = "open_permission_settings");
                }
            }
            Effect::StartCapture => self.start_capture(),
            Effect::AbortCapture => self.abort_capture(),
            Effect::FinishCaptureAfter { delay_ms } => self.finish_capture_after(delay_ms),
            Effect::Recognize(samples) => self.recognize(samples),
            Effect::InsertText(text) => self.enqueue_insertion(text),
            Effect::ScheduleErrorReset { delay_ms } => {
                self.replace_error_timer(delay_ms);
            }
        }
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

    fn complete_hotkey_preflight(&mut self, marker: u64) {
        if let Some(pending) = self.preflight.take_paste(marker) {
            let generation = pending.generation;
            for outcome in pending.outcomes() {
                if let Some(event) = outcome.foreground_event(generation, &self.dictation_capture) {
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

impl Drop for Runtime {
    fn drop(&mut self) {
        self.event_source.close();
        self.dictation_capture.abandon();
        self.capture.audio_preparation.stop();
        self.recognition.cancel_watchdog(&self.run_loop);
        cancel_timer(&self.run_loop, &mut self.updater_timer);
        cancel_timer(&self.run_loop, &mut self.permissions.timer);
        cancel_timer(&self.run_loop, &mut self.capture.finish_timer);
        cancel_timer(&self.run_loop, &mut self.capture.capture_limit_timer);
        cancel_timer(&self.run_loop, &mut self.insertion.timer);
        cancel_timer(&self.run_loop, &mut self.error_timer);
        self.timer_events.borrow_mut().clear();
        if self.insertion.restore_pending().is_err() {
            tracing::warn!(error_category = "pasteboard_restore_on_shutdown");
        }
        self.capture.recorder.abort();
        self.hotkey.take();
        self.recognition.task.stop();
        self.startup.model_preparation.take();
        self.startup.permission_migration.take();
        self.updater.take();
        tracing::info!(lifecycle = "terminated");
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

#[cfg(test)]
mod tests;

#[cfg(test)]
mod event_tests;

#[cfg(test)]
mod producer_wake_tests;
