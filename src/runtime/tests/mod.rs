use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use super::{
    apply_output_menu_command, capture_start_result_event, milliseconds_to_seconds,
    model_preparation_plan, reset_hotkey_before_drop, spawn_model_preparation_worker_with,
    spawn_permission_migration_worker_with, status_name, wait_for_smoke_child, AssignmentTracker,
    DeferredTapState, MicrophonePermissionRuntime, ModelPreparationPlan, ModelPreparationTask,
    PasteFlow, PasteFlowBoundary, PasteInsertion, PermissionMigrationTask, RuntimePreferences,
    TapState, TimerKind, PERMISSION_POLL_MS,
};
use crate::audio::AudioError;
use crate::constants::{ERROR_VISIBLE_MS, MAX_CAPTURE_MS, RELEASE_GRACE_MS};
use crate::hotkey::{HotkeyControl, HotkeySignal, KeyboardObservation, ObservationKind};
use crate::inserter::InsertError;
use crate::menu::MenuCommand;
use crate::model_store::{verify_model_directory, ModelManifest, ModelStoreError, MODEL_ID};
use crate::output_preferences::{
    ClipboardRestoreDelay, OutputPreferenceController, OutputPreferenceError,
    OutputPreferenceRepository, RawOutputPreferenceStore,
};
use crate::permission_migration::{
    PermissionMigrationError, PermissionMigrationRunError, PermissionMigrationSuccess, TccService,
};
use crate::permissions::{MicrophoneAuthorization, MicrophonePermissionBoundary};
use crate::preferences::{
    HoldThreshold, PreferenceError, PreferenceRepository, Preferences, RawPreferenceStore,
    TriggerKey,
};
use crate::state::{AppController, AppEvent, AppStatus, Effect, PermissionSnapshot};

#[test]
fn asr_recovery_has_one_reload_and_explicit_retry_without_migration() {
    let paths = crate::model::ModelPaths::from_verified_directory(std::path::Path::new(
        "/tmp/synthetic-model",
    ));
    let mut recovery = super::AsrRecovery {
        paths: Some(paths),
        ..Default::default()
    };
    assert!(recovery.failure().is_some());
    assert!(recovery.failure().is_none());
    assert!(recovery.failure().is_none());
    assert!(recovery.unavailable);
    assert!(recovery.retry().is_some());
    assert!(recovery.retry().is_none());
    recovery.loaded();
    assert!(
        recovery.failure().is_some(),
        "new episode gets one recovery after success"
    );
    assert!(recovery.failure().is_none());
    // Recovery owns only retained paths/attempt state; it cannot call model
    // preparation or permission migration and never stores PCM for replay.
}

#[test]
fn asynchronous_shutdown_reports_deadline_once_and_keeps_waiting_for_ack() {
    use super::{shutdown::ASR_SHUTDOWN_TIMEOUT, AsrShutdown};
    let now = Instant::now();
    let mut shutdown = AsrShutdown::default();
    assert!(shutdown.begin(now));
    assert!(!shutdown.begin(now));
    assert!(!shutdown.report_failure(now, false, false));
    assert!(shutdown.report_failure(now + ASR_SHUTDOWN_TIMEOUT, false, false));
    assert!(!shutdown.report_failure(now + ASR_SHUTDOWN_TIMEOUT, false, false));
    assert!(
        shutdown.started.is_some(),
        "timeout must retain shutdown ownership"
    );
    assert!(!shutdown.report_failure(now, true, true));
}

#[test]
fn post_run_shutdown_api_borrows_only_the_pinned_owner_handle() {
    // Compile-time API regression: Pin<&mut Runtime> is deliberately not
    // an accepted argument to the function that pumps reentrant callbacks.
    let _: fn(&mut std::pin::Pin<Box<super::Runtime>>) = super::finish_after_run;
}

#[test]
fn post_run_shutdown_pump_runs_callback_before_cleanup_acknowledgment() {
    use core_foundation::date::CFDate;
    use core_foundation::runloop::{
        kCFRunLoopDefaultMode, CFRunLoop, CFRunLoopTimer, CFRunLoopTimerContext, CFRunLoopTimerRef,
    };
    use std::ffi::c_void;
    use std::marker::PhantomPinned;
    use std::pin::Pin;
    use std::time::Instant;

    #[derive(Default)]
    struct Probe {
        cleanup_acknowledged: bool,
        callback_before_ack: bool,
        callback_during_step: bool,
        in_step: bool,
        callback_count: usize,
        step_count: usize,
        _pin: PhantomPinned,
    }

    extern "C" fn callback(_timer: CFRunLoopTimerRef, context: *mut c_void) {
        // Same lifetime shape as the source handler: this pointer was
        // obtained before the owner-handle pump, and the pinned allocation
        // outlives its timer. No probe reference is held by that pump.
        let probe = unsafe { &mut *context.cast::<Probe>() };
        probe.callback_before_ack = !probe.cleanup_acknowledged;
        probe.callback_during_step = probe.in_step;
        probe.callback_count += 1;
        probe.cleanup_acknowledged = true;
    }

    let mut owner = Box::pin(Probe::default());
    let pointer = unsafe { owner.as_mut().get_unchecked_mut() } as *mut Probe;
    let run_loop = CFRunLoop::get_current();
    let mode = unsafe { kCFRunLoopDefaultMode };
    let mut context = CFRunLoopTimerContext {
        version: 0,
        info: pointer.cast(),
        retain: None,
        release: None,
        copyDescription: None,
    };
    let timer = CFRunLoopTimer::new(CFDate::now().abs_time(), 0.0, 0, 0, callback, &mut context);
    run_loop.add_timer(&timer, mode);
    let watchdog = Instant::now() + Duration::from_secs(1);
    let mut pump_count = 0;
    super::pump_until_cleanup(
        &mut owner,
        |probe: Pin<&mut Probe>| {
            let probe = unsafe { probe.get_unchecked_mut() };
            probe.in_step = true;
            probe.step_count += 1;
            let complete = probe.cleanup_acknowledged;
            probe.in_step = false;
            complete
        },
        || {
            assert!(Instant::now() < watchdog, "cleanup callback watchdog");
            pump_count += 1;
            CFRunLoop::run_in_mode(mode, Duration::from_millis(20), true);
        },
    );
    run_loop.remove_timer(&timer, mode);

    let probe = owner.as_ref().get_ref();
    assert!(pump_count >= 1);
    assert_eq!(probe.callback_count, 1);
    assert!(probe.callback_before_ack);
    assert!(!probe.callback_during_step);
    assert!(probe.cleanup_acknowledged);
    assert!(
        probe.step_count >= 2,
        "cleanup must be checked after callback"
    );
}

#[test]
fn recovery_transition_invalidates_preparation_before_new_recognizing_state() {
    let mut capture = super::DictationCapture::default();
    let mut controller = AppController::new();
    controller.handle(AppEvent::PermissionsChanged(PermissionSnapshot::all()));
    controller.handle(AppEvent::ModelLoaded(Ok(())));
    controller.handle(AppEvent::TriggerPressed);
    capture.begin();
    controller.handle(AppEvent::TriggerReleased { short: false });
    let old = capture.expect_preparation().unwrap();
    controller.handle(AppEvent::AsrRecoveryStarted);
    assert!(capture.abandon_unless_active(controller.status()));
    controller.handle(AppEvent::ModelLoaded(Ok(())));
    controller.handle(AppEvent::TriggerPressed);
    capture.begin();
    controller.handle(AppEvent::TriggerReleased { short: false });
    let current = capture.expect_preparation().unwrap();
    assert!(!capture.accept(old, controller.status()));
    assert!(capture.accept(current, controller.status()));
    assert!(
        !capture.accept(current, controller.status()),
        "duplicate audio accepted"
    );
}

#[test]
fn preparation_failures_are_recoverable_and_never_recognize_or_insert() {
    use crate::audio_task::AudioPreparationError;
    for error in [
        AudioPreparationError::Busy,
        AudioPreparationError::Panicked,
        AudioPreparationError::Disconnected,
    ] {
        let mut controller = AppController::new();
        controller.handle(AppEvent::PermissionsChanged(PermissionSnapshot::all()));
        controller.handle(AppEvent::ModelLoaded(Ok(())));
        controller.handle(AppEvent::TriggerPressed);
        controller.handle(AppEvent::TriggerReleased { short: false });
        let effects = controller.handle(super::capture_result_event(Err(error)));
        assert!(effects
            .iter()
            .all(|effect| !matches!(effect, Effect::Recognize(_) | Effect::InsertText(_))));
        assert!(matches!(
            controller.status(),
            AppStatus::Error {
                recoverable: true,
                ..
            }
        ));
        controller.handle(AppEvent::ErrorTimerFired);
        assert_eq!(controller.status(), &AppStatus::Ready);
    }
}

#[test]
fn aborted_capture_and_shutdown_reject_old_audio() {
    let mut capture = super::DictationCapture::default();
    capture.begin();
    let old = capture.expect_preparation().unwrap();
    capture.abandon();
    assert!(!capture.accept(old, &AppStatus::Recognizing));
    assert_eq!(capture.expect_preparation(), None);
    capture.begin();
    let next = capture.expect_preparation().unwrap();
    assert_ne!(old, next);
    assert!(!capture.accept(next, &AppStatus::Ready));
    capture.abandon();
    assert!(!capture.accept(next, &AppStatus::Recognizing));
}

struct RecordingMicrophoneBoundary {
    events: Rc<RefCell<Vec<&'static str>>>,
}

fn verified_model_fixture() -> (tempfile::TempDir, crate::model_store::VerifiedModel) {
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().join(MODEL_ID);
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("encoder.int8.onnx"), b"enc").unwrap();
    fs::write(directory.join("decoder.onnx"), b"dec").unwrap();
    fs::write(directory.join("joiner.onnx"), b"join").unwrap();
    fs::write(directory.join("tokens.txt"), b"tok").unwrap();
    let manifest = ModelManifest::from_bytes(
        br#"{"schema":1,"id":"gigaam-v4-rnnt-v1","files":[{"name":"encoder.int8.onnx","size":3,"sha256":"5fb2ab76ed9bda034b192c48c7069359252fccda168d925acc0ae7d316c0b53e"},{"name":"decoder.onnx","size":3,"sha256":"e7502c799b8f76fbed077ff2cd55c906ab144d5b88ef09a71abc70b5fad601f1"},{"name":"joiner.onnx","size":4,"sha256":"58393216032be6257784ac0c6a73efb2a084e27b4cfff1e6acee7b7e6ab93b10"},{"name":"tokens.txt","size":3,"sha256":"1a7674eb4ee78df7e1ac439a93c3fa8e3c945784d4dec9fd8e3011738b2f1d62"}]}"#,
    )
    .unwrap();
    let verified = verify_model_directory(&directory, &manifest).unwrap();
    (temp, verified)
}

#[test]
fn model_preparation_success_only_starts_permission_migration() {
    let failed = model_preparation_plan(Err(ModelStoreError::RepairRequired));
    assert!(matches!(failed, ModelPreparationPlan::Failed(_)));
    assert!(!failed.starts_permission_migration());

    let (_temp, verified) = verified_model_fixture();
    let ready = model_preparation_plan(Ok(verified));
    assert!(matches!(
        ready,
        ModelPreparationPlan::BeginPermissionMigration(_)
    ));
    assert!(ready.starts_permission_migration());
}

#[test]
fn model_preparation_worker_runs_away_from_the_appkit_caller_thread() {
    let caller = thread::current().id();
    let (thread_sender, thread_receiver) = std::sync::mpsc::channel();
    let (results, worker) = spawn_model_preparation_worker_with(move || {
        thread_sender.send(thread::current().id()).unwrap();
        Err(ModelStoreError::RepairRequired)
    });

    assert_ne!(thread_receiver.recv().unwrap(), caller);
    assert!(matches!(
        results.recv().unwrap(),
        Err(ModelStoreError::RepairRequired)
    ));
    worker.join().unwrap();
}

#[test]
fn dropping_model_preparation_task_does_not_wait_for_blocked_worker() {
    let (started_sender, started_receiver) = std::sync::mpsc::channel();
    let (release_sender, release_receiver) = std::sync::mpsc::channel();
    let (finished_sender, finished_receiver) = std::sync::mpsc::channel();
    let (events, worker) = spawn_model_preparation_worker_with(move || {
        started_sender.send(()).unwrap();
        release_receiver.recv().unwrap();
        finished_sender.send(()).unwrap();
        Err(ModelStoreError::RepairRequired)
    });
    started_receiver.recv().unwrap();
    let task = ModelPreparationTask::new(events, worker);
    let (dropped_sender, dropped_receiver) = std::sync::mpsc::channel();
    let dropper = thread::spawn(move || {
        drop(task);
        dropped_sender.send(()).unwrap();
    });

    let returned_before_release = dropped_receiver
        .recv_timeout(Duration::from_millis(200))
        .is_ok();
    release_sender.send(()).unwrap();
    finished_receiver
        .recv_timeout(Duration::from_secs(1))
        .unwrap();
    dropper.join().unwrap();

    assert!(
        returned_before_release,
        "dropping a blocked model preparation task waited for its worker"
    );
}

#[test]
fn permission_migration_worker_runs_off_appkit_and_returns_paths_on_failure() {
    let caller = thread::current().id();
    let (_temp, verified) = verified_model_fixture();
    let expected_encoder = verified.paths().encoder().to_owned();
    let (thread_sender, thread_receiver) = std::sync::mpsc::channel();
    let (events, worker) =
        spawn_permission_migration_worker_with(verified.into_paths(), move || {
            thread_sender.send(thread::current().id()).unwrap();
            Err(PermissionMigrationRunError::Migration(
                PermissionMigrationError::ResetFailed(TccService::ListenEvent),
            ))
        });

    assert_ne!(thread_receiver.recv().unwrap(), caller);
    let result = events.recv().unwrap();
    assert_eq!(result.paths.encoder(), expected_encoder);
    assert!(result.migration.is_err());
    worker.join().unwrap();
}

#[test]
fn dropping_permission_migration_task_does_not_wait_for_blocked_worker() {
    let (_temp, verified) = verified_model_fixture();
    let (started_sender, started_receiver) = std::sync::mpsc::channel();
    let (release_sender, release_receiver) = std::sync::mpsc::channel();
    let (finished_sender, finished_receiver) = std::sync::mpsc::channel();
    let (events, worker) =
        spawn_permission_migration_worker_with(verified.into_paths(), move || {
            started_sender.send(()).unwrap();
            release_receiver.recv().unwrap();
            finished_sender.send(()).unwrap();
            Ok(PermissionMigrationSuccess::DevelopmentBypass)
        });
    started_receiver.recv().unwrap();
    let task = PermissionMigrationTask::new(events, worker);
    let (dropped_sender, dropped_receiver) = std::sync::mpsc::channel();
    let dropper = thread::spawn(move || {
        drop(task);
        dropped_sender.send(()).unwrap();
    });

    let returned_before_release = dropped_receiver
        .recv_timeout(Duration::from_millis(200))
        .is_ok();
    release_sender.send(()).unwrap();
    finished_receiver
        .recv_timeout(Duration::from_secs(1))
        .unwrap();
    dropper.join().unwrap();

    assert!(
        returned_before_release,
        "dropping a blocked permission migration task waited for its worker"
    );
}

impl MicrophonePermissionBoundary for RecordingMicrophoneBoundary {
    fn request_access(&mut self) -> bool {
        self.events.borrow_mut().push("request");
        true
    }

    fn open_settings(&mut self) -> bool {
        self.events.borrow_mut().push("open");
        true
    }
}

#[derive(Default)]
struct MemoryRawStore {
    trigger: Option<String>,
    threshold: Option<u64>,
}

impl RawPreferenceStore for MemoryRawStore {
    fn trigger_value(&self) -> Option<String> {
        self.trigger.clone()
    }

    fn threshold_value(&self) -> Option<u64> {
        self.threshold
    }

    fn set_trigger_value(&mut self, value: &str) -> Result<(), PreferenceError> {
        self.trigger = Some(value.to_owned());
        Ok(())
    }

    fn set_threshold_value(&mut self, value: u64) -> Result<(), PreferenceError> {
        self.threshold = Some(value);
        Ok(())
    }
}

#[derive(Default)]
struct MemoryOutputStore {
    value: Option<bool>,
    postprocess: Option<bool>,
    delay: Option<isize>,
    fail_writes: bool,
}

impl RawOutputPreferenceStore for MemoryOutputStore {
    fn postprocess(&self) -> Option<bool> {
        self.postprocess
    }
    fn set_postprocess(&mut self, value: bool) -> Result<(), OutputPreferenceError> {
        if self.fail_writes {
            return Err(OutputPreferenceError::WriteFailed);
        }
        self.postprocess = Some(value);
        Ok(())
    }

    fn restore_delay_ms(&self) -> Option<isize> {
        self.delay
    }

    fn set_restore_delay_ms(&mut self, value: isize) -> Result<(), OutputPreferenceError> {
        if self.fail_writes {
            return Err(OutputPreferenceError::WriteFailed);
        }
        self.delay = Some(value);
        Ok(())
    }

    fn append_space(&self) -> Option<bool> {
        self.value
    }

    fn set_append_space(&mut self, value: bool) -> Result<(), OutputPreferenceError> {
        if self.fail_writes {
            Err(OutputPreferenceError::WriteFailed)
        } else {
            self.value = Some(value);
            Ok(())
        }
    }
}

#[test]
fn threshold_command_updates_menu_store_and_future_gate_preferences() {
    let mut model = RuntimePreferences::new(
        Preferences::default(),
        PreferenceRepository::new(MemoryRawStore::default()),
    );
    assert_eq!(
        model.apply(MenuCommand::SetThreshold(HoldThreshold::MS_750)),
        Ok(())
    );
    assert_eq!(model.current().threshold, HoldThreshold::MS_750);
    assert_eq!(model.saved().threshold, HoldThreshold::MS_750);
}

#[test]
fn trailing_space_command_keeps_live_state_when_persistence_fails() {
    let mut preferences =
        OutputPreferenceController::load(OutputPreferenceRepository::new(MemoryOutputStore {
            value: Some(false),
            fail_writes: true,
            ..MemoryOutputStore::default()
        }));

    assert_eq!(
        apply_output_menu_command(MenuCommand::SetAppendSpace(true), &mut preferences),
        Err(OutputPreferenceError::WriteFailed)
    );
    assert!(preferences.current().append_space);
}

#[test]
fn postprocess_menu_command_updates_live_output_and_preference() {
    let mut prefs = OutputPreferenceController::load(OutputPreferenceRepository::new(
        MemoryOutputStore::default(),
    ));
    assert!(!prefs.current().postprocess);
    assert_eq!(
        apply_output_menu_command(MenuCommand::SetPostprocess(true), &mut prefs),
        Ok(())
    );
    assert!(prefs.current().postprocess);
    assert_eq!(
        apply_output_menu_command(MenuCommand::SetPostprocess(false), &mut prefs),
        Ok(())
    );
    assert!(!prefs.current().postprocess);
    assert!(!prefs.current().append_space);
}

fn key_down(keycode: u16) -> KeyboardObservation {
    KeyboardObservation {
        kind: ObservationKind::KeyDown,
        keycode,
        flags: 0,
        autorepeat: false,
        replay_marker: false,
    }
}

#[test]
fn recorder_start_failure_guards_pending_trigger_release_without_replay() {
    let start = std::time::Instant::now();
    let control = HotkeyControl::new(Preferences::default());
    assert_eq!(
        control.observe_for_test(key_down(63), start),
        Some(HotkeySignal::Pressed)
    );

    let mut controller = AppController::new();
    controller.handle(AppEvent::PermissionsChanged(PermissionSnapshot::all()));
    controller.handle(AppEvent::ModelLoaded(Ok(())));
    assert_eq!(
        controller.handle(AppEvent::TriggerPressed),
        vec![Effect::StartCapture]
    );

    let failure = capture_start_result_event(
        Err(AudioError::StartStream("test failure".to_owned())),
        &control,
    )
    .unwrap_err();
    assert_eq!(failure, AppEvent::CaptureFailed);
    controller.handle(failure);

    assert_eq!(
        control.observe_outcome_for_test(
            KeyboardObservation {
                kind: ObservationKind::KeyUp,
                ..key_down(63)
            },
            start + std::time::Duration::from_millis(100),
        ),
        (true, None, 0)
    );
    assert!(matches!(
        controller.status(),
        AppStatus::Error {
            recoverable: true,
            ..
        }
    ));
}

#[test]
fn assignment_is_cancelled_when_status_leaves_ready_for_permission_or_error() {
    for status in [
        AppStatus::PermissionBlocked(crate::state::PermissionKind::InputMonitoring),
        AppStatus::Error {
            message: "runtime error",
            recoverable: true,
        },
    ] {
        let control = HotkeyControl::new(Preferences::default());
        let epoch = control.begin_assignment().unwrap();
        let mut assignment = AssignmentTracker::default();
        assignment.begin(epoch);

        assignment.cancel_unless_ready(&status, &control);

        assert!(!assignment.is_active());
        assert_eq!(
            control.observe_for_test(key_down(49), std::time::Instant::now()),
            None
        );
    }
}

#[test]
fn stale_assignment_selection_cannot_replace_a_newer_assignment() {
    let control = HotkeyControl::new(Preferences::default());
    let first_epoch = control.begin_assignment().unwrap();
    let first_signal = control.observe_for_test(key_down(49), std::time::Instant::now());
    control.observe_for_test(
        KeyboardObservation {
            kind: ObservationKind::KeyUp,
            ..key_down(49)
        },
        std::time::Instant::now(),
    );

    let second_epoch = control.begin_assignment().unwrap();
    let mut assignment = AssignmentTracker::default();
    assignment.begin(second_epoch);
    let mut model = RuntimePreferences::new(
        Preferences::default(),
        PreferenceRepository::new(MemoryRawStore::default()),
    );

    let Some(HotkeySignal::AssignmentSelected {
        trigger,
        epoch: stale_epoch,
    }) = first_signal
    else {
        panic!("first assignment must produce a selected signal");
    };
    assert_eq!(stale_epoch, first_epoch);
    assert_eq!(
        assignment.accept_selection(trigger, stale_epoch, &AppStatus::Ready),
        None
    );
    assert_eq!(model.current().trigger, TriggerKey::FnGlobe);
    assert_eq!(
        assignment.accept_selection(TriggerKey::KeyCode(54), second_epoch, &AppStatus::Ready,),
        Some(TriggerKey::KeyCode(54))
    );
    model.select_trigger(TriggerKey::KeyCode(54));
    assert_eq!(model.current().trigger, TriggerKey::KeyCode(54));
}

#[test]
fn status_cancellation_keeps_only_the_consumed_release_guard() {
    let control = HotkeyControl::new(Preferences::default());
    let epoch = control.begin_assignment().unwrap();
    control.observe_for_test(key_down(49), std::time::Instant::now());
    let mut assignment = AssignmentTracker::default();
    assignment.begin(epoch);

    assignment.cancel_unless_ready(
        &AppStatus::Error {
            message: "runtime error",
            recoverable: true,
        },
        &control,
    );

    assert_eq!(control.current_assignment_epoch(), None);
    assert!(control.suppresses_for_test(
        KeyboardObservation {
            kind: ObservationKind::KeyUp,
            ..key_down(49)
        },
        std::time::Instant::now(),
    ));
}

#[test]
fn listener_removal_cancels_after_an_already_queued_press() {
    let control = HotkeyControl::new(Preferences::default());
    let (sender, receiver) = std::sync::mpsc::channel();
    let pressed = control
        .observe_for_test(key_down(63), std::time::Instant::now())
        .unwrap();
    sender.send(pressed).unwrap();

    reset_hotkey_before_drop(&control, &sender);

    assert_eq!(receiver.recv().unwrap(), HotkeySignal::Pressed);
    assert_eq!(receiver.recv().unwrap(), HotkeySignal::Cancelled);
    assert!(control.begin_assignment().is_some());
}

#[test]
fn quick_assignment_release_before_drain_persists_selected_trigger() {
    let (sender, receiver) = std::sync::mpsc::channel();
    let control = HotkeyControl::new(Preferences::default());
    let epoch = control.begin_assignment().unwrap();
    sender
        .send(MenuCommand::BeginTriggerAssignment { epoch })
        .unwrap();
    let selected = control
        .observe_for_test(key_down(49), std::time::Instant::now())
        .unwrap();
    assert!(control.suppresses_for_test(
        KeyboardObservation {
            kind: ObservationKind::KeyUp,
            ..key_down(49)
        },
        std::time::Instant::now(),
    ));

    let mut assignment = AssignmentTracker::default();
    let MenuCommand::BeginTriggerAssignment {
        epoch: command_epoch,
    } = receiver.recv().unwrap()
    else {
        panic!("assignment command must retain its gate epoch");
    };
    assignment.begin(command_epoch);
    let HotkeySignal::AssignmentSelected {
        trigger,
        epoch: selected_epoch,
    } = selected
    else {
        panic!("assignment key must produce a selected signal");
    };
    let trigger = assignment
        .accept_selection(trigger, selected_epoch, &AppStatus::Ready)
        .unwrap();
    let mut model = RuntimePreferences::new(
        Preferences::default(),
        PreferenceRepository::new(MemoryRawStore::default()),
    );
    model.select_trigger(trigger);
    model.persist().unwrap();

    assert_eq!(command_epoch, epoch);
    assert_eq!(model.saved().trigger, TriggerKey::KeyCode(49));
}

fn recognizing_controller() -> AppController {
    let mut controller = AppController::new();
    controller.handle(AppEvent::PermissionsChanged(PermissionSnapshot::all()));
    controller.handle(AppEvent::ModelLoaded(Ok(())));
    controller.handle(AppEvent::TriggerPressed);
    controller.handle(AppEvent::TriggerReleased { short: false });
    assert_eq!(controller.status(), &AppStatus::Recognizing);
    controller
}

#[test]
fn runtime_timings_match_the_product_contract() {
    assert_eq!(super::EVENTS_PER_LANE, 32);
    assert_eq!(super::EVENTS_PER_PASS, 128);
    assert_eq!(super::EVENT_BUDGET, Duration::from_millis(2));
    assert_eq!(PERMISSION_POLL_MS, 1_000);
    assert_eq!(RELEASE_GRACE_MS, 180);
    assert_eq!(MAX_CAPTURE_MS, 25_000);
    assert_eq!(ERROR_VISIBLE_MS, 3_000);
    assert_eq!(milliseconds_to_seconds(RELEASE_GRACE_MS), 0.18);
}

struct TestPasteInsertion {
    events: Rc<RefCell<Vec<&'static str>>>,
    paste_error: Option<InsertError>,
    restore_error: Option<InsertError>,
}

impl PasteInsertion for TestPasteInsertion {
    fn paste(&mut self) -> Result<(), InsertError> {
        self.events.borrow_mut().push("paste");
        self.paste_error.map_or(Ok(()), Err)
    }
    fn restore(&mut self) -> Result<(), InsertError> {
        self.events.borrow_mut().push("restore");
        self.restore_error.map_or(Ok(()), Err)
    }
    fn restore_after_paste_failure(&mut self, primary: InsertError) -> InsertError {
        self.events.borrow_mut().push("failure_restore");
        primary
    }
}

impl Drop for TestPasteInsertion {
    fn drop(&mut self) {
        if self.restore_error.is_some() {
            self.events.borrow_mut().push("retry_on_drop");
        }
    }
}

#[test]
fn failed_restore_releases_owner_before_the_next_snapshot() {
    let mut insertion = synthetic_insertion();
    insertion.restore_error = Some(InsertError::PasteboardRestore);
    let events = Rc::clone(&insertion.events);
    let mut timers = TestPasteTimers::default();
    let flow = PasteFlow::begin(1, insertion, ClipboardRestoreDelay::default(), &mut timers);
    let (pending, delivered) = flow.advance(TimerKind::PasteCommand(1), &mut timers);
    assert_eq!(delivered, Some(super::PasteOutcome::Delivered));
    assert_eq!(*events.borrow(), ["paste"]);
    let mut queue = super::InsertionQueue::default();
    assert!(queue.park(super::QueuedInsertion {
        generation: 2,
        text: "synthetic".into(),
        append_space: false,
    }));
    assert!(queue.take_if_unblocked(pending.is_some()).is_none());
    let (pending, outcome) = pending
        .unwrap()
        .advance(TimerKind::RestorePasteboard(1), &mut timers);
    assert_eq!(
        outcome,
        Some(super::PasteOutcome::Restored(Err(
            InsertError::PasteboardRestore
        )))
    );
    assert_eq!(
        queue
            .take_if_unblocked(pending.is_some())
            .unwrap()
            .generation,
        2
    );
    events.borrow_mut().push("next_snapshot");
    assert_eq!(
        *events.borrow(),
        ["paste", "restore", "retry_on_drop", "next_snapshot"]
    );
}

struct TestPasteTimers {
    start: std::time::Instant,
    now_ms: u64,
    scheduled: Vec<(u64, TimerKind)>,
}

impl Default for TestPasteTimers {
    fn default() -> Self {
        Self {
            start: std::time::Instant::now(),
            now_ms: 0,
            scheduled: Vec::new(),
        }
    }
}

impl PasteFlowBoundary for TestPasteTimers {
    fn schedule(&mut self, kind: TimerKind, delay_ms: u64) {
        self.scheduled.push((self.now_ms + delay_ms, kind));
    }

    fn now(&self) -> std::time::Instant {
        self.start + std::time::Duration::from_millis(self.now_ms)
    }
}

fn synthetic_insertion() -> TestPasteInsertion {
    TestPasteInsertion {
        events: Rc::new(RefCell::new(Vec::new())),
        paste_error: None,
        restore_error: None,
    }
}

struct ConfirmingInsertion {
    inner: TestPasteInsertion,
    checks: RefCell<VecDeque<Option<bool>>>,
}

impl PasteInsertion for ConfirmingInsertion {
    fn paste(&mut self) -> Result<(), InsertError> {
        self.inner.paste()
    }
    fn can_confirm_paste(&self) -> bool {
        true
    }
    fn check_paste_confirmation(&self, budget: std::time::Duration) -> Option<bool> {
        assert!(!budget.is_zero());
        self.inner.events.borrow_mut().push("check");
        self.checks.borrow_mut().pop_front().unwrap_or(Some(false))
    }
    fn restore(&mut self) -> Result<(), InsertError> {
        self.inner.restore()
    }
    fn restore_after_paste_failure(&mut self, primary: InsertError) -> InsertError {
        self.inner.restore_after_paste_failure(primary)
    }
}

#[test]
fn matching_insertion_restores_once_as_soon_as_confirmed() {
    let inner = synthetic_insertion();
    let events = Rc::clone(&inner.events);
    let insertion = ConfirmingInsertion {
        inner,
        checks: RefCell::new(VecDeque::from([Some(false), Some(true)])),
    };
    let mut timers = TestPasteTimers::default();
    let mut flow = PasteFlow::begin(3, insertion, ClipboardRestoreDelay::Ms750, &mut timers);
    timers.now_ms = 30;
    assert_eq!(
        flow.handle_timer(TimerKind::PasteCommand(3), &mut timers),
        Some(super::PasteOutcome::Delivered)
    );
    assert_eq!(
        timers.scheduled.last(),
        Some(&(60, TimerKind::ConfirmPaste(3)))
    );
    timers.now_ms = 60;
    assert_eq!(
        flow.handle_timer(TimerKind::ConfirmPaste(2), &mut timers),
        None
    );
    assert_eq!(
        flow.handle_timer(TimerKind::ConfirmPaste(3), &mut timers),
        None
    );
    assert_eq!(
        timers.scheduled.last(),
        Some(&(90, TimerKind::ConfirmPaste(3)))
    );
    timers.now_ms = 90;
    assert_eq!(
        flow.handle_timer(TimerKind::ConfirmPaste(3), &mut timers),
        Some(super::PasteOutcome::Restored(Ok(())))
    );
    assert_eq!(
        flow.handle_timer(TimerKind::RestorePasteboard(3), &mut timers),
        None
    );
    assert!(flow.is_finished());
    assert_eq!(*events.borrow(), ["paste", "check", "check", "restore"]);
}

#[test]
fn unavailable_confirmation_reuses_original_deadline_at_each_menu_setting() {
    for delay in ClipboardRestoreDelay::OPTIONS {
        let inner = synthetic_insertion();
        let events = Rc::clone(&inner.events);
        let insertion = ConfirmingInsertion {
            inner,
            checks: RefCell::new(VecDeque::from([None])),
        };
        let mut timers = TestPasteTimers::default();
        let mut flow = PasteFlow::begin(4, insertion, delay, &mut timers);
        timers.now_ms = 30;
        flow.handle_timer(TimerKind::PasteCommand(4), &mut timers);
        timers.now_ms = 60;
        assert_eq!(
            flow.handle_timer(TimerKind::ConfirmPaste(4), &mut timers),
            None
        );
        let deadline = 30 + delay.millis();
        assert_eq!(
            timers.scheduled.last(),
            Some(&(deadline, TimerKind::RestorePasteboard(4)))
        );
        timers.now_ms = deadline;
        flow.handle_timer(TimerKind::RestorePasteboard(4), &mut timers);
        assert_eq!(*events.borrow(), ["paste", "check", "restore"]);
    }
}

#[test]
fn continuous_mismatch_cannot_extend_the_fallback_deadline() {
    let inner = synthetic_insertion();
    let insertion = ConfirmingInsertion {
        inner,
        checks: RefCell::new(VecDeque::new()),
    };
    let mut timers = TestPasteTimers::default();
    let mut flow = PasteFlow::begin(5, insertion, ClipboardRestoreDelay::Ms250, &mut timers);
    timers.now_ms = 30;
    flow.handle_timer(TimerKind::PasteCommand(5), &mut timers);
    while !flow.is_finished() {
        let (due, kind) = *timers.scheduled.last().unwrap();
        assert!(due > timers.now_ms && due <= 280);
        timers.now_ms = due;
        flow.handle_timer(kind, &mut timers);
    }
    assert_eq!(timers.now_ms, 280);
}

#[test]
fn confirmation_timer_arriving_after_deadline_restores_without_ax_read() {
    let inner = synthetic_insertion();
    let events = Rc::clone(&inner.events);
    let insertion = ConfirmingInsertion {
        inner,
        checks: RefCell::new(VecDeque::new()),
    };
    let mut timers = TestPasteTimers::default();
    let mut flow = PasteFlow::begin(6, insertion, ClipboardRestoreDelay::Ms250, &mut timers);
    timers.now_ms = 30;
    flow.handle_timer(TimerKind::PasteCommand(6), &mut timers);
    timers.now_ms = 300;
    assert_eq!(
        flow.handle_timer(TimerKind::ConfirmPaste(6), &mut timers),
        Some(super::PasteOutcome::Restored(Ok(())))
    );
    assert_eq!(*events.borrow(), ["paste", "restore"]);
}

fn apply_paste_outcome(
    controller: &mut AppController,
    capture: &mut super::DictationCapture,
    generation: u64,
    outcome: super::PasteOutcome,
) {
    if let Some(event) = outcome.foreground_event(generation, capture) {
        controller.handle(event);
        capture.abandon_unless_active(controller.status());
    }
}

fn inserting_capture() -> super::DictationCapture {
    let mut capture = super::DictationCapture::default();
    capture.begin();
    let generation = capture.expect_preparation().unwrap();
    assert!(capture.accept(generation, &AppStatus::Recognizing));
    assert!(capture.accept_recognition(Some(generation)));
    capture
}

#[test]
fn paste_delivery_opens_next_capture_before_restore() {
    let mut controller = recognizing_controller();
    let mut capture = inserting_capture();
    let generation = capture.generation();
    let mut timers = TestPasteTimers::default();
    let mut flow = PasteFlow::begin(
        generation,
        synthetic_insertion(),
        ClipboardRestoreDelay::default(),
        &mut timers,
    );
    assert!(!super::capture_start_allowed(
        controller.status(),
        Some(flow.state),
        false
    ));
    timers.now_ms = 30;
    let outcome = flow
        .handle_timer(TimerKind::PasteCommand(generation), &mut timers)
        .unwrap();
    apply_paste_outcome(&mut controller, &mut capture, generation, outcome);
    assert!(!flow.is_finished(), "clipboard owner must survive delivery");
    assert!(super::capture_start_allowed(
        controller.status(),
        Some(flow.state),
        false
    ));
    assert_eq!(
        controller.handle(AppEvent::TriggerPressed),
        vec![Effect::StartCapture]
    );
    assert_eq!(
        timers.scheduled,
        vec![
            (30, TimerKind::PasteCommand(1)),
            (780, TimerKind::RestorePasteboard(1))
        ]
    );
}

#[test]
fn paste_flow_orders_command_restore_and_rejects_stale_timers() {
    let insertion = synthetic_insertion();
    let events = Rc::clone(&insertion.events);
    let mut timers = TestPasteTimers::default();
    let mut flow = PasteFlow::begin(7, insertion, ClipboardRestoreDelay::default(), &mut timers);
    assert_eq!(
        flow.handle_timer(TimerKind::RestorePasteboard(7), &mut timers),
        None
    );
    assert_eq!(
        flow.handle_timer(TimerKind::PasteCommand(6), &mut timers),
        None
    );
    assert_eq!(
        flow.handle_timer(TimerKind::PasteCommand(7), &mut timers),
        Some(super::PasteOutcome::Delivered)
    );
    assert_eq!(
        flow.handle_timer(TimerKind::PasteCommand(7), &mut timers),
        None
    );
    assert_eq!(
        flow.handle_timer(TimerKind::RestorePasteboard(6), &mut timers),
        None
    );
    assert_eq!(events.borrow().as_slice(), ["paste"]);
    assert_eq!(
        flow.handle_timer(TimerKind::RestorePasteboard(7), &mut timers),
        Some(super::PasteOutcome::Restored(Ok(())))
    );
    assert_eq!(
        flow.handle_timer(TimerKind::RestorePasteboard(7), &mut timers),
        None
    );
    assert_eq!(events.borrow().as_slice(), ["paste", "restore"]);
}

#[test]
fn paste_flow_preserves_insert_error_for_runtime_diagnostics() {
    let mut insertion = synthetic_insertion();
    insertion.paste_error = Some(InsertError::KeyboardEvent);
    let events = Rc::clone(&insertion.events);
    let mut timers = TestPasteTimers::default();
    let mut flow = PasteFlow::begin(1, insertion, ClipboardRestoreDelay::default(), &mut timers);
    let outcome = flow
        .handle_timer(TimerKind::PasteCommand(1), &mut timers)
        .unwrap();
    assert_eq!(
        outcome,
        super::PasteOutcome::PasteFailed(InsertError::KeyboardEvent)
    );
    assert!(flow.is_finished());
    assert_eq!(events.borrow().as_slice(), ["paste", "failure_restore"]);
    assert_eq!(timers.scheduled, [(30, TimerKind::PasteCommand(1))]);
    let mut controller = recognizing_controller();
    let mut capture = inserting_capture();
    assert_eq!(
        outcome.foreground_event(1, &capture),
        Some(AppEvent::PasteFinished(Err(InsertError::KeyboardEvent)))
    );
    apply_paste_outcome(&mut controller, &mut capture, 1, outcome);
    assert_eq!(
        controller.status(),
        &AppStatus::Error {
            message: "Не удалось отправить команду вставки. Повторите диктовку",
            recoverable: true,
        }
    );
}

#[test]
fn overlapping_phrases_at_exact_gaps_park_one_result_until_restore() {
    for gap_ms in [0, 100, 500, 1_000] {
        let mut controller = recognizing_controller();
        let mut capture = inserting_capture();
        let first = capture.generation();
        let mut timers = TestPasteTimers::default();
        let mut flow = PasteFlow::begin(
            first,
            synthetic_insertion(),
            ClipboardRestoreDelay::default(),
            &mut timers,
        );
        timers.now_ms = 30;
        let delivered = flow
            .handle_timer(TimerKind::PasteCommand(first), &mut timers)
            .unwrap();
        apply_paste_outcome(&mut controller, &mut capture, first, delivered);
        if gap_ms == 1_000 {
            timers.now_ms = 1_030;
            let restored = flow
                .handle_timer(TimerKind::RestorePasteboard(first), &mut timers)
                .unwrap();
            apply_paste_outcome(&mut controller, &mut capture, first, restored);
        }
        timers.now_ms = 30 + gap_ms;
        assert!(super::capture_start_allowed(
            controller.status(),
            Some(flow.state),
            false
        ));
        assert_eq!(
            controller.handle(AppEvent::TriggerPressed),
            vec![Effect::StartCapture]
        );
        capture.begin();
        let second = capture.generation();
        assert_eq!(
            controller.handle(AppEvent::TriggerReleased { short: false }),
            vec![Effect::FinishCaptureAfter { delay_ms: 180 }]
        );
        timers.now_ms += 180;
        assert_eq!(capture.expect_preparation(), Some(second));
        assert!(capture.accept(second, controller.status()));
        assert!(
            !capture.accept_recognition(Some(first)),
            "old ASR cannot fill the slot"
        );
        assert!(capture.accept_recognition(Some(second)));
        assert!(
            !capture.accept_recognition(Some(second)),
            "duplicate ASR cannot overwrite text"
        );
        assert_eq!(
            controller.handle(AppEvent::RecognitionFinished(Ok("synthetic second".into()))),
            vec![Effect::InsertText("synthetic second".into())]
        );
        let mut queue = super::InsertionQueue::default();
        assert!(queue.park(super::QueuedInsertion {
            generation: second,
            text: "synthetic second".into(),
            append_space: true
        }));
        assert!(!queue.park(super::QueuedInsertion {
            generation: second,
            text: "synthetic duplicate".into(),
            append_space: false
        }));
        assert!(controller.handle(AppEvent::TriggerPressed).is_empty());
        assert!(!super::capture_start_allowed(
            controller.status(),
            Some(flow.state),
            true
        ));
        if gap_ms < 1_000 {
            assert!(
                queue.take_if_unblocked(true).is_none(),
                "cannot begin another clipboard transaction"
            );
            timers.now_ms = 1_030;
            let restored = flow
                .handle_timer(TimerKind::RestorePasteboard(first), &mut timers)
                .unwrap();
            apply_paste_outcome(&mut controller, &mut capture, first, restored);
            assert_eq!(controller.status(), &AppStatus::Recognizing);
            assert_eq!(capture.generation(), second);
        }
        assert!(flow.is_finished());
        drop(flow);
        queue.discard_unless_current(&capture, controller.status());
        let waiting = queue.take_if_unblocked(false).unwrap();
        assert_eq!(waiting.text, "synthetic second");
        assert_eq!(waiting.generation, second);
        assert!(waiting.append_space);
        assert!(queue.take_if_unblocked(false).is_none());
        let mut next = PasteFlow::begin(
            waiting.generation,
            synthetic_insertion(),
            ClipboardRestoreDelay::default(),
            &mut timers,
        );
        assert_eq!(
            next.handle_timer(TimerKind::RestorePasteboard(first), &mut timers),
            None
        );
        let delivered = next
            .handle_timer(TimerKind::PasteCommand(second), &mut timers)
            .unwrap();
        apply_paste_outcome(&mut controller, &mut capture, second, delivered);
        assert_eq!(controller.status(), &AppStatus::Ready);
    }
}

#[test]
fn old_restore_failure_preserves_new_recording_preparation_asr_and_queued_text() {
    for phase in [
        super::CapturePhase::Recording,
        super::CapturePhase::Preparing,
        super::CapturePhase::Submitted,
        super::CapturePhase::Inserting,
    ] {
        let mut controller = recognizing_controller();
        let mut capture = inserting_capture();
        let old = capture.generation();
        apply_paste_outcome(
            &mut controller,
            &mut capture,
            old,
            super::PasteOutcome::Delivered,
        );
        controller.handle(AppEvent::TriggerPressed);
        capture.begin();
        let generation = capture.generation();
        if phase != super::CapturePhase::Recording {
            controller.handle(AppEvent::TriggerReleased { short: false });
            capture.expect_preparation();
        }
        if matches!(
            phase,
            super::CapturePhase::Submitted | super::CapturePhase::Inserting
        ) {
            assert!(capture.accept(generation, controller.status()));
        }
        if phase == super::CapturePhase::Inserting {
            assert!(capture.accept_recognition(Some(generation)));
        }
        let before = controller.status().clone();
        let mut queue = super::InsertionQueue::default();
        if phase == super::CapturePhase::Inserting {
            assert!(queue.park(super::QueuedInsertion {
                generation,
                text: "synthetic waiting".into(),
                append_space: false
            }));
        }
        apply_paste_outcome(
            &mut controller,
            &mut capture,
            old,
            super::PasteOutcome::Restored(Err(InsertError::PasteboardRestore)),
        );
        assert_eq!(controller.status(), &before);
        assert_eq!(capture.generation(), generation);
        assert!(capture.phase() == &phase);
        queue.discard_unless_current(&capture, controller.status());
        if phase == super::CapturePhase::Inserting {
            assert_eq!(
                queue.take_if_unblocked(false).unwrap().text,
                "synthetic waiting"
            );
        }
        if phase == super::CapturePhase::Submitted {
            assert!(capture.accept_recognition(Some(generation)));
        }
    }
}

#[test]
fn old_restore_cannot_replace_new_empty_failed_or_cancelled_cycle() {
    for event in [
        AppEvent::RecognitionFinished(Ok(String::new())),
        AppEvent::RecognitionFinished(Err("synthetic failure".into())),
        AppEvent::AudioReady(None),
        AppEvent::CaptureFailed,
        AppEvent::AsrRecoveryStarted,
        AppEvent::AsrUnavailable,
        AppEvent::TriggerReleased { short: true },
    ] {
        let mut controller = recognizing_controller();
        let mut capture = inserting_capture();
        let old = capture.generation();
        apply_paste_outcome(
            &mut controller,
            &mut capture,
            old,
            super::PasteOutcome::Delivered,
        );
        controller.handle(AppEvent::TriggerPressed);
        capture.begin();
        if !matches!(event, AppEvent::TriggerReleased { short: true }) {
            controller.handle(AppEvent::TriggerReleased { short: false });
        }
        let effects = controller.handle(event);
        assert!(
            effects
                .iter()
                .all(|effect| !matches!(effect, Effect::InsertText(_))),
            "empty, failed, or cancelled cycle must not request insertion"
        );
        capture.abandon_unless_active(controller.status());
        let before = controller.status().clone();
        let generation = capture.generation();
        for result in [Ok(()), Err(InsertError::PasteboardRestore)] {
            apply_paste_outcome(
                &mut controller,
                &mut capture,
                old,
                super::PasteOutcome::Restored(result),
            );
            assert_eq!(controller.status(), &before);
            assert_eq!(capture.generation(), generation);
        }
    }
}

#[test]
fn latest_idle_restore_failure_is_visible_without_replaying_delivered_text() {
    let mut controller = recognizing_controller();
    let mut capture = inserting_capture();
    let generation = capture.generation();
    apply_paste_outcome(
        &mut controller,
        &mut capture,
        generation,
        super::PasteOutcome::Delivered,
    );
    let event = super::PasteOutcome::Restored(Err(InsertError::PasteboardRestore))
        .foreground_event(generation, &capture)
        .unwrap();
    assert_eq!(
        controller.handle(event),
        vec![Effect::ScheduleErrorReset { delay_ms: 3_000 }]
    );
    assert_eq!(
        controller.status(),
        &AppStatus::Error {
            message: "Текст вставлен, но не удалось восстановить буфер обмена",
            recoverable: true
        }
    );
    assert!(controller.handle(AppEvent::ErrorTimerFired).is_empty());
    assert_eq!(controller.status(), &AppStatus::Ready);
    assert!(controller
        .handle(AppEvent::RecognitionFinished(Ok("synthetic old".into())))
        .is_empty());
}

#[test]
fn restore_warning_does_not_override_non_ready_foreground_states() {
    for event in [
        AppEvent::PermissionsChanged(PermissionSnapshot::default()),
        AppEvent::AsrRecoveryStarted,
        AppEvent::AsrUnavailable,
        AppEvent::EventTapLost,
    ] {
        let mut controller = recognizing_controller();
        let mut capture = inserting_capture();
        let generation = capture.generation();
        apply_paste_outcome(
            &mut controller,
            &mut capture,
            generation,
            super::PasteOutcome::Delivered,
        );
        controller.handle(event);
        let before = controller.status().clone();
        apply_paste_outcome(
            &mut controller,
            &mut capture,
            generation,
            super::PasteOutcome::Restored(Err(InsertError::PasteboardRestore)),
        );
        assert_eq!(controller.status(), &before);
    }
}

#[test]
fn asr_disconnect_before_command_cancels_paste_and_invalidates_queued_timer() {
    let run_loop = super::CFRunLoop::get_current();
    let mut controller = recognizing_controller();
    let mut capture = inserting_capture();
    let generation = capture.generation();
    let mut timers = TestPasteTimers::default();
    let insertion = synthetic_insertion();
    let events = Rc::clone(&insertion.events);
    let mut lane = super::InsertionRuntime::new();
    lane.pending = Some(PasteFlow::begin(
        generation,
        insertion,
        ClipboardRestoreDelay::default(),
        &mut timers,
    ));
    let timer = super::ScheduledTimer::new(
        &run_loop,
        Rc::default(),
        super::EventNotifier::default(),
        TimerKind::PasteCommand(generation),
        30,
    );
    let token = timer.context.clone();
    lane.timer = Some(timer);
    lane.discard_unless_current(&capture, controller.status(), &run_loop);
    assert!(token.active.get());
    assert!(events.borrow().is_empty());

    controller.handle(AppEvent::AsrUnavailable);
    assert!(capture.abandon_unless_active(controller.status()));
    lane.discard_unless_current(&capture, controller.status(), &run_loop);
    controller.handle(AppEvent::AsrRecoveryStarted);
    controller.handle(AppEvent::ModelLoaded(Ok(())));
    lane.discard_unless_current(&capture, controller.status(), &run_loop);
    if let Some(kind) = token.active_kind() {
        lane.pending
            .as_mut()
            .unwrap()
            .handle_timer(kind, &mut timers);
    }
    assert_eq!(*events.borrow(), ["restore"]);
    assert!(!token.active.get());
    assert!(lane.pending.is_none() && lane.timer.is_none());
    assert_eq!(controller.status(), &AppStatus::Ready);
}

#[test]
fn asr_disconnect_after_command_preserves_existing_restore_deadline() {
    let run_loop = super::CFRunLoop::get_current();
    let mut controller = recognizing_controller();
    let mut capture = inserting_capture();
    let generation = capture.generation();
    let mut timers = TestPasteTimers::default();
    let insertion = synthetic_insertion();
    let events = Rc::clone(&insertion.events);
    let mut flow = PasteFlow::begin(
        generation,
        insertion,
        ClipboardRestoreDelay::default(),
        &mut timers,
    );
    timers.now_ms = 30;
    let delivered = flow
        .handle_timer(TimerKind::PasteCommand(generation), &mut timers)
        .unwrap();
    let mut lane = super::InsertionRuntime::new();
    lane.pending = Some(flow);
    controller.handle(AppEvent::AsrUnavailable);
    assert!(capture.abandon_unless_active(controller.status()));
    lane.discard_unless_current(&capture, controller.status(), &run_loop);
    assert!(delivered.foreground_event(generation, &capture).is_none());
    assert_eq!(*events.borrow(), ["paste"]);
    let (deadline, kind) = timers.scheduled.pop().unwrap();
    assert_eq!(deadline, 780);
    timers.now_ms = deadline;
    let mut flow = lane.pending.take().unwrap();
    assert_eq!(
        flow.handle_timer(kind, &mut timers),
        Some(super::PasteOutcome::Restored(Ok(())))
    );
    assert!(flow.handle_timer(kind, &mut timers).is_none());
    assert_eq!(*events.borrow(), ["paste", "restore"]);
}

#[test]
fn queued_text_is_discarded_on_invalidation_and_never_revived_after_reload() {
    let mut capture = inserting_capture();
    let mut queue = super::InsertionQueue::default();
    assert!(queue.park(super::QueuedInsertion {
        generation: capture.generation(),
        text: "synthetic cancelled".into(),
        append_space: false
    }));
    capture.abandon();
    queue.discard_unless_current(&capture, &AppStatus::AsrUnavailable);
    capture.begin();
    assert!(queue.take_if_unblocked(false).is_none());
}

#[test]
fn quit_and_update_open_wait_for_both_dictation_and_clipboard_lanes() {
    use crate::updater_runtime::{updater_open_allowed, OrderlyQuitGate};
    let mut quit = OrderlyQuitGate::default();
    quit.request();
    for (status, paste_pending) in [
        (AppStatus::Recognizing, true), // AwaitingPaste
        (AppStatus::Ready, true),       // Delivered, AwaitingRestore
        (AppStatus::Recording, true),
        (AppStatus::Recognizing, true), // preparation / ASR / parked text
        (AppStatus::Recognizing, false), // old restored, foreground still active
    ] {
        assert!(!updater_open_allowed(&status, paste_pending));
        assert!(!quit.take_if_ready(&status, paste_pending));
    }
    assert!(updater_open_allowed(&AppStatus::Ready, false));
    assert!(quit.take_if_ready(&AppStatus::Ready, false));
    assert!(!quit.take_if_ready(&AppStatus::Ready, false));
}

#[test]
fn shutdown_restores_each_clipboard_phase_without_pasting_queued_text() {
    for delivered in [false, true] {
        let insertion = synthetic_insertion();
        let events = Rc::clone(&insertion.events);
        let mut timers = TestPasteTimers::default();
        let mut flow =
            PasteFlow::begin(1, insertion, ClipboardRestoreDelay::default(), &mut timers);
        if delivered {
            flow.handle_timer(TimerKind::PasteCommand(1), &mut timers);
        }
        let mut capture = inserting_capture();
        let mut queue = super::InsertionQueue::default();
        queue.park(super::QueuedInsertion {
            generation: capture.generation(),
            text: "synthetic pending".into(),
            append_space: false,
        });
        capture.abandon();
        queue.discard_unless_current(&capture, &AppStatus::Recognizing);
        assert_eq!(flow.restore_without_paste(), Ok(()));
        assert_eq!(flow.restore_without_paste(), Ok(()));
        assert!(queue.take_if_unblocked(false).is_none());
        assert_eq!(
            flow.handle_timer(TimerKind::PasteCommand(1), &mut timers),
            None
        );
        assert_eq!(
            flow.handle_timer(TimerKind::RestorePasteboard(1), &mut timers),
            None
        );
        assert_eq!(
            events.borrow().as_slice(),
            if delivered {
                &["paste", "restore"][..]
            } else {
                &["restore"][..]
            }
        );
    }
}

#[test]
fn paste_flow_drops_its_restoration_owner_if_boundary_panics() {
    struct RestoringInsertion {
        events: Rc<RefCell<Vec<&'static str>>>,
        restored: bool,
    }

    impl PasteInsertion for RestoringInsertion {
        fn paste(&mut self) -> Result<(), InsertError> {
            self.events.borrow_mut().push("paste");
            Ok(())
        }

        fn restore(&mut self) -> Result<(), InsertError> {
            self.restored = true;
            self.events.borrow_mut().push("restore");
            Ok(())
        }

        fn restore_after_paste_failure(&mut self, primary: InsertError) -> InsertError {
            self.restore().unwrap();
            primary
        }
    }

    impl Drop for RestoringInsertion {
        fn drop(&mut self) {
            if !self.restored {
                self.events.borrow_mut().push("restore_on_drop");
                self.restored = true;
            }
        }
    }

    struct PanickingBoundary {
        events: Rc<RefCell<Vec<&'static str>>>,
    }

    impl PasteFlowBoundary for PanickingBoundary {
        fn schedule(&mut self, kind: TimerKind, _delay_ms: u64) {
            match kind {
                TimerKind::PasteCommand(_) => {
                    self.events.borrow_mut().push("schedule_paste");
                }
                TimerKind::RestorePasteboard(_) => {
                    self.events.borrow_mut().push("schedule_restore");
                    panic!("timer scheduling failed");
                }
                _ => panic!("unexpected timer"),
            }
        }
    }

    let events = Rc::new(RefCell::new(Vec::new()));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe({
        let events = Rc::clone(&events);
        move || {
            let insertion = RestoringInsertion {
                events: Rc::clone(&events),
                restored: false,
            };
            let mut boundary = PanickingBoundary {
                events: Rc::clone(&events),
            };
            let mut flow = PasteFlow::begin(
                1,
                insertion,
                ClipboardRestoreDelay::default(),
                &mut boundary,
            );
            flow.handle_timer(TimerKind::PasteCommand(1), &mut boundary);
        }
    }));

    assert!(result.is_err());
    assert_eq!(
        events.borrow().as_slice(),
        [
            "schedule_paste",
            "paste",
            "schedule_restore",
            "restore_on_drop",
        ]
    );
}

#[test]
fn smoke_watchdog_returns_success() {
    let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();

    assert_eq!(
        wait_for_smoke_child(&mut child, std::time::Duration::from_secs(1)),
        0
    );
}

#[test]
fn smoke_watchdog_returns_child_failure() {
    let mut child = std::process::Command::new("/usr/bin/false")
        .spawn()
        .unwrap();

    assert_eq!(
        wait_for_smoke_child(&mut child, std::time::Duration::from_secs(1)),
        1
    );
}

#[test]
fn smoke_watchdog_terminates_a_hung_child() {
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("5")
        .spawn()
        .unwrap();

    assert_eq!(
        wait_for_smoke_child(&mut child, std::time::Duration::from_millis(10)),
        124
    );
    assert!(child.try_wait().unwrap().is_some());
}

#[test]
fn status_logging_uses_only_category_names() {
    assert_eq!(status_name(&AppStatus::Ready), "ready");
    assert_eq!(
        status_name(&AppStatus::Error {
            message: "private detail",
            recoverable: true,
        }),
        "error"
    );
}

#[test]
fn microphone_callback_rechecks_before_opening_settings_and_requests_repoll() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let mut boundary = RecordingMicrophoneBoundary {
        events: Rc::clone(&events),
    };
    let mut permissions = MicrophonePermissionRuntime::default();

    permissions.permission_needed(MicrophoneAuthorization::NotDetermined, &mut boundary);
    permissions.permission_needed(MicrophoneAuthorization::NotDetermined, &mut boundary);
    assert_eq!(*events.borrow(), vec!["request"]);

    permissions.completion_sender().send(()).unwrap();
    let should_repoll = permissions.drain_completions(
        || {
            events.borrow_mut().push("recheck");
            MicrophoneAuthorization::Denied
        },
        &mut boundary,
    );

    assert!(should_repoll);
    assert_eq!(*events.borrow(), vec!["request", "recheck", "open"]);
    assert!(!permissions
        .drain_completions(|| panic!("no second authorization recheck"), &mut boundary,));
}

#[test]
fn observed_grant_allows_settings_to_open_after_future_revocation() {
    let events = Rc::new(RefCell::new(Vec::new()));
    let mut boundary = RecordingMicrophoneBoundary {
        events: Rc::clone(&events),
    };
    let mut permissions = MicrophonePermissionRuntime::default();

    permissions.permission_needed(MicrophoneAuthorization::Denied, &mut boundary);
    permissions.permission_needed(MicrophoneAuthorization::Authorized, &mut boundary);
    permissions.permission_needed(MicrophoneAuthorization::Denied, &mut boundary);

    assert_eq!(*events.borrow(), vec!["open", "open"]);
}

#[test]
fn tap_loss_and_restore_do_not_end_in_flight_recognition() {
    let mut controller = recognizing_controller();
    let mut tap = DeferredTapState::default();

    assert_eq!(tap.observe(controller.status(), TapState::Lost), None);
    assert_eq!(tap.observe(controller.status(), TapState::Restored), None);
    assert!(controller.handle(AppEvent::TriggerPressed).is_empty());
    assert_eq!(controller.status(), &AppStatus::Recognizing);

    assert_eq!(
        controller.handle(AppEvent::RecognitionFinished(Ok("старый результат".into()))),
        vec![Effect::InsertText("старый результат".into())]
    );
    controller.handle(AppEvent::PasteFinished(Ok(())));
    assert_eq!(
        tap.take_when_idle(controller.status()),
        Some(AppEvent::EventTapRestored)
    );
    controller.handle(AppEvent::EventTapRestored);

    assert_eq!(
        controller.handle(AppEvent::TriggerPressed),
        vec![Effect::StartCapture]
    );
}

#[test]
fn unresolved_tap_loss_blocks_new_cycle_after_old_result_completes() {
    let mut controller = recognizing_controller();
    let mut tap = DeferredTapState::default();

    assert_eq!(tap.observe(controller.status(), TapState::Lost), None);
    assert!(controller.handle(AppEvent::TriggerPressed).is_empty());
    assert_eq!(
        controller.handle(AppEvent::RecognitionFinished(Ok("первый".into()))),
        vec![Effect::InsertText("первый".into())]
    );
    controller.handle(AppEvent::PasteFinished(Ok(())));

    let deferred = tap.take_when_idle(controller.status()).unwrap();
    controller.handle(deferred);
    assert!(matches!(
        controller.status(),
        AppStatus::Error {
            recoverable: true,
            ..
        }
    ));
    assert!(controller.handle(AppEvent::TriggerPressed).is_empty());

    let restored = tap
        .observe(controller.status(), TapState::Restored)
        .unwrap();
    controller.handle(restored);
    assert_eq!(
        controller.handle(AppEvent::TriggerPressed),
        vec![Effect::StartCapture]
    );
}
#[test]
fn insertion_waits_for_preparation_without_consuming_or_expanding_the_queue() {
    use crate::accessibility_preparation::AxProbeLease;
    use std::sync::atomic::AtomicBool;
    let busy = AtomicBool::new(false);
    let preparation = AxProbeLease::acquire(&busy).unwrap();
    let now = Instant::now();
    let mut queue = super::InsertionQueue::default();
    assert!(queue.park(super::QueuedInsertion {
        generation: 7,
        text: "draft".into(),
        append_space: false
    }));
    for _ in 0..3 {
        assert!(matches!(
            queue.take_with_probe(false, Some(now + Duration::from_millis(500)), now, || {
                AxProbeLease::acquire(&busy)
            }),
            super::ProbeAdmission::Retry
        ));
        assert_eq!(queue.0.as_ref().unwrap().generation, 7);
        assert!(!queue.park(super::QueuedInsertion {
            generation: 8,
            text: "other".into(),
            append_space: true
        }));
    }
    drop(preparation);
    let super::ProbeAdmission::Ready(queued, lease) =
        queue.take_with_probe(false, Some(now), now, || AxProbeLease::acquire(&busy))
    else {
        panic!("completed preparation must allow a fresh insertion")
    };
    assert_eq!(queued.text, "draft");
    assert!(!queued.append_space);
    let mut timers = TestPasteTimers::default();
    let mut flow = PasteFlow::begin(
        queued.generation,
        super::ProbeLeasedInsertion::new(synthetic_insertion(), lease),
        ClipboardRestoreDelay::default(),
        &mut timers,
    );
    assert!(
        AxProbeLease::acquire(&busy).is_none(),
        "new preparation must be blocked until paste finishes"
    );
    assert!(matches!(
        flow.handle_timer(TimerKind::PasteCommand(7), &mut timers),
        Some(super::PasteOutcome::Delivered)
    ));
    assert!(
        AxProbeLease::acquire(&busy).is_some(),
        "restore-only phase does not need AX lease"
    );
    assert!(queue.0.is_none());
}

#[test]
fn preparation_deadline_expires_without_beginning_insertion() {
    let now = Instant::now();
    for deadline in [None, Some(now), Some(now - Duration::from_millis(1))] {
        let mut queue = super::InsertionQueue::default();
        assert!(queue.park(super::QueuedInsertion {
            generation: 11,
            text: "draft".into(),
            append_space: false
        }));
        assert!(matches!(
            queue.take_with_probe(false, deadline, now, || None::<()>),
            super::ProbeAdmission::TimedOut(11)
        ));
        assert!(queue.0.is_none());
        assert!(matches!(
            queue.take_with_probe(false, deadline, now, || -> Option<()> {
                panic!("empty queue must not acquire")
            }),
            super::ProbeAdmission::Idle
        ));
    }
}

#[test]
fn next_capture_keeps_the_active_preparations_original_deadline() {
    use crate::accessibility_preparation::AxProbeLease;
    use std::sync::atomic::AtomicBool;
    let busy = AtomicBool::new(false);
    let preparation = AxProbeLease::acquire(&busy).unwrap();
    let now = Instant::now();
    let original_deadline = now + Duration::from_millis(20);
    let mut deadline = Some(original_deadline);
    let second_request = AxProbeLease::acquire(&busy).map(|_| now + Duration::from_millis(500));
    super::remember_preparation_deadline(&mut deadline, second_request);
    let mut queue = super::InsertionQueue::default();
    assert!(queue.park(super::QueuedInsertion {
        generation: 2,
        text: "second capture".into(),
        append_space: false
    }));
    assert!(matches!(
        queue.take_with_probe(false, deadline, now, || AxProbeLease::acquire(&busy)),
        super::ProbeAdmission::Retry
    ));
    assert_eq!(deadline, Some(original_deadline));
    assert!(matches!(
        queue.take_with_probe(
            false,
            deadline,
            original_deadline,
            || AxProbeLease::acquire(&busy)
        ),
        super::ProbeAdmission::TimedOut(2)
    ));
    drop(preparation);
}

#[test]
fn preparation_retry_respects_cancelled_generation_and_existing_paste() {
    let now = Instant::now();
    let mut capture = inserting_capture();
    let mut queue = super::InsertionQueue::default();
    assert!(queue.park(super::QueuedInsertion {
        generation: capture.generation(),
        text: "draft".into(),
        append_space: false
    }));
    assert!(matches!(
        queue.take_with_probe(true, Some(now), now, || -> Option<()> {
            panic!("pending paste must retain its lease and timer")
        }),
        super::ProbeAdmission::Idle
    ));
    assert!(queue.0.is_some());
    assert!(matches!(
        queue.take_with_probe(
            false,
            Some(now + Duration::from_millis(500)),
            now,
            || None::<()>
        ),
        super::ProbeAdmission::Retry
    ));
    capture.abandon();
    queue.discard_unless_current(&capture, &AppStatus::Recognizing);
    assert!(matches!(
        queue.take_with_probe(false, Some(now), now, || -> Option<()> {
            panic!("cancelled generation must never begin insertion")
        }),
        super::ProbeAdmission::Idle
    ));
    assert!(queue.0.is_none());
}

#[test]
fn insertion_lease_is_retained_until_failure_shutdown_or_unwind() {
    use crate::accessibility_preparation::AxProbeLease;
    use std::sync::atomic::AtomicBool;
    for fail_paste in [false, true] {
        let busy = AtomicBool::new(false);
        let lease = AxProbeLease::acquire(&busy).unwrap();
        let mut insertion = synthetic_insertion();
        if fail_paste {
            insertion.paste_error = Some(InsertError::KeyboardEvent);
        }
        let mut timers = TestPasteTimers::default();
        let mut flow = PasteFlow::begin(
            1,
            super::ProbeLeasedInsertion::new(insertion, lease),
            ClipboardRestoreDelay::default(),
            &mut timers,
        );
        assert!(AxProbeLease::acquire(&busy).is_none());
        if fail_paste {
            assert!(matches!(
                flow.handle_timer(TimerKind::PasteCommand(1), &mut timers),
                Some(super::PasteOutcome::PasteFailed(_))
            ));
        } else {
            assert!(flow.restore_without_paste().is_ok());
        }
        assert!(AxProbeLease::acquire(&busy).is_some());
    }
    let busy = AtomicBool::new(false);
    let result = std::panic::catch_unwind(|| {
        let lease = AxProbeLease::acquire(&busy).unwrap();
        let _insertion = super::ProbeLeasedInsertion::new(synthetic_insertion(), lease);
        assert!(AxProbeLease::acquire(&busy).is_none());
        panic!("simulated insertion unwind");
    });
    assert!(result.is_err());
    assert!(AxProbeLease::acquire(&busy).is_some());
}
