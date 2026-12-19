use super::*;
use core_foundation::runloop::kCFRunLoopDefaultMode;

fn ready() -> AppController {
    let mut controller = AppController::new();
    controller.handle(AppEvent::PermissionsChanged(PermissionSnapshot::all()));
    controller.handle(AppEvent::ModelLoaded(Ok(())));
    controller
}

#[test]
fn bounded_paste_and_open_fences_preserve_busy_prefix_and_later_press() {
    let mut controller = ready();
    controller.handle(AppEvent::TriggerPressed);
    controller.handle(AppEvent::TriggerReleased { short: false });
    let mut capture = DictationCapture::default();
    capture.begin();
    capture.phase = CapturePhase::Inserting;
    let mut preflight = HotkeyPreflight::default();
    let paste = preflight.marker();
    let open = preflight.marker();
    preflight.paste = Some((paste, capture.generation, PasteOutcome::Delivered));
    preflight.open = Some((open, UpdaterState::Current));
    let mut hotkeys = VecDeque::from(vec![HotkeySignal::Pressed; 70]);
    hotkeys.push_back(HotkeySignal::Boundary(open));
    hotkeys.push_back(HotkeySignal::Boundary(paste));
    hotkeys.push_back(HotkeySignal::Pressed);
    let mut cursor = 0;
    let mut presses = 0;
    let mut opened = false;
    let mut passes = 0;
    loop {
        let more = drain_event_lanes(
            &mut cursor,
            |lane| {
                if lane != 8 {
                    return false;
                }
                let Some(signal) = hotkeys.pop_front() else {
                    return false;
                };
                match signal {
                    HotkeySignal::Boundary(marker) => {
                        if preflight.take_open(marker).is_some() {
                            opened = updater_open_allowed(controller.status(), false);
                        }
                        if let Some((generation, outcome)) = preflight.take_paste(marker) {
                            assert_eq!(presses, 0);
                            controller.handle(
                                outcome.foreground_event(generation, &capture).unwrap(),
                            );
                        }
                    }
                    HotkeySignal::Pressed => {
                        if capture_start_allowed(
                            controller.status(),
                            Some(PasteFlowState::AwaitingRestore),
                            false,
                        ) {
                            presses += 1;
                            controller.handle(AppEvent::TriggerPressed);
                        }
                    }
                    _ => unreachable!(),
                }
                true
            },
            || Duration::ZERO,
        );
        passes += 1;
        if passes <= 2 {
            assert_eq!(controller.status(), &AppStatus::Recognizing);
            assert!(preflight.paste.is_some());
            assert!(!opened);
        }
        if !more {
            break;
        }
    }
    assert_eq!(passes, 3);
    assert_eq!(presses, 1);
    assert!(
        !opened,
        "open prefix was completed while foreground remained busy"
    );
    assert!(preflight.take_paste(paste).is_none());
    assert!(preflight.take_open(open).is_none());
    assert_eq!(controller.status(), &AppStatus::Recording);
}

#[test]
fn assignment_waits_for_bounded_command_prefix_and_keeps_other_lanes_live() {
    let control = HotkeyControl::new(Preferences::default());
    let epoch = control.begin_assignment().unwrap();
    let mut assignment = AssignmentTracker::default();
    let mut preflight = HotkeyPreflight::default();
    let marker = preflight.marker();
    let selected = TriggerKey::FnGlobe;
    preflight.assignment = Some((
        marker,
        HotkeySignal::AssignmentSelected {
            trigger: selected,
            epoch,
        },
    ));
    let mut commands = VecDeque::from(vec![MenuCommand::SetAppendSpace(true); 40]);
    commands.push_back(MenuCommand::BeginTriggerAssignment { epoch });
    commands.push_back(MenuCommand::Boundary(marker));
    let mut cursor = 8; // hotkey lane can be first on this continuation
    let mut accepted = None;
    let mut other_results = 1;
    let mut passes = 0;
    loop {
        let more = drain_event_lanes(
            &mut cursor,
            |lane| match lane {
                7 => {
                    let Some(command) = commands.pop_front() else {
                        return false;
                    };
                    match command {
                        MenuCommand::BeginTriggerAssignment { epoch } => {
                            assignment.begin(epoch)
                        }
                        MenuCommand::Boundary(id) if id == marker => {
                            let (_, signal) = preflight.assignment.take().unwrap();
                            if let HotkeySignal::AssignmentSelected { trigger, epoch } = signal
                            {
                                accepted = assignment.accept_selection(
                                    trigger,
                                    epoch,
                                    &AppStatus::Ready,
                                );
                            }
                        }
                        _ => {}
                    }
                    true
                }
                8 => {
                    assert!(preflight.assignment.is_some() || accepted.is_some());
                    false
                }
                10 if other_results != 0 => {
                    other_results -= 1;
                    true
                }
                _ => false,
            },
            || Duration::ZERO,
        );
        passes += 1;
        if passes == 1 {
            assert!(accepted.is_none());
            assert_eq!(other_results, 0);
        }
        if !more {
            break;
        }
    }
    assert_eq!(accepted, Some(selected));
    assert_eq!(passes, 2);
    assert!(assignment
        .accept_selection(selected, epoch, &AppStatus::Ready)
        .is_none());
    assert!(!assignment.accept_cancellation(epoch));
}

#[test]
fn revoked_permissions_block_capture_and_asr_recovery_until_granted() {
    let mut controller = ready();
    let revoked = PermissionSnapshot {
        microphone: false,
        ..PermissionSnapshot::all()
    };
    // Runtime probes before sending TriggerPressed, and before ModelLoaded.
    controller.handle(AppEvent::PermissionsChanged(revoked));
    assert!(!capture_start_allowed(controller.status(), None, false));
    assert!(controller.handle(AppEvent::TriggerPressed).is_empty());
    controller.handle(AppEvent::AsrRecoveryStarted);
    controller.handle(AppEvent::PermissionsChanged(revoked));
    controller.handle(AppEvent::ModelLoaded(Ok(())));
    assert!(matches!(
        controller.status(),
        AppStatus::PermissionBlocked(_)
    ));
}

#[test]
fn timer_tokens_defer_during_initialization_and_cancel_old_generation() {
    let source = EventSource::new(CFRunLoop::get_current());
    let queue = Rc::new(RefCell::new(VecDeque::new()));
    let old = ScheduledTimer::new(
        &CFRunLoop::get_current(),
        queue.clone(),
        source.notifier(),
        TimerKind::ResetError,
        0,
    );
    CFRunLoop::run_in_mode(
        unsafe { kCFRunLoopDefaultMode },
        Duration::from_millis(10),
        true,
    );
    assert_eq!(
        queue.borrow().len(),
        1,
        "timer queues before source registration"
    );
    old.remove(&CFRunLoop::get_current());
    let timer = ScheduledTimer::new(
        &CFRunLoop::get_current(),
        queue.clone(),
        source.notifier(),
        TimerKind::FinishCapture,
        0,
    );
    let calls = Rc::new(Cell::new(0));
    let seen = calls.clone();
    let pending = queue.clone();
    source.set_handler(move || {
        while let Some(event) = pending.borrow_mut().pop_front() {
            if event.active.get() {
                assert_eq!(event.kind, TimerKind::FinishCapture);
                seen.set(seen.get() + 1);
            }
        }
    });
    source.attach();
    let deadline = Instant::now() + Duration::from_secs(1);
    while calls.get() == 0 {
        assert!(Instant::now() < deadline);
        CFRunLoop::run_in_mode(
            unsafe { kCFRunLoopDefaultMode },
            Duration::from_millis(10),
            true,
        );
    }
    assert_eq!(calls.get(), 1);
    timer.remove(&CFRunLoop::get_current());
    source.close();
}

#[test]
fn guarded_owner_step_can_pump_timers_without_reborrowing_pointee() {
    let source = EventSource::new(CFRunLoop::get_current());
    let mut owner = Box::pin(0usize);
    let pointer = &mut *owner as *mut usize;
    source.set_handler(move || unsafe {
        *pointer += 1;
    });
    source.attach();
    pump_until_cleanup_guarded(
        &mut owner,
        || source.suspend(),
        |probe| {
            if *probe == 1 {
                return true;
            }
            // Deliberately pump the source inside the exclusive step access.
            // The callback is deferred before it constructs another reference.
            CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, Duration::ZERO, true);
            assert_eq!(*probe, 0);
            false
        },
        || {
            CFRunLoop::run_in_mode(
                unsafe { kCFRunLoopDefaultMode },
                Duration::from_millis(10),
                true,
            );
        },
    );
    assert_eq!(*owner, 1);
    source.close();
}
