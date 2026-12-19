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
    let generation = capture.expect_preparation().unwrap();
    assert!(capture.accept(generation, &AppStatus::Recognizing));
    assert!(capture.accept_recognition(Some(generation)));
    let mut preflight = HotkeyPreflight::default();
    let paste = preflight.marker();
    let open = preflight.marker();
    preflight.await_paste(paste, capture.generation(), PasteOutcome::Delivered);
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
                        if let Some(pending) = preflight.take_paste(marker) {
                            assert_eq!(presses, 0);
                            let generation = pending.generation;
                            for outcome in pending.outcomes() {
                                controller.handle(
                                    outcome.foreground_event(generation, &capture).unwrap(),
                                );
                            }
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
                        MenuCommand::BeginTriggerAssignment { epoch } => assignment.begin(epoch),
                        MenuCommand::Boundary(id) if id == marker => {
                            let (_, signal) = preflight.assignment.take().unwrap();
                            if let HotkeySignal::AssignmentSelected { trigger, epoch } = signal {
                                accepted =
                                    assignment.accept_selection(trigger, epoch, &AppStatus::Ready);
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
            if let Some(kind) = event.active_kind() {
                assert_eq!(kind, TimerKind::FinishCapture);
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

#[test]
fn restore_before_hotkey_boundary_waits_for_the_matching_delivery() {
    let mut controller = ready();
    controller.handle(AppEvent::TriggerPressed);
    controller.handle(AppEvent::TriggerReleased { short: false });
    let mut capture = DictationCapture::default();
    capture.begin();
    let generation = capture.expect_preparation().unwrap();
    assert!(capture.accept(generation, controller.status()));
    assert!(capture.accept_recognition(Some(generation)));

    let mut fence = HotkeyPreflight::default();
    let marker = fence.marker();
    fence.await_paste(marker, generation, PasteOutcome::Delivered);
    let previous = fence.defer_restore(generation - 1, PasteOutcome::Restored(Ok(())));
    assert_eq!(previous, Some(PasteOutcome::Restored(Ok(()))));
    assert!(fence.paste.as_ref().unwrap().restored.is_none());
    let failed = PasteOutcome::Restored(Err(InsertError::PasteboardRestore));
    assert!(fence.defer_restore(generation, failed).is_none());
    assert!(fence.take_paste(marker + 1).is_none());
    assert!(controller.handle(AppEvent::TriggerPressed).is_empty());

    let pending = fence.take_paste(marker).unwrap();
    assert_eq!(pending.generation, generation);
    let mut outcomes = pending.outcomes();
    let delivery = outcomes.next().unwrap();
    assert_eq!(delivery, PasteOutcome::Delivered);
    controller.handle(delivery.foreground_event(generation, &capture).unwrap());
    assert_eq!(controller.status(), &AppStatus::Ready);
    assert!(capture.abandon_unless_active(controller.status()));
    let restored = outcomes.next().unwrap();
    assert_eq!(
        restored,
        PasteOutcome::Restored(Err(InsertError::PasteboardRestore))
    );
    controller.handle(restored.foreground_event(generation, &capture).unwrap());
    assert!(matches!(
        controller.status(),
        AppStatus::Error {
            recoverable: true,
            ..
        }
    ));
    assert!(outcomes.next().is_none());
    assert!(fence.take_paste(marker).is_none());
}

#[test]
fn capture_limit_and_release_finish_only_once_in_either_order() {
    for (first, second, delay_ms) in [
        (
            AppEvent::CaptureLimitReached,
            AppEvent::TriggerReleased { short: false },
            0,
        ),
        (
            AppEvent::TriggerReleased { short: false },
            AppEvent::CaptureLimitReached,
            180,
        ),
    ] {
        let mut controller = ready();
        let mut capture = DictationCapture::default();
        assert_eq!(
            controller.handle(AppEvent::TriggerPressed),
            vec![Effect::StartCapture]
        );
        capture.begin();
        assert_eq!(
            controller.handle(first),
            vec![Effect::FinishCaptureAfter { delay_ms }]
        );
        assert!(controller.handle(second).is_empty());
        assert_eq!(controller.status(), &AppStatus::Recognizing);
        assert_eq!(capture.expect_preparation(), Some(capture.generation()));
        assert!(capture.expect_preparation().is_none());
    }
}

#[test]
fn a_cancelled_dictation_cannot_deliver_into_a_new_submission() {
    let mut capture = DictationCapture::default();
    capture.begin();
    let old = capture.expect_preparation().unwrap();
    assert!(capture.accept(old, &AppStatus::Recognizing));
    capture.abandon();
    capture.begin();
    let new = capture.expect_preparation().unwrap();
    assert!(!capture.accept(old, &AppStatus::Recognizing));
    assert!(capture.accept(new, &AppStatus::Recognizing));
    assert!(!capture.accept_recognition(None));
    assert!(!capture.accept_recognition(Some(old)));
    assert!(capture.accept_recognition(Some(new)));
    assert!(!capture.accept_recognition(Some(new)));
    let delivery = PasteOutcome::Delivered.foreground_event(old, &capture);
    assert!(delivery.is_none());
}

#[test]
fn waiting_phrase_survives_a_busy_clipboard_and_is_consumed_once() {
    let mut queue = InsertionQueue::default();
    for generation in [4, 5] {
        let inserted = queue.park(QueuedInsertion {
            generation,
            text: generation.to_string(),
            append_space: false,
        });
        assert_eq!(inserted, generation == 4);
    }
    assert!(queue.take_if_unblocked(true).is_none());
    let phrase = queue.take_if_unblocked(false).unwrap();
    assert_eq!(phrase.generation, 4);
    assert_eq!(phrase.text, "4");
    assert!(queue.take_if_unblocked(false).is_none());
}
