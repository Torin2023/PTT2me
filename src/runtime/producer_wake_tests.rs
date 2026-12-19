use super::*;
use crate::event_wake::tests::pump_until;

#[test]
fn microphone_completion_reaches_flow_and_late_callback_is_inert() {
    struct Boundary;
    impl MicrophonePermissionBoundary for Boundary {
        fn request_access(&mut self) -> bool {
            true
        }
        fn open_settings(&mut self) -> bool {
            true
        }
    }
    let source = EventSource::new(CFRunLoop::get_current());
    let mut microphone = MicrophonePermissionRuntime::default();
    let system = SystemMicrophonePermissionBoundary {
        notifier: source.notifier(),
        completion_sender: microphone.completion_sender(),
    };
    let first = system.completion();
    let late = system.completion();
    let calls = Rc::new(Cell::new(0));
    let seen = calls.clone();
    source.set_handler(move || {
        if microphone.drain_completions(|| MicrophoneAuthorization::Authorized, &mut Boundary) {
            seen.set(seen.get() + 1);
        }
    });
    source.attach();
    CFRunLoop::run_in_mode(
        unsafe { core_foundation::runloop::kCFRunLoopDefaultMode },
        Duration::ZERO,
        true,
    );
    thread::spawn(first).join().unwrap();
    pump_until(|| calls.get() == 1);
    source.close();
    thread::spawn(late).join().unwrap();
    CFRunLoop::run_in_mode(
        unsafe { core_foundation::runloop::kCFRunLoopDefaultMode },
        Duration::ZERO,
        true,
    );
    assert_eq!(calls.get(), 1);
}

#[test]
fn model_and_migration_success_or_panic_are_observed_without_periodic_poll() {
    for panics in [false, true] {
        let source = EventSource::new(CFRunLoop::get_current());
        let (release, blocked) = mpsc::channel();
        let (events, worker) = spawn_model_preparation_notified(
            move || {
                blocked.recv().unwrap();
                if panics {
                    panic!("synthetic model preparation panic");
                }
                Err(ModelStoreError::RepairRequired)
            },
            source.notifier(),
        );
        let seen = Rc::new(Cell::new(false));
        let result = seen.clone();
        source.set_handler(move || match events.try_recv() {
            Ok(Err(ModelStoreError::RepairRequired)) if !panics => result.set(true),
            Err(TryRecvError::Disconnected) if panics => result.set(true),
            Err(TryRecvError::Empty) => {}
            other => panic!("unexpected model completion: {other:?}"),
        });
        source.attach();
        CFRunLoop::run_in_mode(
            unsafe { core_foundation::runloop::kCFRunLoopDefaultMode },
            Duration::ZERO,
            true,
        );
        assert!(!seen.get());
        release.send(()).unwrap();
        pump_until(|| seen.get());
        assert_eq!(worker.join().is_err(), panics);
        source.close();

        let source = EventSource::new(CFRunLoop::get_current());
        let (release, blocked) = mpsc::channel();
        let paths = ModelPaths::from_verified_directory(std::path::Path::new(
            "/synthetic-unused-model",
        ));
        let (events, worker) = spawn_permission_migration_notified(
            paths,
            move || {
                blocked.recv().unwrap();
                if panics {
                    panic!("synthetic migration panic");
                }
                Ok(PermissionMigrationSuccess::DevelopmentBypass)
            },
            source.notifier(),
        );
        let seen = Rc::new(Cell::new(false));
        let result = seen.clone();
        source.set_handler(move || match events.try_recv() {
            Ok(result_value) if !panics => {
                assert!(matches!(
                    result_value.migration,
                    Ok(PermissionMigrationSuccess::DevelopmentBypass)
                ));
                result.set(true);
            }
            Err(TryRecvError::Disconnected) if panics => result.set(true),
            Err(TryRecvError::Empty) => {}
            _ => panic!("unexpected migration completion"),
        });
        source.attach();
        CFRunLoop::run_in_mode(
            unsafe { core_foundation::runloop::kCFRunLoopDefaultMode },
            Duration::ZERO,
            true,
        );
        assert!(!seen.get());
        release.send(()).unwrap();
        pump_until(|| seen.get());
        assert_eq!(worker.join().is_err(), panics);
    }
}

#[test]
fn nested_timer_is_queued_once_and_never_calls_runtime_during_outer_access() {
    let source = Rc::new(EventSource::new(CFRunLoop::get_current()));
    let queue = Rc::new(RefCell::new(VecDeque::new()));
    let mut timer = Some(ScheduledTimer::new(
        &CFRunLoop::get_current(),
        queue.clone(),
        source.notifier(),
        TimerKind::ResetError,
        60_000,
    ));
    let context = timer.as_ref().unwrap().context.clone();
    let weak = Rc::downgrade(&source);
    let calls = Rc::new(Cell::new(0));
    let seen = calls.clone();
    source.set_handler(move || {
        seen.set(seen.get() + 1);
        if seen.get() == 1 {
            for _ in 0..3 {
                timer_fired(std::ptr::null_mut(), Rc::as_ptr(&context).cast_mut().cast());
            }
            assert_eq!(queue.borrow().len(), 1);
            // Nested source entry is deferred before handler/Runtime borrow.
            let source = weak.upgrade().unwrap();
            CFRunLoop::run_in_mode(
                unsafe { core_foundation::runloop::kCFRunLoopDefaultMode },
                Duration::ZERO,
                true,
            );
            assert_eq!(seen.get(), 1);
            source.notifier().notify();
        } else {
            let queued = queue.borrow_mut().pop_front().unwrap();
            assert!(queued.active.get());
            cancel_timer(&CFRunLoop::get_current(), &mut timer);
            assert!(!queued.active.get());
            assert!(queue.borrow().is_empty());
        }
    });
    source.attach();
    pump_until(|| calls.get() == 2);
    source.close();
}
