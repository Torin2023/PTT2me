//! Hosted QA driver, excluded from default builds. No model provisioning,
//! permission migration, real microphone, global hotkey, or updater.
use super::*;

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
