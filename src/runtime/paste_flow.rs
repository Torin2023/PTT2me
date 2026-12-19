//! One transaction owns the clipboard until restoration or shutdown.
use super::*;

pub(super) trait PasteInsertion {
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
pub(super) struct ProbeLeasedInsertion<I, G> {
    insertion: I,
    lease: Option<G>,
}

pub(super) type LeasedTextInsertion = ProbeLeasedInsertion<
    PendingTextInsertion,
    crate::accessibility_preparation::AxProbeLease<'static>,
>;

impl<I, G> ProbeLeasedInsertion<I, G> {
    pub(super) fn new(insertion: I, lease: G) -> Self {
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

const PASTE_CONFIRM_POLL_MS: u64 = 30;

pub(super) trait PasteFlowBoundary {
    fn schedule(&mut self, kind: TimerKind, delay_ms: u64);

    fn now(&self) -> Instant {
        Instant::now()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PasteFlowState {
    AwaitingPaste,
    AwaitingRestore,
    Finished,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum PasteOutcome {
    Delivered,
    PasteFailed(InsertError),
    Restored(Result<(), InsertError>),
}

impl PasteOutcome {
    pub(super) fn foreground_event(
        &self,
        generation: u64,
        capture: &DictationCapture,
    ) -> Option<AppEvent> {
        match self {
            Self::Delivered if generation == capture.generation() => {
                Some(AppEvent::PasteFinished(Ok(())))
            }
            Self::PasteFailed(error) if generation == capture.generation() => {
                Some(AppEvent::PasteFinished(Err(*error)))
            }
            Self::Restored(Err(_))
                if generation == capture.latest_started_generation()
                    && capture.phase() == &CapturePhase::Inactive =>
            {
                Some(AppEvent::ClipboardRestoreFailed)
            }
            _ => None,
        }
    }
}

pub(super) struct PasteFlow<I> {
    insertion: I,
    pub(super) generation: u64,
    pub(super) state: PasteFlowState,
    restore_delay: ClipboardRestoreDelay,
    restore_deadline: Option<Instant>,
}

impl<I: PasteInsertion> PasteFlow<I> {
    pub(super) fn begin(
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

    #[cfg(feature = "test-support")]
    pub(super) fn fixture_restore_deadline(&self) -> Option<Instant> {
        self.restore_deadline
    }

    pub(super) fn expects_timer(&self, kind: TimerKind) -> bool {
        matches!((self.state, kind),
            (PasteFlowState::AwaitingPaste, TimerKind::PasteCommand(generation))
            | (PasteFlowState::AwaitingRestore, TimerKind::ConfirmPaste(generation) | TimerKind::RestorePasteboard(generation))
            if generation == self.generation)
    }

    // A failed restore can retry in Drop. Release that owner before the
    // caller handles the outcome and takes the next clipboard snapshot.
    pub(super) fn advance(
        mut self,
        kind: TimerKind,
        boundary: &mut impl PasteFlowBoundary,
    ) -> (Option<Self>, Option<PasteOutcome>) {
        let outcome = self.handle_timer(kind, boundary);
        let pending = if self.is_finished() { None } else { Some(self) };
        (pending, outcome)
    }

    pub(super) fn handle_timer(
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
        PasteOutcome::Restored(self.restore_without_paste())
    }

    pub(super) fn is_finished(&self) -> bool {
        self.state == PasteFlowState::Finished
    }

    pub(super) fn restore_without_paste(&mut self) -> Result<(), InsertError> {
        if self.is_finished() {
            return Ok(());
        }
        let result = self.insertion.restore();
        self.state = PasteFlowState::Finished;
        result
    }
}
