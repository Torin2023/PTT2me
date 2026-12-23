//! Admission, queueing and ordering of clipboard transactions.
use super::*;

const INSERTION_PROBE_RETRY_MS: u64 = 10;

pub(super) enum ProbeAdmission<G> {
    Idle,
    Retry,
    TimedOut(u64),
    Ready(QueuedInsertion, G),
}

pub(super) fn remember_preparation_deadline(
    current: &mut Option<Instant>,
    started: Option<Instant>,
) {
    // A rejected second capture request must retain the first worker's bound.
    if let Some(deadline) = started {
        *current = Some(deadline);
    }
}

// Only recognized text waits here; no audio, native objects or hotkeys are queued.
pub(super) struct QueuedInsertion {
    pub(super) generation: u64,
    pub(super) text: String,
    pub(super) append_space: bool,
}

impl QueuedInsertion {
    pub(super) fn from_recognition(
        generation: u64,
        text: String,
        output: crate::output_preferences::OutputPreferences,
    ) -> Self {
        Self {
            generation,
            text: output.prepare_text(text),
            append_space: output.append_space,
        }
    }
}

#[derive(Default)]
pub(super) struct InsertionQueue(pub(super) Option<QueuedInsertion>);

impl InsertionQueue {
    pub(super) fn park(&mut self, insertion: QueuedInsertion) -> bool {
        if self.0.is_some() {
            return false;
        }
        self.0 = Some(insertion);
        true
    }

    pub(super) fn discard_unless_current(
        &mut self,
        capture: &DictationCapture,
        status: &AppStatus,
    ) {
        if self
            .0
            .as_ref()
            .is_some_and(|queued| !capture.is_inserting(queued.generation, status))
        {
            self.0 = None;
        }
    }

    pub(super) fn take_with_probe<G>(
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

    pub(super) fn take_if_unblocked(&mut self, paste_pending: bool) -> Option<QueuedInsertion> {
        if paste_pending {
            None
        } else {
            self.0.take()
        }
    }
}

/// One live clipboard transaction and one waiting phrase.
pub(super) struct InsertionRuntime<I = LeasedTextInsertion> {
    pub(super) timer: Option<ScheduledTimer>,
    pub(super) pending: Option<PasteFlow<I>>,
    pub(super) queue: InsertionQueue,
    pub(super) preparation_deadline: Option<Instant>,
}

impl<I: PasteInsertion> InsertionRuntime<I> {
    pub(super) fn new() -> Self {
        Self {
            timer: None,
            pending: None,
            queue: InsertionQueue::default(),
            preparation_deadline: None,
        }
    }

    fn admit<G>(&mut self, now: Instant, acquire: impl FnOnce() -> Option<G>) -> ProbeAdmission<G> {
        let admission = self.queue.take_with_probe(
            self.pending.is_some(),
            self.preparation_deadline,
            now,
            acquire,
        );
        if matches!(admission, ProbeAdmission::Ready(..)) {
            self.preparation_deadline = None;
        }
        admission
    }

    fn take_due(&mut self, kind: TimerKind) -> Option<PasteFlow<I>> {
        self.pending.take_if(|flow| flow.expects_timer(kind))
    }

    pub(super) fn discard_unless_current(
        &mut self,
        capture: &DictationCapture,
        status: &AppStatus,
        run_loop: &CFRunLoop,
    ) {
        self.queue.discard_unless_current(capture, status);
        // The ASR worker can disconnect in the gap between staging the text
        // and Command-V. After delivery the old clipboard owner must instead
        // keep its original restore timer, even as the next dictation starts.
        if self.pending.as_ref().is_some_and(|flow| {
            flow.state == PasteFlowState::AwaitingPaste
                && !capture.is_inserting(flow.generation, status)
        }) {
            cancel_timer(run_loop, &mut self.timer);
            if self.restore_pending().is_err() {
                tracing::warn!(error_category = "pasteboard_restore_on_cancel");
            }
        }
    }

    pub(super) fn restore_pending(&mut self) -> Result<(), InsertError> {
        match self.pending.take() {
            Some(mut flow) => flow.restore_without_paste(),
            None => Ok(()),
        }
    }
}

impl Runtime {
    pub(super) fn handle_paste_outcome(&mut self, generation: u64, outcome: PasteOutcome) {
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
                self.preflight.await_paste(marker, generation, outcome);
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

    pub(super) fn enqueue_insertion(&mut self, text: String) {
        let output = self.settings.output.current();
        let queued =
            QueuedInsertion::from_recognition(self.dictation_capture.generation(), text, output);
        if !self.insertion.queue.park(queued) {
            tracing::error!(error_category = "insertion_queue_occupied");
        }
        self.drain_insertion_queue();
    }

    pub(super) fn clipboard_busy(&self) -> bool {
        self.insertion.pending.is_some() || self.insertion.queue.0.is_some()
    }

    fn replace_insertion_timer(&mut self, kind: TimerKind, delay_ms: u64) {
        cancel_timer(&self.run_loop, &mut self.insertion.timer);
        self.insertion.timer = Some(ScheduledTimer::new(
            &self.run_loop,
            self.timer_events.clone(),
            self.notifier.clone(),
            kind,
            delay_ms,
        ));
    }

    pub(super) fn drain_insertion_queue(&mut self) {
        self.insertion.discard_unless_current(
            &self.dictation_capture,
            self.controller.status(),
            &self.run_loop,
        );
        if self.asr_shutdown.started.is_some() {
            return;
        }
        let now = Instant::now();
        let (queued, probe_lease) = match self.insertion.admit(
            now,
            crate::accessibility_preparation::try_acquire_insertion_probe,
        ) {
            ProbeAdmission::Idle => return,
            ProbeAdmission::Retry => {
                // Existing one-entry queue remains untouched. Never wait for AX
                // on the main loop or start a second clipboard transaction.
                let remaining_ms = self
                    .insertion
                    .preparation_deadline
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
                cancel_timer(&self.run_loop, &mut self.insertion.timer);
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
        #[cfg(feature = "test-support")]
        if !self.fixture_owns_focus() {
            self.handle_paste_outcome(
                queued.generation,
                PasteOutcome::PasteFailed(fixture_focus_error()),
            );
            return;
        }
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
                    self.settings.output.current().restore_delay,
                    self,
                );
                self.insertion.pending = Some(flow);
                #[cfg(feature = "test-support")]
                self.fire_fixture_fault(gui_fixture::FaultPhase::BeforePaste);
                self.render_updater_menu();
            }
            Err(error) => {
                drop(probe_lease);
                self.handle_paste_outcome(queued.generation, PasteOutcome::PasteFailed(error))
            }
        }
    }

    pub(super) fn advance_pending_paste(&mut self, kind: TimerKind) {
        #[cfg(feature = "test-support")]
        if matches!(kind, TimerKind::ConfirmPaste(_))
            && self.fixture_fault.hold_confirmation()
            && self
                .insertion
                .pending
                .as_ref()
                .is_some_and(|flow| flow.expects_timer(kind))
        {
            // Let the fixture observe the actual fault or new copy before
            // early confirmation, without moving the original fallback deadline.
            self.replace_insertion_timer(kind, 5);
            return;
        }
        let Some(flow) = self.insertion.take_due(kind) else {
            return;
        };
        cancel_timer(&self.run_loop, &mut self.insertion.timer);
        let generation = flow.generation;
        #[cfg(feature = "test-support")]
        if matches!(kind, TimerKind::PasteCommand(_)) && !self.fixture_owns_focus() {
            let mut flow = flow;
            let error = flow
                .restore_without_paste()
                .err()
                .unwrap_or_else(fixture_focus_error);
            self.handle_paste_outcome(generation, PasteOutcome::PasteFailed(error));
            return;
        }
        let (pending, outcome) = flow.advance(kind, self);
        self.insertion.pending = pending;
        if let Some(outcome) = outcome {
            #[cfg(feature = "test-support")]
            if matches!(outcome, PasteOutcome::Delivered) {
                self.fire_fixture_fault(gui_fixture::FaultPhase::AfterPaste);
            }
            self.handle_paste_outcome(generation, outcome);
        }
        self.drain_insertion_queue();
        self.render_updater_menu();
        self.try_orderly_quit();
    }
}

#[cfg(feature = "test-support")]
fn fixture_focus_error() -> InsertError {
    InsertError::accessibility("fixture_lost_focus", None, None)
}

impl PasteFlowBoundary for Runtime {
    fn schedule(&mut self, kind: TimerKind, delay_ms: u64) {
        self.replace_insertion_timer(kind, delay_ms);
    }
}

pub(super) fn log_text_insertion_error(error: InsertError) {
    tracing::warn!(
        error_category = "text_insertion",
        error_kind = error.kind(),
        diagnostic_stage = ?error.diagnostic_stage(),
        ax_attribute = ?error.ax_attribute(),
        ax_error_code = ?error.ax_error_code(),
        error = %error,
    );
}

#[cfg(test)]
#[path = "insertion_tests.rs"]
mod tests;
