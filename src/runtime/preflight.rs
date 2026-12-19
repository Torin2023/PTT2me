//! FIFO markers between the hotkey, menu and insertion queues.
use super::{HotkeySignal, PasteOutcome, UpdaterState};

// A fast restore can finish before the hotkey marker reaches the front.
// Keep both events on the same marker so cancellation consumes both.
pub(super) struct PendingDelivery {
    marker: u64,
    pub(super) generation: u64,
    outcome: PasteOutcome,
    pub(super) restored: Option<PasteOutcome>,
}

impl PendingDelivery {
    pub(super) fn outcomes(self) -> impl Iterator<Item = PasteOutcome> {
        std::iter::once(self.outcome).chain(self.restored)
    }
}

// FIFO fences bound the prefix without copying it or allowing later arrivals
// to prolong it. At most one clipboard completion and one open preflight exist.
#[derive(Default)]
pub(super) struct HotkeyPreflight {
    next: u64,
    pub(super) paste: Option<PendingDelivery>,
    pub(super) open: Option<(u64, UpdaterState)>,
    pub(super) assignment: Option<(u64, HotkeySignal)>,
}
impl HotkeyPreflight {
    pub(super) fn await_paste(&mut self, marker: u64, generation: u64, outcome: PasteOutcome) {
        debug_assert!(self.paste.is_none());
        self.paste = Some(PendingDelivery {
            marker,
            generation,
            outcome,
            restored: None,
        });
    }

    pub(super) fn defer_restore(
        &mut self,
        generation: u64,
        outcome: PasteOutcome,
    ) -> Option<PasteOutcome> {
        if matches!(outcome, PasteOutcome::Restored(_)) {
            if let Some(pending) = self.paste.as_mut().filter(|p| p.generation == generation) {
                pending.restored = Some(outcome);
                return None;
            }
        }
        Some(outcome)
    }

    pub(super) fn take_paste(&mut self, marker: u64) -> Option<PendingDelivery> {
        self.paste.take_if(|pending| pending.marker == marker)
    }

    pub(super) fn take_open(&mut self, marker: u64) -> Option<UpdaterState> {
        if self.open.as_ref().is_none_or(|(id, _)| *id != marker) {
            return None;
        }
        self.open.take().map(|(_, state)| state)
    }
    pub(super) fn marker(&mut self) -> u64 {
        self.next = self
            .next
            .checked_add(1)
            .expect("hotkey boundary identity exhausted");
        self.next
    }
}
