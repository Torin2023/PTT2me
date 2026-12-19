//! Hosted QA driver, excluded from default builds. No model provisioning,
//! permission migration, real microphone, global hotkey, or updater.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultPhase {
    BeforePaste,
    AfterPaste,
}

#[derive(Default)]
pub(super) struct FaultProbe {
    armed: Option<FaultPhase>,
    fired: Option<FaultPhase>,
    expected_deadline: Option<Instant>,
    verified: Option<bool>,
    copy_armed: bool,
    copy_deadline: Option<Instant>,
    hold_paste: bool,
}

impl FaultProbe {
    pub(super) fn hold_confirmation(&self) -> bool {
        let now = Instant::now();
        (self.fired == Some(FaultPhase::AfterPaste)
            && self
                .expected_deadline
                .is_some_and(|deadline| now < deadline))
            || self.copy_deadline.is_some_and(|deadline| now < deadline)
    }
}

pub struct Fixture {
    owner: Pin<Box<Runtime>>,
}

impl Fixture {
    pub fn new(
        mtm: MainThreadMarker,
        model: VerifiedModel,
        owns_focus: impl Fn() -> bool + 'static,
    ) -> Self {
        Self {
            owner: Runtime::start_inner(
                mtm,
                None,
                RuntimeStartup::GuiFixture {
                    model: model.into_paths(),
                    owns_focus: Box::new(owns_focus),
                },
            ),
        }
    }

    pub fn ready(&self) -> bool {
        self.owner.controller.status() == &AppStatus::Ready
    }

    pub fn clipboard_restored(&self) -> bool {
        !self.owner.clipboard_busy()
    }

    /// The caller pumps AppKit only after the temporary borrow ends.
    pub fn press(&mut self, mono_pcm: Vec<f32>) -> Result<(), &'static str> {
        let source = self.owner.event_source.clone();
        let _guard = source.suspend();
        // SAFETY: this never moves the Runtime. The guard prevents nested
        // native callbacks from entering its event source during the borrow.
        let runtime = unsafe { self.owner.as_mut().get_unchecked_mut() };
        if !runtime.fixture_owns_focus()
            || !capture_start_allowed(
                runtime.controller.status(),
                runtime.insertion.pending.as_ref().map(|flow| flow.state),
                runtime.insertion.queue.0.is_some(),
            )
            || mono_pcm.is_empty()
            || mono_pcm.len()
                > (crate::constants::SAMPLE_RATE as u64 * crate::constants::MAX_CAPTURE_MS / 1000)
                    as usize
            || mono_pcm.iter().any(|sample| !sample.is_finite())
        {
            return Err("fixture input or focus is not ready");
        }
        runtime.capture.recorder = crate::audio::AudioRecorder::with_test_frames(
            mono_pcm,
            crate::constants::SAMPLE_RATE,
            1,
        );
        if !runtime
            .notifier
            .send(&runtime.hotkey_sender, HotkeySignal::Pressed)
        {
            return Err("fixture hotkey lane disconnected");
        }
        Ok(())
    }

    pub fn arm_worker_exit(&mut self, phase: FaultPhase) -> Result<(), &'static str> {
        let source = self.owner.event_source.clone();
        let _guard = source.suspend();
        let runtime = unsafe { self.owner.as_mut().get_unchecked_mut() };
        if runtime.controller.status() != &AppStatus::Ready || runtime.clipboard_busy() {
            return Err("cannot arm worker exit while Runtime is busy");
        }
        runtime.fixture_fault = FaultProbe {
            armed: Some(phase),
            ..FaultProbe::default()
        };
        Ok(())
    }

    pub fn prepare_copy_case(&mut self) {
        let source = self.owner.event_source.clone();
        let _guard = source.suspend();
        let runtime = unsafe { self.owner.as_mut().get_unchecked_mut() };
        runtime.fixture_fault.copy_armed = true;
    }

    pub fn allow_copy_confirmation(&mut self) {
        let source = self.owner.event_source.clone();
        let _guard = source.suspend();
        let runtime = unsafe { self.owner.as_mut().get_unchecked_mut() };
        runtime.fixture_fault.copy_deadline = None;
    }

    pub fn hold_next_paste(&mut self) {
        let source = self.owner.event_source.clone();
        let _guard = source.suspend();
        let runtime = unsafe { self.owner.as_mut().get_unchecked_mut() };
        runtime.fixture_fault.hold_paste = true;
    }

    pub fn paste_staged(&self) -> bool {
        self.owner.insertion.pending.as_ref().is_some_and(|paste| {
            paste.state == PasteFlowState::AwaitingPaste && self.owner.insertion.timer.is_none()
        })
    }

    pub fn worker_exit_verified(&self) -> Option<bool> {
        self.owner.fixture_fault.verified
    }

    pub fn release(&self) -> Result<Instant, &'static str> {
        if !self.owner.fixture_owns_focus() {
            return Err("fixture lost focus before release");
        }
        let released = Instant::now();
        self.owner
            .notifier
            .send(
                &self.owner.hotkey_sender,
                HotkeySignal::Released { short: false },
            )
            .then_some(released)
            .ok_or("fixture hotkey lane disconnected")
    }

    pub fn finish(&mut self) -> Result<(), &'static str> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let source = self.owner.event_source.clone();
            let complete = {
                let _guard = source.suspend();
                self.owner.as_mut().shutdown_after_run_step()
            };
            if complete {
                return (!self.owner.recognition.task.cleanup_failed())
                    .then_some(())
                    .ok_or("worker cleanup failed");
            }
            CFRunLoop::run_in_mode(
                unsafe { core_foundation::runloop::kCFRunLoopDefaultMode },
                Duration::from_millis(5),
                true,
            );
        }
        Err("worker cleanup timed out")
    }
}

impl Runtime {
    pub(super) fn fixture_owns_focus(&self) -> bool {
        self.fixture_focus.as_ref().is_none_or(|check| check())
    }

    pub(super) fn fire_fixture_fault(&mut self, phase: FaultPhase) {
        if phase == FaultPhase::BeforePaste && std::mem::take(&mut self.fixture_fault.hold_paste) {
            cancel_timer(&self.run_loop, &mut self.insertion.timer);
        }
        if phase == FaultPhase::AfterPaste && std::mem::take(&mut self.fixture_fault.copy_armed) {
            self.fixture_fault.copy_deadline = self
                .insertion
                .pending
                .as_ref()
                .and_then(PasteFlow::fixture_restore_deadline);
        }
        if self.fixture_fault.armed != Some(phase) {
            return;
        }
        self.fixture_fault.armed = None;
        self.fixture_fault.fired = Some(phase);
        if phase == FaultPhase::BeforePaste {
            // Keep the staged transaction, but no Command-V can race the
            // actual worker exit. Runtime's normal failure path restores it.
            cancel_timer(&self.run_loop, &mut self.insertion.timer);
        } else {
            self.fixture_fault.expected_deadline = self
                .insertion
                .pending
                .as_ref()
                .and_then(PasteFlow::fixture_restore_deadline);
        }
        self.recognition.task.exit_fixture_child();
    }

    pub(super) fn record_fixture_recovery(&mut self, error: &AsrTaskError) {
        let Some(phase) = self.fixture_fault.fired.take() else {
            return;
        };
        let verified = match phase {
            FaultPhase::BeforePaste => {
                self.insertion.pending.is_none() && self.insertion.timer.is_none()
            }
            FaultPhase::AfterPaste => {
                self.fixture_fault.expected_deadline.is_some()
                    && self
                        .insertion
                        .pending
                        .as_ref()
                        .and_then(PasteFlow::fixture_restore_deadline)
                        == self.fixture_fault.expected_deadline
            }
        };
        self.fixture_fault.verified = Some(verified && matches!(error, AsrTaskError::Disconnected));
    }

    pub(super) fn initialize_gui_fixture(&mut self, paths: ModelPaths) {
        // The fixture preflights real Accessibility and event-posting access.
        // No permissions are requested; no hardware listener/mic is started.
        self.dispatch(AppEvent::PermissionsChanged(PermissionSnapshot::all()));
        self.asr_recovery.paths = Some(paths.clone());
        if let Err(error) = self.recognition.send(
            AsrCommand::Load(paths),
            performance_diagnostics::ASR_WORKER_LOAD,
        ) {
            self.handle_asr_error(error);
        }
        self.refresh_asr_watchdog();
    }
}
