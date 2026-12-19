//! One-shot Core Foundation callbacks. Only the main loop consumes tokens.
use super::{Cell, EventNotifier, Rc, RefCell, VecDeque};
use core_foundation::base::TCFType;
use core_foundation::date::CFDate;
use core_foundation::runloop::{
    kCFRunLoopCommonModes, CFRunLoop, CFRunLoopTimer, CFRunLoopTimerContext, CFRunLoopTimerRef,
};
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TimerKind {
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

pub(super) struct TimerContext {
    kind: TimerKind,
    pub(super) active: Cell<bool>,
    fired: Cell<bool>,
    queue: Rc<RefCell<VecDeque<Rc<TimerContext>>>>,
    notifier: EventNotifier,
}

impl TimerContext {
    // Cancellation may follow the callback but precede the next drain pass.
    pub(super) fn active_kind(&self) -> Option<TimerKind> {
        self.active.get().then_some(self.kind)
    }
}

pub(super) struct ScheduledTimer {
    timer: CFRunLoopTimer,
    pub(super) context: Rc<TimerContext>,
}

impl ScheduledTimer {
    pub(super) fn new(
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
        // Core Foundation retains its own strong reference via the callbacks
        // below. ScheduledTimer keeps the original until invalidation.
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

    pub(super) fn remove(self, run_loop: &CFRunLoop) {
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
    // SAFETY: info is Rc::as_ptr for the live TimerContext passed to CF.
    unsafe { Rc::increment_strong_count(info.cast::<TimerContext>()) };
    info
}

extern "C" fn release_timer_context(info: *const c_void) {
    // SAFETY: balance exactly one successful retain by Core Foundation.
    unsafe { drop(Rc::from_raw(info.cast::<TimerContext>())) };
}

pub(super) const fn milliseconds_to_seconds(milliseconds: u64) -> f64 {
    milliseconds as f64 / 1_000.0
}

pub(super) extern "C" fn timer_fired(_timer: CFRunLoopTimerRef, raw_context: *mut c_void) {
    // SAFETY: CF holds the context for the callback. Take a separate strong
    // reference for this scope, even when cancellation suppresses delivery.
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

pub(super) fn cancel_timer(run_loop: &CFRunLoop, slot: &mut Option<ScheduledTimer>) {
    if let Some(timer) = slot.take() {
        timer.remove(run_loop);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event_wake::EventSource;

    #[test]
    fn stale_timer_cannot_finish_new_capture() {
        let run_loop = CFRunLoop::get_current();
        let source = EventSource::new(run_loop.clone());
        let queue = Rc::new(RefCell::new(VecDeque::new()));
        let schedule = || {
            ScheduledTimer::new(
                &run_loop,
                queue.clone(),
                source.notifier(),
                TimerKind::FinishCapture,
                60_000,
            )
        };
        let fire = |timer: &ScheduledTimer| {
            timer_fired(
                std::ptr::null_mut(),
                Rc::as_ptr(&timer.context).cast_mut().cast(),
            );
        };
        let mut first = Some(schedule());
        fire(first.as_ref().unwrap());
        cancel_timer(&run_loop, &mut first);
        let second = schedule();
        fire(&second);
        fire(&second);
        let mut pending = queue.borrow_mut();
        assert_eq!(pending.pop_front().unwrap().active_kind(), None);
        assert_eq!(
            pending.pop_front().unwrap().active_kind(),
            Some(TimerKind::FinishCapture)
        );
        assert!(pending.is_empty());
        second.remove(&run_loop);
    }
}
