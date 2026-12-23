use objc2::rc::Retained;
use objc2_foundation::{NSString, NSUserDefaults};

const APPEND_SPACE_KEY: &str = "ptt2me.output.append-space";
const POSTPROCESS_KEY: &str = "ptt2me.output.postprocess";
const RESTORE_DELAY_KEY: &str = "ptt2me.output.restore-delay-ms";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u16)]
pub enum ClipboardRestoreDelay {
    Ms250 = 250,
    Ms500 = 500,
    #[default]
    Ms750 = 750,
    Ms1000 = 1000,
}

impl ClipboardRestoreDelay {
    pub const OPTIONS: [Self; 4] = [Self::Ms250, Self::Ms500, Self::Ms750, Self::Ms1000];

    pub const fn millis(self) -> u64 {
        self as u64
    }

    pub fn from_millis(value: isize) -> Option<Self> {
        Self::OPTIONS
            .into_iter()
            .find(|delay| delay.millis() as isize == value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OutputPreferences {
    pub append_space: bool,
    pub postprocess: bool,
    pub restore_delay: ClipboardRestoreDelay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputPreferenceError {
    WriteFailed,
}

impl OutputPreferences {
    /// Preserve the original text exactly when the option is disabled.
    pub(crate) fn prepare_text(self, text: String) -> String {
        if self.postprocess {
            crate::text_formatting::format_dictated_text(&text)
        } else {
            text
        }
    }
}

pub trait RawOutputPreferenceStore {
    fn append_space(&self) -> Option<bool>;
    fn postprocess(&self) -> Option<bool>;
    fn set_postprocess(&mut self, value: bool) -> Result<(), OutputPreferenceError>;
    fn restore_delay_ms(&self) -> Option<isize>;
    fn set_restore_delay_ms(&mut self, value: isize) -> Result<(), OutputPreferenceError>;
    fn set_append_space(&mut self, value: bool) -> Result<(), OutputPreferenceError>;
}

pub struct OutputPreferenceRepository<R> {
    raw: R,
}

impl<R: RawOutputPreferenceStore> OutputPreferenceRepository<R> {
    pub fn new(raw: R) -> Self {
        Self { raw }
    }

    pub fn load(&self) -> OutputPreferences {
        OutputPreferences {
            append_space: self.raw.append_space().unwrap_or(false),
            postprocess: self.raw.postprocess().unwrap_or(false),
            restore_delay: self
                .raw
                .restore_delay_ms()
                .and_then(ClipboardRestoreDelay::from_millis)
                .unwrap_or_default(),
        }
    }

    pub fn save_append_space(&mut self, value: bool) -> Result<(), OutputPreferenceError> {
        self.raw.set_append_space(value)
    }
}

pub struct OutputPreferenceController<R> {
    current: OutputPreferences,
    repository: OutputPreferenceRepository<R>,
}

impl<R: RawOutputPreferenceStore> OutputPreferenceController<R> {
    pub fn load(repository: OutputPreferenceRepository<R>) -> Self {
        let current = repository.load();
        Self {
            current,
            repository,
        }
    }

    pub const fn current(&self) -> OutputPreferences {
        self.current
    }

    pub fn set_append_space(&mut self, value: bool) -> Result<(), OutputPreferenceError> {
        self.current.append_space = value;
        self.repository.save_append_space(value)
    }

    pub fn set_postprocess(&mut self, value: bool) -> Result<(), OutputPreferenceError> {
        self.current.postprocess = value;
        self.repository.raw.set_postprocess(value)
    }

    pub fn set_restore_delay(
        &mut self,
        value: ClipboardRestoreDelay,
    ) -> Result<(), OutputPreferenceError> {
        self.current.restore_delay = value;
        self.repository
            .raw
            .set_restore_delay_ms(value.millis() as isize)
    }
}

pub struct SystemOutputPreferenceStore {
    defaults: Retained<NSUserDefaults>,
}

impl SystemOutputPreferenceStore {
    pub fn standard() -> Self {
        Self {
            defaults: NSUserDefaults::standardUserDefaults(),
        }
    }
}

impl RawOutputPreferenceStore for SystemOutputPreferenceStore {
    fn postprocess(&self) -> Option<bool> {
        let key = NSString::from_str(POSTPROCESS_KEY);
        self.defaults.objectForKey(&key)?;
        Some(self.defaults.boolForKey(&key))
    }

    fn set_postprocess(&mut self, value: bool) -> Result<(), OutputPreferenceError> {
        let key = NSString::from_str(POSTPROCESS_KEY);
        self.defaults.setBool_forKey(value, &key);
        self.defaults
            .synchronize()
            .then_some(())
            .ok_or(OutputPreferenceError::WriteFailed)
    }

    fn restore_delay_ms(&self) -> Option<isize> {
        let key = NSString::from_str(RESTORE_DELAY_KEY);
        self.defaults.objectForKey(&key)?;
        Some(self.defaults.integerForKey(&key))
    }

    fn set_restore_delay_ms(&mut self, value: isize) -> Result<(), OutputPreferenceError> {
        let key = NSString::from_str(RESTORE_DELAY_KEY);
        self.defaults.setInteger_forKey(value, &key);
        self.defaults
            .synchronize()
            .then_some(())
            .ok_or(OutputPreferenceError::WriteFailed)
    }

    fn append_space(&self) -> Option<bool> {
        let key = NSString::from_str(APPEND_SPACE_KEY);
        self.defaults.objectForKey(&key)?;
        Some(self.defaults.boolForKey(&key))
    }

    fn set_append_space(&mut self, value: bool) -> Result<(), OutputPreferenceError> {
        let key = NSString::from_str(APPEND_SPACE_KEY);
        self.defaults.setBool_forKey(value, &key);
        self.defaults
            .synchronize()
            .then_some(())
            .ok_or(OutputPreferenceError::WriteFailed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct MemoryRawStore {
        value: Option<bool>,
        postprocess: Option<bool>,
        delay: Option<isize>,
        fail_writes: bool,
    }

    impl RawOutputPreferenceStore for MemoryRawStore {
        fn postprocess(&self) -> Option<bool> {
            self.postprocess
        }
        fn set_postprocess(&mut self, value: bool) -> Result<(), OutputPreferenceError> {
            if self.fail_writes {
                return Err(OutputPreferenceError::WriteFailed);
            }
            self.postprocess = Some(value);
            Ok(())
        }

        fn restore_delay_ms(&self) -> Option<isize> {
            self.delay
        }

        fn set_restore_delay_ms(&mut self, value: isize) -> Result<(), OutputPreferenceError> {
            if self.fail_writes {
                return Err(OutputPreferenceError::WriteFailed);
            }
            self.delay = Some(value);
            Ok(())
        }

        fn append_space(&self) -> Option<bool> {
            self.value
        }

        fn set_append_space(&mut self, value: bool) -> Result<(), OutputPreferenceError> {
            if self.fail_writes {
                Err(OutputPreferenceError::WriteFailed)
            } else {
                self.value = Some(value);
                Ok(())
            }
        }
    }

    #[test]
    fn output_preferences_default_to_no_trailing_space() {
        assert_eq!(
            OutputPreferences::default(),
            OutputPreferences {
                append_space: false,
                postprocess: false,
                restore_delay: ClipboardRestoreDelay::Ms750,
            }
        );
    }

    #[test]
    fn postprocessing_is_opt_in_and_persists_independently() {
        let mut controller = OutputPreferenceController::load(OutputPreferenceRepository::new(
            MemoryRawStore::default(),
        ));
        let source = "По цифрам: 0, 0, 5, 5, 5, 5, 2, 0.";
        assert!(!controller.current().postprocess);
        assert_eq!(controller.current().prepare_text(source.into()), source);
        assert_eq!(controller.set_postprocess(true), Ok(()));
        assert!(controller.repository.load().postprocess);
        assert_eq!(
            controller.current().prepare_text(source.into()),
            "По цифрам: 00555520."
        );
        assert_eq!(
            controller
                .current()
                .prepare_text("Встретимся 1 января 2026 года.".into()),
            "Встретимся 1 января 2026 года."
        );
        assert!(!controller.current().append_space);
        assert_eq!(
            controller.current().restore_delay,
            ClipboardRestoreDelay::Ms750
        );
        assert_eq!(controller.set_postprocess(false), Ok(()));
        assert!(!controller.repository.load().postprocess);
        assert_eq!(controller.current().prepare_text(source.into()), source);
    }

    #[test]
    fn missing_stored_value_falls_back_to_disabled() {
        let repository = OutputPreferenceRepository::new(MemoryRawStore::default());
        assert_eq!(repository.load(), OutputPreferences::default());
    }

    #[test]
    fn controller_updates_memory_before_persisting() {
        let raw = MemoryRawStore {
            value: Some(false),
            fail_writes: true,
            ..MemoryRawStore::default()
        };
        let mut controller = OutputPreferenceController::load(OutputPreferenceRepository::new(raw));

        assert_eq!(
            controller.set_append_space(true),
            Err(OutputPreferenceError::WriteFailed)
        );
        assert!(controller.current().append_space);
    }

    #[test]
    fn enabled_value_round_trips_through_repository() {
        let mut repository = OutputPreferenceRepository::new(MemoryRawStore::default());
        assert_eq!(repository.save_append_space(true), Ok(()));
        assert!(repository.load().append_space);

        assert_eq!(repository.save_append_space(false), Ok(()));
        assert!(!repository.load().append_space);
    }

    #[test]
    fn successful_controller_update_changes_memory_and_saved_value() {
        let mut controller = OutputPreferenceController::load(OutputPreferenceRepository::new(
            MemoryRawStore::default(),
        ));

        assert_eq!(controller.set_append_space(true), Ok(()));
        assert!(controller.current().append_space);
        assert!(controller.repository.load().append_space);
    }
    #[test]
    fn restore_delay_round_trips_all_menu_values_without_changing_other_preference() {
        let raw = MemoryRawStore {
            value: Some(true),
            ..MemoryRawStore::default()
        };
        let mut controller = OutputPreferenceController::load(OutputPreferenceRepository::new(raw));
        for delay in ClipboardRestoreDelay::OPTIONS {
            assert_eq!(controller.set_restore_delay(delay), Ok(()));
            assert_eq!(controller.current().restore_delay, delay);
            assert_eq!(controller.repository.load().restore_delay, delay);
            assert!(controller.repository.load().append_space);
        }
        controller.set_append_space(false).unwrap();
        assert_eq!(
            controller.repository.load().restore_delay,
            ClipboardRestoreDelay::Ms1000
        );
    }

    #[test]
    fn stored_delay_outside_supported_values_uses_750_ms() {
        for delay in [-1, 0, 249, 375, 1001] {
            let raw = MemoryRawStore {
                delay: Some(delay),
                ..MemoryRawStore::default()
            };
            assert_eq!(
                OutputPreferenceRepository::new(raw)
                    .load()
                    .restore_delay
                    .millis(),
                750
            );
        }
    }
}
