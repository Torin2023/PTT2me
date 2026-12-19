//! Identity and accepted transitions of one push-to-talk cycle.
use super::AppStatus;

#[derive(Default, PartialEq, Eq)]
pub(super) enum CapturePhase {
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
pub(super) struct DictationCapture {
    generation: u64,
    latest_started_generation: u64,
    phase: CapturePhase,
}

impl DictationCapture {
    pub(super) fn generation(&self) -> u64 {
        self.generation
    }

    pub(super) fn latest_started_generation(&self) -> u64 {
        self.latest_started_generation
    }

    pub(super) fn phase(&self) -> &CapturePhase {
        &self.phase
    }

    pub(super) fn is_inserting(&self, generation: u64, status: &AppStatus) -> bool {
        self.generation == generation
            && self.phase == CapturePhase::Inserting
            && *status == AppStatus::Recognizing
    }

    pub(super) fn begin(&mut self) {
        self.abandon();
        self.latest_started_generation = self.generation;
        self.phase = CapturePhase::Recording;
    }

    pub(super) fn abandon(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.phase = CapturePhase::Inactive;
    }

    pub(super) fn abandon_unless_active(&mut self, status: &AppStatus) -> bool {
        if self.phase != CapturePhase::Inactive
            && !matches!(status, AppStatus::Recording | AppStatus::Recognizing)
        {
            self.abandon();
            true
        } else {
            false
        }
    }

    pub(super) fn accept_recognition(&mut self, generation: Option<u64>) -> bool {
        if generation != Some(self.generation) || self.phase != CapturePhase::Submitted {
            return false;
        }
        self.phase = CapturePhase::Inserting;
        true
    }

    pub(super) fn expect_preparation(&mut self) -> Option<u64> {
        if self.phase != CapturePhase::Recording {
            return None;
        }
        self.phase = CapturePhase::Preparing;
        Some(self.generation)
    }

    pub(super) fn accept(&mut self, generation: u64, status: &AppStatus) -> bool {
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
