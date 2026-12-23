//! Publish preferences to the menu and keyboard gate before persistence.
use super::*;

pub(super) struct PreferenceState {
    pub(super) input: RuntimePreferences<SystemPreferenceStore>,
    pub(super) output: OutputPreferenceController<SystemOutputPreferenceStore>,
    pub(super) asr: AsrPreferenceController<SystemAsrPreferenceStore>,
}

pub(super) struct RuntimePreferences<R: RawPreferenceStore> {
    current: Preferences,
    repository: PreferenceRepository<R>,
}

impl<R: RawPreferenceStore> RuntimePreferences<R> {
    pub(super) fn new(current: Preferences, repository: PreferenceRepository<R>) -> Self {
        Self {
            current,
            repository,
        }
    }

    pub(super) fn current(&self) -> Preferences {
        self.current
    }

    // The live UI splits mutation from persistence so menu and gate state are
    // updated before synchronous user-defaults I/O; this combined form is the
    // repository-level command contract exercised by the focused unit test.
    #[cfg(test)]
    pub(super) fn apply(&mut self, command: MenuCommand) -> Result<(), ()> {
        self.apply_in_memory(command)?;
        self.persist().map_err(|_| ())
    }

    fn apply_in_memory(&mut self, command: MenuCommand) -> Result<(), ()> {
        match command {
            MenuCommand::ResetTrigger => self.current.trigger = TriggerKey::FnGlobe,
            MenuCommand::SetThreshold(threshold) => self.current.threshold = threshold,
            MenuCommand::BeginTriggerAssignment { .. }
            | MenuCommand::SetAppendSpace(_)
            | MenuCommand::SetPostprocess(_)
            | MenuCommand::SetClipboardRestoreDelay(_)
            | MenuCommand::SetAsrProfile(_)
            | MenuCommand::Boundary(_) => return Err(()),
        }
        Ok(())
    }

    pub(super) fn select_trigger(&mut self, trigger: TriggerKey) {
        self.current.trigger = trigger;
    }

    pub(super) fn persist(&mut self) -> Result<(), PreferenceError> {
        self.repository.save(self.current)
    }

    #[cfg(test)]
    pub(super) fn saved(&self) -> Preferences {
        self.repository.load()
    }
}

pub(super) fn apply_output_menu_command<R: RawOutputPreferenceStore>(
    command: MenuCommand,
    preferences: &mut OutputPreferenceController<R>,
) -> Result<(), OutputPreferenceError> {
    match command {
        MenuCommand::SetAppendSpace(value) => preferences.set_append_space(value),
        MenuCommand::SetPostprocess(value) => preferences.set_postprocess(value),
        MenuCommand::SetClipboardRestoreDelay(value) => preferences.set_restore_delay(value),
        _ => Ok(()),
    }
}

#[derive(Default)]
pub(super) struct AssignmentTracker {
    active_epoch: Option<AssignmentEpoch>,
}

impl AssignmentTracker {
    pub(super) fn begin(&mut self, epoch: AssignmentEpoch) {
        self.active_epoch = Some(epoch);
    }

    pub(super) fn cancel_unless_ready(&mut self, status: &AppStatus, control: &HotkeyControl) {
        if status == &AppStatus::Ready {
            return;
        }
        if let Some(epoch) = self.active_epoch.take() {
            control.cancel_assignment(epoch);
        }
        control.cancel_current_assignment();
    }

    pub(super) fn accept_selection(
        &mut self,
        trigger: TriggerKey,
        epoch: AssignmentEpoch,
        status: &AppStatus,
    ) -> Option<TriggerKey> {
        if status == &AppStatus::Ready && self.active_epoch == Some(epoch) {
            self.active_epoch = None;
            Some(trigger)
        } else {
            None
        }
    }

    pub(super) fn accept_cancellation(&mut self, epoch: AssignmentEpoch) -> bool {
        if self.active_epoch == Some(epoch) {
            self.active_epoch = None;
            true
        } else {
            false
        }
    }

    #[cfg(test)]
    pub(super) fn is_active(&self) -> bool {
        self.active_epoch.is_some()
    }
}

impl Runtime {
    pub(super) fn handle_preference_command(&mut self, command: MenuCommand) {
        if command == MenuCommand::ResetTrigger {
            let pending_epoch =
                self.preflight
                    .assignment
                    .as_ref()
                    .and_then(|(_, signal)| match signal {
                        HotkeySignal::AssignmentSelected { epoch, .. }
                        | HotkeySignal::AssignmentCancelled { epoch } => Some(*epoch),
                        _ => None,
                    });
            if pending_epoch.is_some() && pending_epoch == self.assignment.active_epoch {
                self.preflight.assignment = None;
                self.notifier.notify();
            }
            self.assignment.active_epoch = None;
        }
        if let MenuCommand::BeginTriggerAssignment { epoch } = command {
            if self.controller.status() == &AppStatus::Ready {
                self.assignment.begin(epoch);
                self.menu.render_assignment();
            } else {
                self.hotkey_control.cancel_assignment(epoch);
            }
            return;
        }

        if matches!(
            command,
            MenuCommand::SetAppendSpace(_)
                | MenuCommand::SetPostprocess(_)
                | MenuCommand::SetClipboardRestoreDelay(_)
        ) {
            if apply_output_menu_command(command, &mut self.settings.output).is_err() {
                tracing::warn!(error_category = "output_preference_persistence");
            }
            self.menu
                .render_append_space(self.settings.output.current().append_space);
            self.menu
                .render_postprocess(self.settings.output.current().postprocess);
            self.menu
                .render_clipboard_restore_delay(self.settings.output.current().restore_delay);
            return;
        }

        if let MenuCommand::SetAsrProfile(profile) = command {
            if self.settings.asr.select(profile).is_err() {
                tracing::warn!(error_category = "asr_profile_persistence");
            }
            self.menu.render_asr_profile(self.settings.asr.snapshot());
            return;
        }

        if self.settings.input.apply_in_memory(command).is_ok() {
            self.publish_preferences();
        }
    }

    pub(super) fn publish_preferences(&mut self) {
        let preferences = self.settings.input.current();
        self.menu.render_preferences(preferences);
        self.hotkey_control.set_preferences(preferences);
        if self.settings.input.persist().is_err() {
            tracing::warn!(error_category = "preference_persistence");
        }
    }
}
