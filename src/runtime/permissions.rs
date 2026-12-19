//! Microphone prompts, permission polling and deferred event-tap transitions.
use super::*;

#[derive(Default)]
pub(super) struct PermissionRuntime {
    pub(super) retry: PermissionRetry,
    pub(super) setup_started: bool,
    pub(super) timer: Option<ScheduledTimer>,
    pub(super) applied: PermissionSnapshot,
    pub(super) microphone: MicrophonePermissionRuntime,
    pub(super) tap_needs_retry: bool,
    pub(super) deferred_tap_state: DeferredTapState,
}

pub(super) struct MicrophonePermissionRuntime {
    flow: MicrophonePermissionFlow,
    completion_sender: Sender<()>,
    completions: Receiver<()>,
}

impl Default for MicrophonePermissionRuntime {
    fn default() -> Self {
        let (completion_sender, completions) = mpsc::channel();
        Self {
            flow: MicrophonePermissionFlow::default(),
            completion_sender,
            completions,
        }
    }
}

impl MicrophonePermissionRuntime {
    pub(super) fn completion_sender(&self) -> Sender<()> {
        self.completion_sender.clone()
    }

    pub(super) fn permission_needed(
        &mut self,
        authorization: MicrophoneAuthorization,
        boundary: &mut impl MicrophonePermissionBoundary,
    ) {
        self.flow.permission_needed(authorization, boundary);
    }

    pub(super) fn drain_completions(
        &mut self,
        mut authorization: impl FnMut() -> MicrophoneAuthorization,
        boundary: &mut impl MicrophonePermissionBoundary,
    ) -> bool {
        if self.completions.try_recv().is_err() {
            return false;
        }
        self.flow.request_completed(authorization(), boundary);
        true
    }
}

pub(super) struct SystemMicrophonePermissionBoundary {
    pub(super) notifier: EventNotifier,
    pub(super) completion_sender: Sender<()>,
}

impl SystemMicrophonePermissionBoundary {
    pub(super) fn completion(&self) -> impl Fn() + Send + Sync + 'static {
        let completion_sender = self.completion_sender.clone();
        let notifier = self.notifier.clone();
        move || {
            notifier.send(&completion_sender, ());
        }
    }
}
impl MicrophonePermissionBoundary for SystemMicrophonePermissionBoundary {
    fn request_access(&mut self) -> bool {
        os_permissions::request_microphone_access(self.completion())
    }

    fn open_settings(&mut self) -> bool {
        os_permissions::open_settings(crate::state::PermissionKind::Microphone)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TapState {
    Lost,
    Restored,
}

impl TapState {
    const fn event(self) -> AppEvent {
        match self {
            Self::Lost => AppEvent::EventTapLost,
            Self::Restored => AppEvent::EventTapRestored,
        }
    }
}

#[derive(Default)]
pub(super) struct DeferredTapState {
    pending: Option<TapState>,
}

impl DeferredTapState {
    pub(super) fn observe(&mut self, status: &AppStatus, state: TapState) -> Option<AppEvent> {
        if is_dictation_in_flight(status) {
            self.pending = Some(state);
            None
        } else {
            Some(state.event())
        }
    }

    pub(super) fn take_when_idle(&mut self, status: &AppStatus) -> Option<AppEvent> {
        if is_dictation_in_flight(status) {
            None
        } else {
            self.pending.take().map(TapState::event)
        }
    }
}

impl Runtime {
    pub(super) fn start_permission_setup(&mut self) {
        self.permissions.setup_started = true;
        self.permissions.retry.restart();
        self.poll_permissions();
    }

    pub(super) fn drain_microphone_permission_completions(&mut self) -> bool {
        let mut boundary = SystemMicrophonePermissionBoundary {
            notifier: self.notifier.clone(),
            completion_sender: self.permissions.microphone.completion_sender(),
        };
        let should_repoll = self.permissions.microphone.drain_completions(
            SystemPermissionProbe::microphone_authorization,
            &mut boundary,
        );
        if should_repoll {
            self.refresh_permissions_from_interaction();
        }
        should_repoll
    }

    pub(super) fn refresh_permissions_from_interaction(&mut self) {
        self.permissions.retry.restart();
        self.poll_permissions();
    }

    pub(super) fn poll_permissions(&mut self) {
        if !self.permissions.setup_started || self.asr_shutdown.started.is_some() {
            return;
        }
        cancel_timer(&self.run_loop, &mut self.permissions.timer);
        let permissions = SystemPermissionProbe::check();
        if let Some(identity) = self.startup.permission_build_identity.as_ref() {
            let mut marker_store = SystemPermissionMigrationStore::standard();
            if persist_setup_completion_if_granted(identity, permissions, &mut marker_store)
                .is_err()
            {
                tracing::warn!(error_category = "permission_setup_marker_persistence");
            }
        }
        if permissions.microphone {
            let mut boundary = SystemMicrophonePermissionBoundary {
                notifier: self.notifier.clone(),
                completion_sender: self.permissions.microphone.completion_sender(),
            };
            self.permissions
                .microphone
                .permission_needed(MicrophoneAuthorization::Authorized, &mut boundary);
        }
        let may_change_idle_state = !matches!(
            self.controller.status(),
            AppStatus::Recording | AppStatus::Recognizing
        );
        if permissions != self.permissions.applied && may_change_idle_state {
            self.permissions.applied = permissions;
            self.dispatch(AppEvent::PermissionsChanged(permissions));
        }

        if !permissions.input_monitoring {
            self.permissions.tap_needs_retry = false;
            reset_hotkey_before_drop_notified(
                &self.hotkey_control,
                &self.hotkey_sender,
                &self.notifier,
            );
            self.hotkey.take();
            self.schedule_permission_retry(permissions);
            return;
        }

        if self.permissions.tap_needs_retry {
            reset_hotkey_before_drop_notified(
                &self.hotkey_control,
                &self.hotkey_sender,
                &self.notifier,
            );
            self.hotkey.take();
        }
        if self.hotkey.is_none() {
            match HotkeyListener::install_notified(
                self.hotkey_sender.clone(),
                self.hotkey_control.clone(),
                self.notifier.clone(),
            ) {
                Ok(listener) => {
                    self.hotkey = Some(listener);
                    self.permissions.tap_needs_retry = false;
                    self.observe_tap_state(TapState::Restored);
                }
                Err(_) => {
                    self.permissions.tap_needs_retry = true;
                    self.observe_tap_state(TapState::Lost);
                }
            }
        }
        self.schedule_permission_retry(permissions);
    }

    fn schedule_permission_retry(&mut self, permissions: PermissionSnapshot) {
        if let Some(delay) = self
            .permissions
            .retry
            .next(permissions != PermissionSnapshot::all() || self.permissions.tap_needs_retry)
        {
            self.permissions.timer = Some(ScheduledTimer::new(
                &self.run_loop,
                self.timer_events.clone(),
                self.notifier.clone(),
                TimerKind::PollPermissions,
                delay,
            ));
        }
    }

    pub(super) fn observe_tap_state(&mut self, state: TapState) {
        if let Some(event) = self
            .permissions
            .deferred_tap_state
            .observe(self.controller.status(), state)
        {
            self.dispatch(event);
        }
    }

    pub(super) fn flush_deferred_tap_state(&mut self) {
        if let Some(event) = self
            .permissions
            .deferred_tap_state
            .take_when_idle(self.controller.status())
        {
            self.dispatch(event);
        }
    }
}
