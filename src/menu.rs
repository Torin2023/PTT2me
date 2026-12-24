mod about;
mod update_window;

use crate::event_wake::EventNotifier;
use crate::output_preferences::ClipboardRestoreDelay;
use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};

use objc2::MainThreadMarker;
use objc2::{
    define_class, msg_send, rc::Retained, runtime::AnyClass, runtime::AnyObject, sel, DefinedClass,
    MainThreadOnly,
};
use objc2_app_kit::{
    NSColor, NSControlStateValueOff, NSControlStateValueOn, NSImage, NSImageSymbolConfiguration,
    NSMenu, NSMenuDelegate, NSMenuItem, NSStatusBar, NSStatusBarButton, NSStatusItem,
    NSVariableStatusItemLength,
};
use objc2_foundation::{NSObject, NSObjectProtocol, NSString};

use crate::asr::AsrProfile;
use crate::asr_preferences::AsrPreferenceSnapshot;
use crate::diagnostics;
use crate::hotkey::{AssignmentEpoch, HotkeyControl};
use crate::preferences::{HoldThreshold, Preferences, TriggerKey};
use crate::state::{AppStatus, PermissionKind};
use crate::updater::{ArtifactKind, RetryAction, TransferProgress, UpdateFailure, UpdaterState};

const CHECK_FOR_UPDATES_TITLE: &str = "Проверить обновления";
const POSTPROCESS_TITLE: &str = "Форматирование чисел и дат";
const TRAILING_SPACE_TITLE: &str = "Пробел в конце фразы";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolStyle {
    Template,
    HierarchicalRed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuProjection {
    pub title: String,
    pub symbol: &'static str,
    pub pulse: bool,
    pub style: SymbolStyle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpdaterMenuAction {
    CheckForUpdates,
    ShowUpdateWindow,
    DownloadUpdate,
    RetryUpdate,
    OpenDownloadedUpdate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UpdaterMenuProjection {
    information_title: String,
    action_title: String,
    action_visible: bool,
    action_enabled: bool,
    action: Option<UpdaterMenuAction>,
}

impl UpdaterMenuProjection {
    fn shows_check_in_version_menu(&self) -> bool {
        self.action_visible && self.action == Some(UpdaterMenuAction::CheckForUpdates)
    }

    fn shows_action_in_main_menu(&self) -> bool {
        self.action_visible && !self.shows_check_in_version_menu()
    }

    fn hidden() -> Self {
        Self {
            information_title: String::new(),
            action_title: String::new(),
            action_visible: false,
            action_enabled: false,
            action: None,
        }
    }

    fn information(title: String) -> Self {
        Self {
            information_title: title,
            ..Self::hidden()
        }
    }

    fn information_and_action(
        information_title: String,
        action_title: String,
        action: UpdaterMenuAction,
        action_enabled: bool,
    ) -> Self {
        Self {
            information_title,
            action_title,
            action_visible: true,
            action_enabled,
            action: Some(action),
        }
    }

    fn action(title: String, action: UpdaterMenuAction) -> Self {
        Self {
            action_title: title,
            action_visible: true,
            action_enabled: true,
            action: Some(action),
            ..Self::hidden()
        }
    }

    fn from_state(
        state: Option<&UpdaterState>,
        open_enabled: bool,
        last_open_failure: Option<UpdateFailure>,
    ) -> Self {
        let Some(state) = state else {
            return Self::hidden();
        };
        match state {
            UpdaterState::Idle | UpdaterState::Current | UpdaterState::UnpublishedLocal => {
                Self::action(
                    CHECK_FOR_UPDATES_TITLE.to_owned(),
                    UpdaterMenuAction::CheckForUpdates,
                )
            }
            UpdaterState::Checking { .. } => Self::information("Проверка обновлений…".to_owned()),
            UpdaterState::Available { release, artifact } => {
                let kind = match artifact.kind {
                    ArtifactKind::Update => "без модели",
                    ArtifactKind::Full => "полная версия",
                };
                Self::information_and_action(
                    format!(
                        "Версия устарела: доступно обновление {} ({kind})",
                        release.version
                    ),
                    format!("Скачать обновление {}…", release.version),
                    UpdaterMenuAction::DownloadUpdate,
                    true,
                )
            }
            UpdaterState::DivergedLocal { release, .. } => Self::action(
                format!("Скачать обновление {}…", release.version),
                UpdaterMenuAction::DownloadUpdate,
            ),
            UpdaterState::RepairRequired { release, .. } => Self::action(
                format!("Скачать полную версию {}…", release.version),
                UpdaterMenuAction::DownloadUpdate,
            ),
            UpdaterState::Incompatible {
                release,
                required_macos,
                outdated,
            } => Self::information_and_action(
                if *outdated {
                    format!(
                        "Версия устарела: обновление {} требует macOS {required_macos}",
                        release.version
                    )
                } else {
                    String::new()
                },
                CHECK_FOR_UPDATES_TITLE.to_owned(),
                UpdaterMenuAction::CheckForUpdates,
                true,
            ),
            UpdaterState::RecheckingModel { .. } => {
                Self::information("Проверка модели…".to_owned())
            }
            UpdaterState::Downloading { release, .. } => {
                Self::information(format!("Загрузка обновления {}…", release.version))
            }
            UpdaterState::Opening { release, .. } => {
                Self::information(format!("Открытие обновления {}…", release.version))
            }
            UpdaterState::ReadyToInstall { release, .. } => {
                let opening_failed = last_open_failure == Some(UpdateFailure::OpenDmg);
                Self::information_and_action(
                    if opening_failed {
                        diagnostics::update_message(UpdateFailure::OpenDmg).to_owned()
                    } else {
                        format!("Обновление {} загружено", release.version)
                    },
                    if opening_failed {
                        "Повторить открытие DMG и выйти…"
                    } else {
                        "Открыть DMG и выйти…"
                    }
                    .to_owned(),
                    UpdaterMenuAction::OpenDownloadedUpdate,
                    open_enabled,
                )
            }
            UpdaterState::Failed { failure, retry, .. } => {
                let action_title = match retry {
                    RetryAction::ManualCheck => "Повторить проверку",
                    RetryAction::Download => "Повторить загрузку",
                    RetryAction::ModelRecheck => "Повторить",
                };
                Self::information_and_action(
                    diagnostics::update_message(*failure).to_owned(),
                    action_title.to_owned(),
                    UpdaterMenuAction::RetryUpdate,
                    true,
                )
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StatusActionProjection {
    title: &'static str,
    visible: bool,
    enabled: bool,
    kind: Option<StatusActionKind>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatusActionKind {
    Permission(PermissionKind),
    RetryModelPreparation,
    RetryPermissionMigration,
    RetryAsr,
}

impl StatusActionProjection {
    const fn from_status(status: &AppStatus) -> Self {
        match status {
            AppStatus::PermissionBlocked(permission) => Self {
                title: "Открыть настройки…",
                visible: true,
                enabled: true,
                kind: Some(StatusActionKind::Permission(*permission)),
            },
            AppStatus::ModelRepairRequired | AppStatus::ModelPreparationFailed => Self {
                title: "Повторить подготовку модели",
                visible: true,
                enabled: true,
                kind: Some(StatusActionKind::RetryModelPreparation),
            },
            AppStatus::AsrUnavailable => Self {
                title: "Повторить запуск распознавания",
                visible: true,
                enabled: true,
                kind: Some(StatusActionKind::RetryAsr),
            },
            AppStatus::PermissionResetFailed => Self {
                title: "Повторить сброс разрешений",
                visible: true,
                enabled: true,
                kind: Some(StatusActionKind::RetryPermissionMigration),
            },
            _ => Self {
                title: "Открыть настройки…",
                visible: false,
                enabled: false,
                kind: None,
            },
        }
    }
}

impl MenuProjection {
    pub fn from_status(status: &AppStatus) -> Self {
        let (title, symbol, pulse, style) = match status {
            AppStatus::AsrCleanupPending => (
                "● Ожидание остановки распознавания…".into(),
                "hourglass",
                false,
                SymbolStyle::Template,
            ),
            AppStatus::AsrUnavailable => (
                "● Распознавание недоступно".into(),
                "exclamationmark.triangle.fill",
                false,
                SymbolStyle::Template,
            ),
            AppStatus::PreparingModel => (
                "● Подготовка модели…".into(),
                "hourglass",
                false,
                SymbolStyle::Template,
            ),
            AppStatus::ModelRepairRequired => (
                "● Требуется восстановление модели".into(),
                "exclamationmark.triangle.fill",
                false,
                SymbolStyle::HierarchicalRed,
            ),
            AppStatus::ModelPreparationFailed => (
                "● Ошибка подготовки модели".into(),
                "exclamationmark.triangle.fill",
                false,
                SymbolStyle::HierarchicalRed,
            ),
            AppStatus::ResettingPermissions => (
                "● Сброс разрешений…".into(),
                "hourglass",
                false,
                SymbolStyle::Template,
            ),
            AppStatus::PermissionResetFailed => (
                "● Не удалось сбросить разрешения".into(),
                "exclamationmark.triangle.fill",
                false,
                SymbolStyle::HierarchicalRed,
            ),
            AppStatus::PermissionBlocked(permission) => (
                format!("● Нужен доступ: {}", permission_title(*permission)),
                "exclamationmark.triangle.fill",
                false,
                SymbolStyle::HierarchicalRed,
            ),
            AppStatus::Ready => ("● Готово".into(), "mic", false, SymbolStyle::Template),
            AppStatus::Recording => (
                "● Запись…".into(),
                "record.circle.fill",
                false,
                SymbolStyle::HierarchicalRed,
            ),
            AppStatus::Recognizing => (
                "● Распознавание…".into(),
                "waveform",
                true,
                SymbolStyle::Template,
            ),
            AppStatus::Error {
                message,
                recoverable: false,
            } => (
                format!("● Ошибка: {message}"),
                "exclamationmark.triangle.fill",
                false,
                SymbolStyle::HierarchicalRed,
            ),
            AppStatus::Error {
                message,
                recoverable: true,
            } => (
                format!("● Ошибка: {message}"),
                "exclamationmark.circle.fill",
                false,
                SymbolStyle::Template,
            ),
        };

        Self {
            title,
            symbol,
            pulse,
            style,
        }
    }
}

const fn permission_title(permission: PermissionKind) -> &'static str {
    match permission {
        PermissionKind::Accessibility => "универсальный доступ",
        PermissionKind::InputMonitoring => "мониторинг ввода",
        PermissionKind::Microphone => "микрофон",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuEntry {
    Status,
    Version,
    UpdaterAction,
    PermissionSettings,
    Trigger,
    Threshold,
    TrailingSpace,
    Postprocess,
    ClipboardRestoreDelay,
    AsrProfile,
    Separator,
    Quit,
}

pub const MENU_DESCRIPTOR: [MenuEntry; 12] = [
    MenuEntry::Status,
    MenuEntry::Version,
    MenuEntry::UpdaterAction,
    MenuEntry::PermissionSettings,
    MenuEntry::Trigger,
    MenuEntry::Threshold,
    MenuEntry::TrailingSpace,
    MenuEntry::Postprocess,
    MenuEntry::ClipboardRestoreDelay,
    MenuEntry::AsrProfile,
    MenuEntry::Separator,
    MenuEntry::Quit,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuCommand {
    /// Internal assignment-prefix fence, never a menu preference.
    #[doc(hidden)]
    Boundary(u64),
    BeginTriggerAssignment {
        epoch: AssignmentEpoch,
    },
    ResetTrigger,
    SetThreshold(HoldThreshold),
    SetAppendSpace(bool),
    SetPostprocess(bool),
    SetClipboardRestoreDelay(ClipboardRestoreDelay),
    SetAsrProfile(AsrProfile),
}

fn profile_command_for_tag(tag: isize) -> Option<MenuCommand> {
    let index = usize::try_from(tag).ok()?;
    AsrProfile::OPTIONS
        .get(index)
        .copied()
        .map(MenuCommand::SetAsrProfile)
}

#[derive(Debug, PartialEq, Eq)]
struct AsrProfileMenuProjection {
    active_title: String,
    notice_title: String,
    selected: [bool; 2],
}

impl AsrProfileMenuProjection {
    fn from_snapshot(snapshot: AsrPreferenceSnapshot) -> Self {
        Self {
            active_title: format!("Сейчас: {}", snapshot.active.title()),
            notice_title: if snapshot.save_failed {
                "Не удалось сохранить выбор. Выберите профиль ещё раз".to_owned()
            } else if snapshot.active != snapshot.selected {
                format!("После перезапуска PTT2me: {}", snapshot.selected.title())
            } else {
                "Выбор применяется после перезапуска PTT2me".to_owned()
            },
            selected: AsrProfile::OPTIONS.map(|profile| profile == snapshot.selected),
        }
    }
}

fn toggled_postprocess(selected: bool) -> (bool, MenuCommand) {
    let selected = !selected;
    (selected, MenuCommand::SetPostprocess(selected))
}

fn toggled_append_space(selected: bool) -> (bool, MenuCommand) {
    let selected = !selected;
    (selected, MenuCommand::SetAppendSpace(selected))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MenuAction {
    RefreshPermissions,
    Quit,
    OpenPermission(PermissionKind),
    RetryModelPreparation,
    RetryPermissionMigration,
    RetryAsr,
}

#[derive(Clone)]
pub struct MenuReadiness {
    ready: Rc<Cell<bool>>,
}

impl MenuReadiness {
    pub fn new(ready: bool) -> Self {
        Self {
            ready: Rc::new(Cell::new(ready)),
        }
    }

    pub fn set_ready(&self, ready: bool) {
        self.ready.set(ready);
    }

    fn is_ready(&self) -> bool {
        self.ready.get()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PreferenceProjection {
    trigger_title: String,
    threshold_states: [bool; 3],
}

impl From<Preferences> for PreferenceProjection {
    fn from(preferences: Preferences) -> Self {
        Self {
            trigger_title: preferences.trigger.display_name(),
            threshold_states: HoldThreshold::OPTIONS.map(|value| value == preferences.threshold),
        }
    }
}

fn symbol_style(projection: &MenuProjection) -> SymbolStyle {
    projection.style
}

struct MenuTargetIvars {
    publisher: MenuCommandPublisher,
    help_window: RefCell<Option<Retained<objc2_app_kit::NSWindow>>>,
    action_sender: Sender<MenuAction>,
    updater_action_sender: Sender<UpdaterMenuAction>,
    status_action: Cell<Option<StatusActionKind>>,
    updater_action: Cell<Option<UpdaterMenuAction>>,
    updater_window_action: Cell<Option<UpdaterMenuAction>>,
    updater_version_action: Cell<Option<UpdaterMenuAction>>,
    update_window: RefCell<Option<update_window::UpdateWindow>>,
    append_space: Cell<bool>,
    postprocess: Cell<bool>,
}

#[derive(Clone)]
struct MenuCommandPublisher {
    notifier: EventNotifier,
    sender: Sender<MenuCommand>,
    hotkey: HotkeyControl,
    readiness: MenuReadiness,
}

impl MenuCommandPublisher {
    fn new(sender: Sender<MenuCommand>, hotkey: HotkeyControl, readiness: MenuReadiness) -> Self {
        Self {
            notifier: EventNotifier::default(),
            sender,
            hotkey,
            readiness,
        }
    }

    fn send(&self, command: MenuCommand) -> bool {
        match command {
            MenuCommand::BeginTriggerAssignment { .. } | MenuCommand::Boundary(_) => false,
            MenuCommand::ResetTrigger => {
                self.hotkey.set_trigger(TriggerKey::FnGlobe);
                self.notifier.send(&self.sender, command)
            }
            MenuCommand::SetThreshold(threshold) => {
                self.hotkey.set_threshold(threshold);
                self.notifier.send(&self.sender, command)
            }
            MenuCommand::SetAppendSpace(_)
            | MenuCommand::SetPostprocess(_)
            | MenuCommand::SetClipboardRestoreDelay(_)
            | MenuCommand::SetAsrProfile(_) => self.notifier.send(&self.sender, command),
        }
    }

    fn begin_assignment(&self) -> bool {
        if !self.readiness.is_ready() {
            return false;
        }
        let Some(epoch) = self.hotkey.begin_assignment() else {
            return false;
        };
        if self
            .notifier
            .send(&self.sender, MenuCommand::BeginTriggerAssignment { epoch })
        {
            true
        } else {
            self.hotkey.cancel_assignment(epoch);
            false
        }
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and this target is
    // created, retained, invoked, and destroyed exclusively on AppKit's main
    // thread.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PTT2meMenuTarget"]
    #[ivars = MenuTargetIvars]
    struct MenuTarget;

    unsafe impl NSObjectProtocol for MenuTarget {}

    unsafe impl NSMenuDelegate for MenuTarget {
        #[unsafe(method(menuWillOpen:))]
        fn menu_will_open(&self, _menu: &NSMenu) {
            self.ivars().publisher.notifier.send(&self.ivars().action_sender, MenuAction::RefreshPermissions);
        }
    }

    // SAFETY: `quit:` has the Cocoa action signature `(id) -> void` and is
    // invoked by AppKit on the main thread.
    impl MenuTarget {
        #[unsafe(method(openProjectWebsite:))]
        fn open_project_website(&self, _sender: &AnyObject) {
            about::open_link(about::WEBSITE_URL);
        }

        #[unsafe(method(showProjectHelp:))]
        fn show_project_help(&self, _sender: &AnyObject) {
            about::show_help(main_thread_marker(), &self.ivars().help_window);
        }

        #[unsafe(method(quit:))]
        fn quit(&self, _sender: &AnyObject) {
            self.ivars().publisher.notifier.send(&self.ivars().action_sender, MenuAction::Quit);
        }

        #[unsafe(method(performStatusAction:))]
        fn perform_status_action(&self, _sender: &AnyObject) {
            let action = match self.ivars().status_action.get() {
                Some(StatusActionKind::Permission(permission)) => {
                    MenuAction::OpenPermission(permission)
                }
                Some(StatusActionKind::RetryModelPreparation) => {
                    MenuAction::RetryModelPreparation
                }
                Some(StatusActionKind::RetryPermissionMigration) => {
                    MenuAction::RetryPermissionMigration
                }
                Some(StatusActionKind::RetryAsr) => MenuAction::RetryAsr,
                None => return,
            };
            self.ivars().publisher.notifier.send(&self.ivars().action_sender, action);
        }

        #[unsafe(method(performUpdaterAction:))]
        fn perform_updater_action(&self, _sender: &AnyObject) {
            let Some(action) = self.ivars().updater_action.get() else {
                return;
            };
            self.ivars().publisher.notifier.send(&self.ivars().updater_action_sender, action);
        }

        #[unsafe(method(showOrCheckUpdater:))]
        fn show_or_check_updater(&self, _sender: &AnyObject) {
            self.send_update_selection(self.ivars().updater_version_action.get());
        }

        #[unsafe(method(performUpdaterWindowAction:))]
        fn perform_updater_window_action(&self, _sender: &AnyObject) {
            self.send_update_selection(self.ivars().updater_window_action.get());
        }

        #[unsafe(method(closeUpdaterWindow:))]
        fn close_updater_window(&self, _sender: &AnyObject) {
            if let Some(window) = self.ivars().update_window.borrow().as_ref() {
                window.hide();
            }
        }

        #[unsafe(method(assignTrigger:))]
        fn assign_trigger(&self, _sender: &AnyObject) {
            self.ivars().publisher.begin_assignment();
        }

        #[unsafe(method(resetTrigger:))]
        fn reset_trigger(&self, _sender: &AnyObject) {
            self.ivars().publisher.send(MenuCommand::ResetTrigger);
        }

        #[unsafe(method(selectThreshold:))]
        fn select_threshold(&self, sender: &AnyObject) {
            let tag: isize = unsafe { msg_send![sender, tag] };
            let Ok(milliseconds) = u64::try_from(tag) else {
                return;
            };
            let Some(threshold) = HoldThreshold::from_millis(milliseconds) else {
                return;
            };
            self.ivars()
                .publisher
                .send(MenuCommand::SetThreshold(threshold));
        }

        #[unsafe(method(toggleTrailingSpace:))]
        fn toggle_trailing_space(&self, _sender: &AnyObject) {
            let (selected, command) =
                toggled_append_space(self.ivars().append_space.get());
            self.ivars().append_space.set(selected);
            self.ivars().publisher.send(command);
        }

        #[unsafe(method(togglePostprocess:))]
        fn toggle_postprocess(&self, _sender: &AnyObject) {
            let (selected, command) = toggled_postprocess(self.ivars().postprocess.get());
            if self.ivars().publisher.send(command) {
                self.ivars().postprocess.set(selected);
            }
        }

        #[unsafe(method(selectClipboardRestoreDelay:))]
        fn select_clipboard_restore_delay(&self, sender: &AnyObject) {
            let tag: isize = unsafe { msg_send![sender, tag] };
            if let Some(delay) = ClipboardRestoreDelay::from_millis(tag) {
                self.ivars().publisher.send(MenuCommand::SetClipboardRestoreDelay(delay));
            }
        }

        #[unsafe(method(selectAsrProfile:))]
        fn select_asr_profile(&self, sender: &AnyObject) {
            let tag: isize = unsafe { msg_send![sender, tag] };
            if let Some(command) = profile_command_for_tag(tag) {
                self.ivars().publisher.send(command);
            }
        }
    }
);

impl MenuTarget {
    fn show_update_window(&self, mtm: MainThreadMarker) {
        // AppKit presentation can call back into the menu target. Do not keep
        // the cache mutably borrowed across activation or window ordering.
        let window = {
            let mut cached = self.ivars().update_window.borrow_mut();
            cached
                .get_or_insert_with(|| update_window::UpdateWindow::new(mtm, self))
                .window()
        };
        update_window::present_manual_update_window(mtm, &window);
    }

    fn send_update_selection(&self, action: Option<UpdaterMenuAction>) {
        if let Some(action) = action {
            self.ivars()
                .publisher
                .notifier
                .send(&self.ivars().updater_action_sender, action);
        }
    }

    fn new(
        mtm: MainThreadMarker,
        publisher: MenuCommandPublisher,
        action_sender: Sender<MenuAction>,
        updater_action_sender: Sender<UpdaterMenuAction>,
        append_space: bool,
    ) -> Retained<Self> {
        let this = mtm.alloc().set_ivars(MenuTargetIvars {
            publisher,
            help_window: RefCell::new(None),
            action_sender,
            updater_action_sender,
            status_action: Cell::new(None),
            updater_action: Cell::new(None),
            updater_window_action: Cell::new(None),
            updater_version_action: Cell::new(None),
            update_window: RefCell::new(None),
            append_space: Cell::new(append_space),
            postprocess: Cell::new(false),
        });
        unsafe { msg_send![super(this), init] }
    }
}

#[derive(Default)]
struct StatusLine {
    dictation: String,
    update: String,
}

impl StatusLine {
    fn title(&self) -> String {
        if self.update.is_empty() {
            self.dictation.clone()
        } else {
            format!("{} · {}", self.dictation, self.update)
        }
    }
}

/// Owns the permanent status menu and projects application and preference state
/// onto its retained rows without rebuilding it.
pub struct MenuBar {
    _status_bar: Retained<NSStatusBar>,
    _status_item: Retained<NSStatusItem>,
    _menu: Retained<NSMenu>,
    status_row: Retained<NSMenuItem>,
    status_line: RefCell<StatusLine>,
    status_action_row: Retained<NSMenuItem>,
    updater_action_row: Retained<NSMenuItem>,
    updater_check_row: Retained<NSMenuItem>,
    current_trigger_row: Retained<NSMenuItem>,
    threshold_rows: [Retained<NSMenuItem>; 3],
    trailing_space_row: Retained<NSMenuItem>,
    postprocess_row: Retained<NSMenuItem>,
    restore_delay_rows: [Retained<NSMenuItem>; ClipboardRestoreDelay::OPTIONS.len()],
    asr_profile_rows: [Retained<NSMenuItem>; 2],
    asr_profile_active_row: Retained<NSMenuItem>,
    asr_profile_notice_row: Retained<NSMenuItem>,
    button: Retained<NSStatusBarButton>,
    _target: Retained<MenuTarget>,
    action_receiver: Receiver<MenuAction>,
    updater_action_receiver: Receiver<UpdaterMenuAction>,
    pulse_active: bool,
}

impl MenuBar {
    /// Creates the status item and its immutable menu.
    ///
    /// # Panics
    ///
    /// Panics when called outside the AppKit main thread or if AppKit does not
    /// provide a button for its newly-created status item.
    pub fn new(
        preferences: Preferences,
        append_space: bool,
        sender: Sender<MenuCommand>,
        hotkey: HotkeyControl,
        readiness: MenuReadiness,
    ) -> Self {
        Self::new_notified(
            preferences,
            append_space,
            sender,
            hotkey,
            readiness,
            EventNotifier::default(),
        )
    }

    pub(crate) fn new_notified(
        preferences: Preferences,
        append_space: bool,
        sender: Sender<MenuCommand>,
        hotkey: HotkeyControl,
        readiness: MenuReadiness,
        notifier: EventNotifier,
    ) -> Self {
        let mtm = main_thread_marker();
        let (action_sender, action_receiver) = mpsc::channel();
        let (updater_action_sender, updater_action_receiver) = mpsc::channel();
        let mut publisher = MenuCommandPublisher::new(sender, hotkey, readiness);
        publisher.notifier = notifier;
        let target = MenuTarget::new(
            mtm,
            publisher,
            action_sender,
            updater_action_sender,
            append_space,
        );
        let menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str("PTT2me"));
        menu.setAutoenablesItems(false);
        menu.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(&*target)));

        let mut status_row = None;
        let mut status_action_row = None;
        let mut updater_action_row = None;
        let mut updater_check_row = None;
        let mut current_trigger_row = None;
        let mut threshold_rows = Vec::with_capacity(HoldThreshold::OPTIONS.len());
        let mut trailing_space_row = None;
        let mut postprocess_row = None;
        let mut restore_delay_rows = Vec::with_capacity(ClipboardRestoreDelay::OPTIONS.len());
        let mut asr_profile_rows = Vec::with_capacity(AsrProfile::OPTIONS.len());
        let mut asr_profile_active_row = None;
        let mut asr_profile_notice_row = None;
        for entry in MENU_DESCRIPTOR {
            match entry {
                MenuEntry::Status => {
                    let item = menu_item(mtm, "● Подготовка модели…", None);
                    item.setEnabled(false);
                    menu.addItem(&item);
                    status_row = Some(item);
                }
                MenuEntry::Version => {
                    let (version, check) = about::version_item(mtm, &target);
                    menu.addItem(&version);
                    updater_check_row = Some(check);
                }
                MenuEntry::UpdaterAction => {
                    let item = menu_item(mtm, "", Some(sel!(performUpdaterAction:)));
                    unsafe {
                        item.setTarget(Some(&target));
                        item.setEnabled(false);
                        item.setHidden(true);
                    }
                    menu.addItem(&item);
                    updater_action_row = Some(item);
                }
                MenuEntry::PermissionSettings => {
                    let item =
                        menu_item(mtm, "Открыть настройки…", Some(sel!(performStatusAction:)));
                    unsafe {
                        item.setTarget(Some(&target));
                        item.setEnabled(false);
                        item.setHidden(true);
                    }
                    menu.addItem(&item);
                    status_action_row = Some(item);
                }
                MenuEntry::Trigger => {
                    let parent = menu_item(mtm, "Клавиша активации", None);
                    let submenu = NSMenu::initWithTitle(
                        mtm.alloc(),
                        &NSString::from_str("Клавиша активации"),
                    );
                    submenu.setAutoenablesItems(false);

                    let current = menu_item(mtm, "", None);
                    current.setEnabled(false);
                    submenu.addItem(&current);

                    let assign = menu_item(mtm, "Назначить…", Some(sel!(assignTrigger:)));
                    unsafe {
                        assign.setTarget(Some(&target));
                        assign.setEnabled(true);
                    }
                    submenu.addItem(&assign);

                    let reset = menu_item(mtm, "Сбросить на Fn / Globe", Some(sel!(resetTrigger:)));
                    unsafe {
                        reset.setTarget(Some(&target));
                        reset.setEnabled(true);
                    }
                    submenu.addItem(&reset);

                    parent.setSubmenu(Some(&submenu));
                    menu.addItem(&parent);
                    current_trigger_row = Some(current);
                }
                MenuEntry::Threshold => {
                    let parent = menu_item(mtm, "Порог удержания", None);
                    let submenu =
                        NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str("Порог удержания"));
                    submenu.setAutoenablesItems(false);

                    for threshold in HoldThreshold::OPTIONS {
                        let item = menu_item(
                            mtm,
                            &format!("{} мс", threshold.millis()),
                            Some(sel!(selectThreshold:)),
                        );
                        unsafe {
                            item.setTarget(Some(&target));
                            item.setTag(threshold.millis() as isize);
                            item.setEnabled(true);
                        }
                        submenu.addItem(&item);
                        threshold_rows.push(item);
                    }

                    parent.setSubmenu(Some(&submenu));
                    menu.addItem(&parent);
                }
                MenuEntry::TrailingSpace => {
                    let item =
                        menu_item(mtm, TRAILING_SPACE_TITLE, Some(sel!(toggleTrailingSpace:)));
                    unsafe {
                        item.setTarget(Some(&target));
                        item.setEnabled(true);
                    }
                    menu.addItem(&item);
                    trailing_space_row = Some(item);
                }
                MenuEntry::Postprocess => {
                    let item = menu_item(mtm, POSTPROCESS_TITLE, Some(sel!(togglePostprocess:)));
                    unsafe {
                        item.setTarget(Some(&target));
                        item.setEnabled(true);
                    }
                    menu.addItem(&item);
                    postprocess_row = Some(item);
                }
                MenuEntry::ClipboardRestoreDelay => {
                    let title = "Восстановление буфера";
                    let parent = menu_item(mtm, title, None);
                    let submenu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str(title));
                    submenu.setAutoenablesItems(false);
                    let hint = menu_item(mtm, "Если вставку не удалось подтвердить", None);
                    hint.setEnabled(false);
                    submenu.addItem(&hint);
                    for delay in ClipboardRestoreDelay::OPTIONS {
                        let item = menu_item(
                            mtm,
                            &format!("{} мс", delay.millis()),
                            Some(sel!(selectClipboardRestoreDelay:)),
                        );
                        unsafe {
                            item.setTarget(Some(&target));
                            item.setTag(delay.millis() as isize);
                            item.setEnabled(true);
                        }
                        submenu.addItem(&item);
                        restore_delay_rows.push(item);
                    }
                    parent.setSubmenu(Some(&submenu));
                    menu.addItem(&parent);
                }
                MenuEntry::AsrProfile => {
                    let parent = menu_item(mtm, "Распознавание", None);
                    let submenu =
                        NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str("Распознавание"));
                    submenu.setAutoenablesItems(false);
                    let active = menu_item(mtm, "", None);
                    active.setEnabled(false);
                    submenu.addItem(&active);
                    asr_profile_active_row = Some(active);
                    for (index, profile) in AsrProfile::OPTIONS.into_iter().enumerate() {
                        let title = match profile {
                            AsrProfile::Balanced => profile.title(),
                            AsrProfile::Fast => "Быстрый (выше нагрузка)",
                        };
                        let item = menu_item(mtm, title, Some(sel!(selectAsrProfile:)));
                        unsafe {
                            item.setTarget(Some(&target));
                            item.setTag(index as isize);
                            item.setEnabled(true);
                        }
                        submenu.addItem(&item);
                        asr_profile_rows.push(item);
                    }
                    let notice = menu_item(mtm, "", None);
                    notice.setEnabled(false);
                    submenu.addItem(&notice);
                    asr_profile_notice_row = Some(notice);
                    parent.setSubmenu(Some(&submenu));
                    menu.addItem(&parent);
                }
                MenuEntry::Separator => menu.addItem(&NSMenuItem::separatorItem(mtm)),
                MenuEntry::Quit => {
                    let item = menu_item(mtm, "Выйти", Some(sel!(quit:)));
                    unsafe {
                        item.setTarget(Some(&target));
                        item.setEnabled(true);
                    }
                    menu.addItem(&item);
                }
            }
        }

        let status_bar = NSStatusBar::systemStatusBar();
        let status_item = status_bar.statusItemWithLength(NSVariableStatusItemLength);
        let button = status_item
            .button(mtm)
            .expect("AppKit must provide a status item button");
        button.setTitle(&NSString::from_str(""));
        status_item.setMenu(Some(&menu));

        let mut menu_bar = Self {
            _status_bar: status_bar,
            _status_item: status_item,
            _menu: menu,
            status_row: status_row.expect("menu descriptor must contain the status row"),
            status_line: RefCell::new(StatusLine::default()),
            status_action_row: status_action_row
                .expect("menu descriptor must contain the status action row"),
            updater_action_row: updater_action_row
                .expect("menu descriptor must contain the updater action row"),
            updater_check_row: updater_check_row
                .expect("version submenu must contain the update check row"),
            current_trigger_row: current_trigger_row
                .expect("menu descriptor must contain the current trigger row"),
            threshold_rows: threshold_rows
                .try_into()
                .unwrap_or_else(|_| panic!("menu descriptor must contain three threshold rows")),
            trailing_space_row: trailing_space_row
                .expect("menu descriptor must contain the trailing-space row"),
            postprocess_row: postprocess_row.expect("menu descriptor must contain postprocess row"),
            restore_delay_rows: restore_delay_rows.try_into().unwrap_or_else(|_| {
                panic!("menu descriptor must contain four clipboard delay rows")
            }),
            asr_profile_rows: asr_profile_rows
                .try_into()
                .unwrap_or_else(|_| panic!("menu descriptor must contain two ASR profile rows")),
            asr_profile_active_row: asr_profile_active_row
                .expect("menu descriptor must contain the active ASR profile row"),
            asr_profile_notice_row: asr_profile_notice_row
                .expect("menu descriptor must contain the ASR profile notice row"),
            button,
            _target: target,
            action_receiver,
            updater_action_receiver,
            pulse_active: false,
        };
        menu_bar.render(&AppStatus::PreparingModel);
        menu_bar.render_updater(None, false, None, None);
        menu_bar.render_preferences(preferences);
        menu_bar.render_append_space(append_space);
        menu_bar.render_postprocess(false);
        menu_bar.render_clipboard_restore_delay(ClipboardRestoreDelay::default());
        menu_bar.render_asr_profile(AsrPreferenceSnapshot::default());
        menu_bar
    }

    /// Updates only the already-created status row and status-item button.
    ///
    /// The menu descriptor is consumed only by [`Self::new`], so state changes
    /// cannot add, remove, or rebuild menu entries.
    pub fn render(&mut self, status: &AppStatus) {
        let _mtm = main_thread_marker();

        let projection = MenuProjection::from_status(status);
        let status_action = StatusActionProjection::from_status(status);
        self.status_line
            .get_mut()
            .dictation
            .clone_from(&projection.title);
        self.refresh_status_line();
        self.status_action_row
            .setTitle(&NSString::from_str(status_action.title));
        self.status_action_row.setHidden(!status_action.visible);
        self.status_action_row.setEnabled(status_action.enabled);
        self._target.ivars().status_action.set(status_action.kind);

        if let Some(image) = system_symbol(&projection) {
            self.button.setImage(Some(&image));
        }

        if self.pulse_active != projection.pulse {
            set_recognition_pulse(&self.button, projection.pulse);
            self.pulse_active = projection.pulse;
        }
    }

    pub fn render_assignment(&mut self) {
        let _mtm = main_thread_marker();
        self.status_line.get_mut().dictation = "● Нажмите клавишу…".into();
        self.refresh_status_line();
    }

    fn refresh_status_line(&self) {
        let title = self.status_line.borrow().title();
        self.status_row.setTitle(&NSString::from_str(&title));
    }

    pub(crate) fn render_updater(
        &self,
        state: Option<&UpdaterState>,
        open_enabled: bool,
        last_open_failure: Option<UpdateFailure>,
        transfer: Option<TransferProgress>,
    ) {
        let mut projection =
            UpdaterMenuProjection::from_state(state, open_enabled, last_open_failure);
        if let Some(UpdaterState::Downloading { release, .. }) = state {
            projection.information_title = match transfer.unwrap_or(TransferProgress::Percent(0)) {
                TransferProgress::Percent(p) => {
                    format!("Загрузка обновления {}: {p}%", release.version)
                }
                TransferProgress::Verifying => "Проверка файла обновления…".into(),
            };
        }
        let show_main_action = projection.shows_action_in_main_menu();
        let show_version_check = projection.shows_check_in_version_menu();
        self.status_line.borrow_mut().update = projection.information_title;
        self.refresh_status_line();
        self.updater_action_row
            .setTitle(&NSString::from_str(&projection.action_title));
        self.updater_action_row.setHidden(!show_main_action);
        self.updater_action_row
            .setEnabled(show_main_action && projection.action_enabled);
        self.updater_check_row.setHidden(state.is_none());
        self.updater_check_row.setEnabled(state.is_some());
        self.updater_check_row
            .setTitle(&NSString::from_str(if show_version_check {
                CHECK_FOR_UPDATES_TITLE
            } else {
                "Окно обновления…"
            }));
        self._target
            .ivars()
            .updater_version_action
            .set(state.map(|_| {
                if show_version_check {
                    UpdaterMenuAction::CheckForUpdates
                } else {
                    UpdaterMenuAction::ShowUpdateWindow
                }
            }));
        self._target.ivars().updater_action.set(projection.action);
        if let Some(window) = self._target.ivars().update_window.borrow().as_ref() {
            let view = update_window::UpdateView::from_state(
                state,
                open_enabled,
                last_open_failure,
                transfer,
            );
            self._target
                .ivars()
                .updater_window_action
                .set(view.action());
            window.render(&view);
        }
    }

    pub(crate) fn show_update_window(&self) {
        self._target.show_update_window(main_thread_marker());
    }

    pub fn render_preferences(&mut self, preferences: Preferences) {
        let _mtm = main_thread_marker();
        let projection = PreferenceProjection::from(preferences);
        self.current_trigger_row
            .setTitle(&NSString::from_str(&format!(
                "Текущая: {}",
                projection.trigger_title
            )));
        for (row, selected) in self.threshold_rows.iter().zip(projection.threshold_states) {
            row.setState(if selected {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
        }
    }

    pub fn render_append_space(&self, append_space: bool) {
        self._target.ivars().append_space.set(append_space);
        self.trailing_space_row.setState(if append_space {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
    }

    pub(crate) fn render_postprocess(&self, enabled: bool) {
        self._target.ivars().postprocess.set(enabled);
        self.postprocess_row.setState(if enabled {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
    }

    pub(crate) fn render_clipboard_restore_delay(&self, delay: ClipboardRestoreDelay) {
        for (row, option) in self
            .restore_delay_rows
            .iter()
            .zip(ClipboardRestoreDelay::OPTIONS)
        {
            row.setState(if option == delay {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
        }
    }

    pub(crate) fn render_asr_profile(&self, snapshot: AsrPreferenceSnapshot) {
        let projection = AsrProfileMenuProjection::from_snapshot(snapshot);
        self.asr_profile_active_row
            .setTitle(&NSString::from_str(&projection.active_title));
        self.asr_profile_notice_row
            .setTitle(&NSString::from_str(&projection.notice_title));
        for (row, selected) in self.asr_profile_rows.iter().zip(projection.selected) {
            row.setState(if selected {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
        }
    }

    pub(crate) fn take_action(&self) -> Option<MenuAction> {
        self.action_receiver.try_recv().ok()
    }

    pub(crate) fn take_updater_action(&self) -> Option<UpdaterMenuAction> {
        self.updater_action_receiver.try_recv().ok()
    }
}

/// Checks the live AppKit submenu without opening windows or external links.
#[cfg(feature = "test-support")]
pub fn check_about_submenu_on_main_thread() {
    let mtm = main_thread_marker();
    let (command_tx, commands) = mpsc::channel();
    let (action_tx, _actions) = mpsc::channel();
    let (updater_tx, updater) = mpsc::channel();
    let target = MenuTarget::new(
        mtm,
        MenuCommandPublisher::new(
            command_tx,
            HotkeyControl::new(Preferences::default()),
            MenuReadiness::new(false),
        ),
        action_tx,
        updater_tx,
        false,
    );
    let (version, check) = about::version_item(mtm, &target);
    assert_eq!(
        version.title().to_string(),
        concat!("PTT2me ", env!("CARGO_PKG_VERSION"))
    );
    assert!(version.isEnabled());
    let submenu = version.submenu().expect("version must open a submenu");
    assert_eq!(submenu.numberOfItems(), 3);
    assert_eq!(
        &*submenu.itemAtIndex(2).unwrap() as *const _,
        &*check as *const _
    );
    assert_eq!(check.title().to_string(), CHECK_FOR_UPDATES_TITLE);
    assert_eq!(check.action(), Some(sel!(showOrCheckUpdater:)));
    assert!(check.target().is_some());
    assert!(check.isHidden());
    assert!(!check.isEnabled());
    for (index, (title, action)) in [
        ("Сайт PTT2me", sel!(openProjectWebsite:)),
        ("Справка…", sel!(showProjectHelp:)),
    ]
    .into_iter()
    .enumerate()
    {
        let item = submenu.itemAtIndex(index as isize).unwrap();
        assert_eq!(item.title().to_string(), title);
        assert_eq!(item.action(), Some(action));
        assert!(item.isEnabled());
        assert!(item.target().is_some());
    }

    // Verify the real menu item selector and two transitions without showing a menu.
    let postprocess = menu_item(mtm, POSTPROCESS_TITLE, Some(sel!(togglePostprocess:)));
    unsafe {
        postprocess.setTarget(Some(&target));
        postprocess.setEnabled(true);
    }
    assert_eq!(postprocess.title().to_string(), POSTPROCESS_TITLE);
    assert_eq!(postprocess.action(), Some(sel!(togglePostprocess:)));
    assert!(!target.ivars().postprocess.get());
    unsafe {
        let _: () = msg_send![&*target, togglePostprocess: &*postprocess];
    }
    assert_eq!(commands.try_recv(), Ok(MenuCommand::SetPostprocess(true)));
    assert!(target.ivars().postprocess.get());
    unsafe {
        let _: () = msg_send![&*target, togglePostprocess: &*postprocess];
    }
    assert_eq!(commands.try_recv(), Ok(MenuCommand::SetPostprocess(false)));
    assert!(!target.ivars().postprocess.get());

    // Exercise the actual AppKit button target without stealing the foreground.
    objc2_app_kit::NSApplication::sharedApplication(mtm);
    target
        .ivars()
        .updater_window_action
        .set(Some(UpdaterMenuAction::DownloadUpdate));
    let window = update_window::UpdateWindow::new(mtm, &target);
    window.verify_fixture();
    assert_eq!(updater.try_recv(), Ok(UpdaterMenuAction::DownloadUpdate));
    assert!(updater.try_recv().is_err());
}

/// Native WindowServer regression fixture; the cover window belongs to a
/// separate test process, never to the user's running PTT2me instance.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn check_update_window_foreground_on_main_thread(cover_id: u32) {
    use core_graphics::window::{
        create_window_list, kCGNullWindowID, kCGWindowListOptionOnScreenOnly,
    };
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy, NSWindowCollectionBehavior};
    use objc2_foundation::{NSDate, NSRunLoop};
    use std::time::{Duration, Instant};

    fn onscreen_ids() -> Vec<u32> {
        // CGWindowListCreate returns opaque CGWindowID values, not window
        // contents or names. OnScreenOnly is ordered front-to-back.
        create_window_list(kCGWindowListOptionOnScreenOnly, kCGNullWindowID)
            .expect("a real WindowServer session is required")
            .get_all_values()
            .into_iter()
            .map(|id| id as usize as u32)
            .collect()
    }

    fn eventually(mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if condition() {
                return;
            }
            NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.02));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            condition(),
            "the expected WindowServer order was not observed"
        );
    }

    let mtm = main_thread_marker();
    let app = NSApplication::sharedApplication(mtm);
    assert!(
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory)
            || app.activationPolicy() == NSApplicationActivationPolicy::Accessory
    );
    app.finishLaunching();
    let (command_tx, _commands) = mpsc::channel();
    let (action_tx, _actions) = mpsc::channel();
    let (updater_tx, updater) = mpsc::channel();
    let target = MenuTarget::new(
        mtm,
        MenuCommandPublisher::new(
            command_tx,
            HotkeyControl::new(Preferences::default()),
            MenuReadiness::new(false),
        ),
        action_tx,
        updater_tx,
        false,
    );
    let (_version, check) = about::version_item(mtm, &target);
    let window = {
        let mut cache = target.ivars().update_window.borrow_mut();
        let window = cache.get_or_insert_with(|| update_window::UpdateWindow::new(mtm, &target));
        window.render(&update_window::UpdateView::from_state(
            Some(&UpdaterState::Current),
            true,
            None,
            None,
        ));
        window.window()
    };
    assert!(!window.isVisible(), "background rendering must stay hidden");
    assert_eq!(window.level(), 0, "update window must not be always on top");
    assert!(window
        .collectionBehavior()
        .contains(NSWindowCollectionBehavior::MoveToActiveSpace));
    eventually(|| onscreen_ids().contains(&cover_id));

    // The real version submenu selector queues a manual action. Exercise the
    // same target presentation function used by Runtime::drain_updater_actions.
    for action in [
        UpdaterMenuAction::CheckForUpdates,
        UpdaterMenuAction::ShowUpdateWindow,
    ] {
        target.ivars().updater_version_action.set(Some(action));
        unsafe {
            let _: () = msg_send![&*target, showOrCheckUpdater: &*check];
        }
        assert_eq!(updater.try_recv(), Ok(action));
        target.show_update_window(mtm);
        let update_id = u32::try_from(window.windowNumber()).expect("update window ID");
        eventually(|| {
            let windows = onscreen_ids();
            match (
                windows.iter().position(|&id| id == update_id),
                windows.iter().position(|&id| id == cover_id),
            ) {
                (Some(update), Some(cover)) => update < cover && window.isVisible(),
                _ => false,
            }
        });
        // Progress refresh after closure should not reopen the cached window.
        {
            let cached = target.ivars().update_window.borrow();
            let update = cached.as_ref().expect("same cached update window");
            update.hide();
            update.render(&update_window::UpdateView::from_state(
                Some(&UpdaterState::Current),
                true,
                None,
                None,
            ));
        }
        assert!(
            !window.isVisible(),
            "progress refresh reopened a closed window"
        );
    }
    assert!(updater.try_recv().is_err());
    println!(
        "PASS: manual check and reopen above external normal window; background remains hidden"
    );
}

fn main_thread_marker() -> MainThreadMarker {
    assert_eq!(
        unsafe { libc::pthread_main_np() },
        1,
        "MenuBar must be used on the main thread"
    );
    // SAFETY: `pthread_main_np` just proved that this is the process main
    // thread. objc2-foundation's safe constructor requires its optional
    // `NSThread` feature, which this minimal application does not otherwise
    // need.
    unsafe { MainThreadMarker::new_unchecked() }
}

fn menu_item(
    mtm: MainThreadMarker,
    title: &str,
    action: Option<objc2::runtime::Sel>,
) -> Retained<NSMenuItem> {
    unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str(title),
            action,
            &NSString::from_str(""),
        )
    }
}

fn system_symbol(projection: &MenuProjection) -> Option<Retained<NSImage>> {
    let name = NSString::from_str(projection.symbol);
    let description = NSString::from_str(&projection.title);
    let image =
        NSImage::imageWithSystemSymbolName_accessibilityDescription(&name, Some(&description))?;

    match symbol_style(projection) {
        SymbolStyle::Template => {
            image.setTemplate(true);
            Some(image)
        }
        SymbolStyle::HierarchicalRed => {
            let configuration = NSImageSymbolConfiguration::configurationWithHierarchicalColor(
                &NSColor::systemRedColor(),
            );
            let image = image
                .imageWithSymbolConfiguration(&configuration)
                .unwrap_or(image);
            image.setTemplate(false);
            Some(image)
        }
    }
}

fn set_recognition_pulse(button: &NSStatusBarButton, enabled: bool) {
    let key = NSString::from_str("ptt2me-recognition-pulse");
    button.setWantsLayer(true);

    let layer: *mut AnyObject = unsafe { msg_send![button, layer] };
    let Some(layer) = NonNull::new(layer) else {
        return;
    };

    if !enabled {
        unsafe {
            let _: () = msg_send![layer.as_ref(), removeAnimationForKey: &*key];
            button.setAlphaValue(1.0);
        }
        return;
    }

    let Some(animation_class) = AnyClass::get(c"CABasicAnimation") else {
        return;
    };
    let Some(number_class) = AnyClass::get(c"NSNumber") else {
        return;
    };

    let key_path = NSString::from_str("opacity");
    let animation: Retained<AnyObject> =
        unsafe { msg_send![animation_class, animationWithKeyPath: &*key_path] };
    let from_value: Retained<AnyObject> =
        unsafe { msg_send![number_class, numberWithDouble: 1.0f64] };
    let to_value: Retained<AnyObject> =
        unsafe { msg_send![number_class, numberWithDouble: 0.35f64] };

    unsafe {
        let _: () = msg_send![&*animation, setFromValue: &*from_value];
        let _: () = msg_send![&*animation, setToValue: &*to_value];
        let _: () = msg_send![&*animation, setDuration: 0.7f64];
        let _: () = msg_send![&*animation, setAutoreverses: true];
        let _: () = msg_send![&*animation, setRepeatCount: f32::INFINITY];
        let _: () = msg_send![layer.as_ref(), addAnimation: &*animation, forKey: &*key];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use crate::hotkey::{HotkeyControl, HotkeySignal, KeyboardObservation, ObservationKind};
    use crate::preferences::{HoldThreshold, Preferences, TriggerKey};
    use crate::state::PermissionKind;
    use crate::update_manifest::{
        ArtifactDescriptor, MacOsVersion, RequiredModel, VerifiedRelease,
    };
    use crate::updater::{
        ArtifactKind, CheckReason, OfferDisposition, OperationId, RetryAction, SelectedArtifact,
        UpdateFailure, UpdaterState,
    };

    #[test]
    fn update_window_selects_only_actions_that_match_the_current_stage() {
        use crate::menu::update_window::UpdateView;
        use crate::updater::TransferProgress;
        let release = updater_release();
        let artifact = selected(ArtifactKind::Update, &release);
        let offer = UpdaterState::Available {
            release: release.clone(),
            artifact: artifact.clone(),
        };
        let render =
            |state, open, progress| UpdateView::from_state(Some(state), open, None, progress);
        assert_eq!(
            render(&offer, true, None).action(),
            Some(UpdaterMenuAction::DownloadUpdate)
        );
        let busy = UpdaterState::Downloading {
            release: release.clone(),
            artifact: artifact.clone(),
            disposition: OfferDisposition::Available,
            operation_id: OperationId(42),
        };
        assert_eq!(
            render(&busy, true, Some(TransferProgress::Percent(42))).action(),
            None
        );
        assert_eq!(
            render(&busy, true, Some(TransferProgress::Verifying)).action(),
            None
        );
        let ready = UpdaterState::ReadyToInstall {
            release: release.clone(),
            artifact,
            disposition: OfferDisposition::Available,
            path: "update.dmg".into(),
        };
        assert_eq!(render(&ready, false, None).action(), None);
        assert_eq!(
            render(&ready, true, None).action(),
            Some(UpdaterMenuAction::OpenDownloadedUpdate)
        );
        let incompatible = UpdaterState::Incompatible {
            release,
            required_macos: MacOsVersion::parse("99.0").unwrap(),
            outdated: true,
        };
        assert_eq!(render(&incompatible, true, None).action(), None);
        assert_eq!(render(&UpdaterState::Current, true, None).action(), None);
    }

    fn updater_release() -> Box<VerifiedRelease> {
        Box::new(VerifiedRelease {
            version: semver::Version::parse("1.0.6").unwrap(),
            build: 202608011200,
            source_commit: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            minimum_macos: MacOsVersion::parse("13.0").unwrap(),
            required_model: RequiredModel {
                id: "gigaam-v4-rnnt-v1".to_owned(),
                manifest_sha256:
                    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                        .to_owned(),
            },
            fresh_install: ArtifactDescriptor {
                url: "https://github.com/Torin2023/PTT2me/releases/download/v1.0.6/PTT2me-1.0.6-full-macos-arm64.dmg".to_owned(),
                sha256: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                    .to_owned(),
                size: 200,
            },
            application_update: ArtifactDescriptor {
                url: "https://github.com/Torin2023/PTT2me/releases/download/v1.0.6/PTT2me-1.0.6-update-macos-arm64.dmg".to_owned(),
                sha256: "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"
                    .to_owned(),
                size: 20,
            },
            published_at: "2026-08-01T12:00:00Z".to_owned(),
        })
    }

    fn selected(kind: ArtifactKind, release: &VerifiedRelease) -> SelectedArtifact {
        SelectedArtifact {
            kind,
            descriptor: match kind {
                ArtifactKind::Full => release.fresh_install.clone(),
                ArtifactKind::Update => release.application_update.clone(),
            },
        }
    }

    #[test]
    fn command_publisher_wakes_for_preferences_and_assignment() {
        use core_foundation::runloop::CFRunLoop;
        use std::cell::RefCell;
        use std::time::Duration;
        let source = crate::event_wake::EventSource::new(CFRunLoop::get_current());
        let (sender, receiver) = mpsc::channel();
        let mut publisher = MenuCommandPublisher::new(
            sender,
            HotkeyControl::new(Preferences::default()),
            MenuReadiness::new(true),
        );
        publisher.notifier = source.notifier();
        let commands = Rc::new(RefCell::new(Vec::new()));
        let seen = commands.clone();
        source.set_handler(move || {
            while let Ok(command) = receiver.try_recv() {
                seen.borrow_mut().push(command);
            }
        });
        source.attach();
        CFRunLoop::run_in_mode(
            unsafe { core_foundation::runloop::kCFRunLoopDefaultMode },
            Duration::ZERO,
            true,
        );
        assert!(publisher.send(MenuCommand::ResetTrigger));
        assert!(publisher.send(MenuCommand::SetThreshold(HoldThreshold::MS_750)));
        assert!(publisher.send(MenuCommand::SetAppendSpace(true)));
        assert!(publisher.begin_assignment());
        crate::event_wake::tests::pump_until(|| commands.borrow().len() == 4);
        assert!(matches!(
            commands.borrow()[3],
            MenuCommand::BeginTriggerAssignment { .. }
        ));
    }

    #[test]
    fn ready_recording_and_recognition_have_exact_presentations() {
        assert_eq!(
            MenuProjection::from_status(&AppStatus::Ready),
            MenuProjection {
                title: "● Готово".into(),
                symbol: "mic",
                pulse: false,
                style: SymbolStyle::Template,
            }
        );
        assert_eq!(
            MenuProjection::from_status(&AppStatus::Recording),
            MenuProjection {
                title: "● Запись…".into(),
                symbol: "record.circle.fill",
                pulse: false,
                style: SymbolStyle::HierarchicalRed,
            }
        );
        assert_eq!(
            MenuProjection::from_status(&AppStatus::Recognizing),
            MenuProjection {
                title: "● Распознавание…".into(),
                symbol: "waveform",
                pulse: true,
                style: SymbolStyle::Template,
            }
        );
    }

    #[test]
    fn merged_status_line_preserves_independent_dictation_and_update_statuses() {
        let mut status = StatusLine {
            dictation: MenuProjection::from_status(&AppStatus::Ready).title,
            update: UpdaterMenuProjection::from_state(Some(&UpdaterState::Idle), true, None)
                .information_title,
        };
        assert_eq!(status.title(), "● Готово");
        status.update = UpdaterMenuProjection::from_state(Some(&UpdaterState::Current), true, None)
            .information_title;
        assert_eq!(status.title(), "● Готово");
        let release = updater_release();
        status.update = UpdaterMenuProjection::from_state(
            Some(&UpdaterState::Available {
                artifact: selected(ArtifactKind::Update, &release),
                release,
            }),
            true,
            None,
        )
        .information_title;
        assert_eq!(
            status.title(),
            "● Готово · Версия устарела: доступно обновление 1.0.6 (без модели)"
        );
        status.dictation = MenuProjection::from_status(&AppStatus::Recording).title;
        assert!(status.title().starts_with("● Запись… · Версия устарела:"));
        status.update = diagnostics::update_message(UpdateFailure::Network).into();
        assert_eq!(
            status.title(),
            "● Запись… · Ошибка сети. Проверьте подключение"
        );
        status.update.clear();
        assert_eq!(status.title(), "● Запись…");
    }

    #[test]
    fn unavailable_updater_is_hidden_while_idle_exposes_only_manual_check() {
        assert_eq!(
            UpdaterMenuProjection::from_state(None, true, None),
            UpdaterMenuProjection::hidden()
        );

        let idle = UpdaterMenuProjection::from_state(Some(&UpdaterState::Idle), true, None);
        assert!(idle.information_title.is_empty());
        assert_eq!(idle.action_title, "Проверить обновления");
        assert!(idle.shows_check_in_version_menu());
        assert!(!idle.shows_action_in_main_menu());
        assert!(idle.action_enabled);
        assert_eq!(idle.action, Some(UpdaterMenuAction::CheckForUpdates));
    }

    #[test]
    fn rechecking_updates_keeps_the_same_menu_title_and_action() {
        for state in [
            UpdaterState::Current,
            UpdaterState::UnpublishedLocal,
            UpdaterState::Incompatible {
                release: updater_release(),
                required_macos: MacOsVersion::parse("99.0").unwrap(),
                outdated: true,
            },
        ] {
            let projection = UpdaterMenuProjection::from_state(Some(&state), true, None);
            assert_eq!(projection.action_title, "Проверить обновления");
            assert_eq!(projection.action, Some(UpdaterMenuAction::CheckForUpdates));
            assert_eq!(
                projection.information_title.is_empty(),
                matches!(
                    &state,
                    UpdaterState::Current | UpdaterState::UnpublishedLocal
                )
            );
            assert!(projection.shows_check_in_version_menu());
            assert!(!projection.shows_action_in_main_menu());
            assert!(projection.action_enabled);
        }
    }

    #[test]
    fn updater_offer_projection_names_update_full_and_current_model_repair() {
        let release = updater_release();
        for (kind, expected) in [
            (
                ArtifactKind::Update,
                "Версия устарела: доступно обновление 1.0.6 (без модели)",
            ),
            (
                ArtifactKind::Full,
                "Версия устарела: доступно обновление 1.0.6 (полная версия)",
            ),
        ] {
            let projection = UpdaterMenuProjection::from_state(
                Some(&UpdaterState::Available {
                    release: release.clone(),
                    artifact: selected(kind, &release),
                }),
                true,
                None,
            );
            assert_eq!(projection.information_title, expected);
            assert_eq!(projection.action_title, "Скачать обновление 1.0.6…");
            assert_eq!(projection.action, Some(UpdaterMenuAction::DownloadUpdate));
            assert!(projection.shows_action_in_main_menu());
            assert!(!projection.shows_check_in_version_menu());
        }

        let diverged = UpdaterMenuProjection::from_state(
            Some(&UpdaterState::DivergedLocal {
                release: release.clone(),
                artifact: selected(ArtifactKind::Update, &release),
            }),
            true,
            None,
        );
        assert!(diverged.information_title.is_empty());
        assert_eq!(diverged.action, Some(UpdaterMenuAction::DownloadUpdate));
        for (outdated, expected) in [
            (true, "Версия устарела: обновление 1.0.6 требует macOS 99.0"),
            (false, ""),
        ] {
            let incompatible = UpdaterMenuProjection::from_state(
                Some(&UpdaterState::Incompatible {
                    release: release.clone(),
                    required_macos: MacOsVersion::parse("99.0").unwrap(),
                    outdated,
                }),
                true,
                None,
            );
            assert_eq!(incompatible.information_title, expected);
            assert!(incompatible.shows_check_in_version_menu());
        }

        let repair = UpdaterMenuProjection::from_state(
            Some(&UpdaterState::RepairRequired {
                release: release.clone(),
                artifact: selected(ArtifactKind::Full, &release),
            }),
            true,
            None,
        );
        assert!(repair.information_title.is_empty());
        assert_eq!(repair.action_title, "Скачать полную версию 1.0.6…");
        assert_eq!(repair.action, Some(UpdaterMenuAction::DownloadUpdate));
    }

    #[test]
    fn updater_busy_and_ready_projection_never_exposes_the_wrong_action() {
        let release = updater_release();
        let checking = UpdaterMenuProjection::from_state(
            Some(&UpdaterState::Checking {
                reason: CheckReason::Manual,
                operation_id: OperationId(7),
            }),
            true,
            None,
        );
        assert_eq!(checking.information_title, "Проверка обновлений…");
        assert!(!checking.shows_action_in_main_menu());
        assert!(!checking.shows_check_in_version_menu());

        let downloading = UpdaterMenuProjection::from_state(
            Some(&UpdaterState::Downloading {
                release: release.clone(),
                artifact: selected(ArtifactKind::Update, &release),
                disposition: OfferDisposition::Available,
                operation_id: OperationId(8),
            }),
            true,
            None,
        );
        assert_eq!(downloading.information_title, "Загрузка обновления 1.0.6…");
        assert!(!downloading.action_visible);

        let ready_state = UpdaterState::ReadyToInstall {
            release: release.clone(),
            artifact: selected(ArtifactKind::Update, &release),
            disposition: OfferDisposition::Available,
            path: "/tmp/PTT2me.dmg".into(),
        };
        let blocked = UpdaterMenuProjection::from_state(Some(&ready_state), false, None);
        assert_eq!(blocked.information_title, "Обновление 1.0.6 загружено");
        assert_eq!(blocked.action_title, "Открыть DMG и выйти…");
        assert_eq!(
            blocked.action,
            Some(UpdaterMenuAction::OpenDownloadedUpdate)
        );
        assert!(!blocked.action_enabled);

        let allowed = UpdaterMenuProjection::from_state(Some(&ready_state), true, None);
        assert!(allowed.action_enabled);
    }

    #[test]
    fn repair_progress_does_not_claim_the_installed_version_is_outdated() {
        let release = updater_release();
        let artifact = selected(ArtifactKind::Full, &release);
        let rechecking = UpdaterState::RecheckingModel {
            release: release.clone(),
            artifact: artifact.clone(),
            disposition: OfferDisposition::RepairRequired,
            operation_id: OperationId(1),
        };
        assert_eq!(
            UpdaterMenuProjection::from_state(Some(&rechecking), true, None).information_title,
            "Проверка модели…"
        );
        let opening = UpdaterState::Opening {
            release,
            artifact,
            disposition: OfferDisposition::RepairRequired,
            path: "/tmp/PTT2me.dmg".into(),
            operation_id: OperationId(2),
        };
        assert_eq!(
            UpdaterMenuProjection::from_state(Some(&opening), true, None).information_title,
            "Открытие обновления 1.0.6…"
        );
    }

    #[test]
    fn updater_manual_failure_is_retryable_without_changing_voice_status() {
        let failure = UpdaterMenuProjection::from_state(
            Some(&UpdaterState::Failed {
                failure: UpdateFailure::Network,
                retry: RetryAction::ManualCheck,
                context: None,
            }),
            true,
            None,
        );
        assert_eq!(
            failure.information_title,
            "Ошибка сети. Проверьте подключение"
        );
        assert_eq!(failure.action_title, "Повторить проверку");
        assert_eq!(failure.action, Some(UpdaterMenuAction::RetryUpdate));
        assert!(failure.action_enabled);
    }

    #[test]
    fn open_failure_retries_only_opening_and_preserves_the_busy_gate() {
        let release = updater_release();
        let state = UpdaterState::ReadyToInstall {
            artifact: selected(ArtifactKind::Update, &release),
            release,
            disposition: OfferDisposition::Available,
            path: "/private/sensitive-user/secret-update.dmg".into(),
        };
        for open_enabled in [false, true] {
            let projection = UpdaterMenuProjection::from_state(
                Some(&state),
                open_enabled,
                Some(UpdateFailure::OpenDmg),
            );
            assert_eq!(
                projection.information_title,
                "Не удалось открыть образ обновления"
            );
            assert_eq!(
                projection.action,
                Some(UpdaterMenuAction::OpenDownloadedUpdate)
            );
            assert_eq!(projection.action_title, "Повторить открытие DMG и выйти…");
            assert_eq!(projection.action_enabled, open_enabled);
            assert!(!format!("{projection:?}").contains("sensitive-user"));
            assert!(!format!("{projection:?}").contains("secret-update"));
        }
        let current = UpdaterMenuProjection::from_state(
            Some(&UpdaterState::Current),
            true,
            Some(UpdateFailure::OpenDmg),
        );
        assert_eq!(current.action, Some(UpdaterMenuAction::CheckForUpdates));
        assert!(current.information_title.is_empty());
    }

    #[test]
    fn typed_update_diagnostics_preserve_retry_policy_without_disclosing_context() {
        let mut release = updater_release();
        release.application_update.url = "https://example.invalid/private-download-token".into();
        for failure in [
            UpdateFailure::WorkerStopped,
            UpdateFailure::Network,
            UpdateFailure::UntrustedManifest,
            UpdateFailure::Storage,
            UpdateFailure::DigestMismatch,
            UpdateFailure::InvalidArtifactSize,
            UpdateFailure::ContentLengthMismatch,
            UpdateFailure::BodySizeMismatch,
            UpdateFailure::ManifestTooLarge,
            UpdateFailure::HttpStatus,
            UpdateFailure::InsecureTransport,
            UpdateFailure::QuarantineMissing,
            UpdateFailure::WrongThread,
            UpdateFailure::OpenDmg,
        ] {
            for (retry, title) in [
                (RetryAction::ManualCheck, "Повторить проверку"),
                (RetryAction::Download, "Повторить загрузку"),
                (RetryAction::ModelRecheck, "Повторить"),
            ] {
                let state = UpdaterState::Failed {
                    failure,
                    retry,
                    context: Some(crate::updater::RetryContext::Download {
                        artifact: selected(ArtifactKind::Update, &release),
                        release: release.clone(),
                        disposition: OfferDisposition::Available,
                    }),
                };
                let projection = UpdaterMenuProjection::from_state(
                    Some(&state),
                    false,
                    Some(UpdateFailure::OpenDmg),
                );
                assert!(projection.action_visible && projection.action_enabled);
                assert_eq!(projection.action, Some(UpdaterMenuAction::RetryUpdate));
                assert_eq!(projection.action_title, title);
                assert!(!projection.information_title.is_empty());
                assert!(!format!("{projection:?}").contains("private-download-token"));
                assert!(!format!("{projection:?}").contains("example.invalid"));
            }
        }
        assert_ne!(
            diagnostics::update_message(UpdateFailure::Network),
            diagnostics::update_message(UpdateFailure::UntrustedManifest)
        );
        assert_ne!(
            diagnostics::update_message(UpdateFailure::Network),
            diagnostics::update_message(UpdateFailure::QuarantineMissing)
        );
    }

    #[test]
    fn startup_permission_and_error_have_exact_presentations() {
        assert_eq!(
            MenuProjection::from_status(&AppStatus::PreparingModel),
            MenuProjection {
                title: "● Подготовка модели…".into(),
                symbol: "hourglass",
                pulse: false,
                style: SymbolStyle::Template,
            }
        );
        assert_eq!(
            MenuProjection::from_status(&AppStatus::PermissionBlocked(PermissionKind::Microphone)),
            MenuProjection {
                title: "● Нужен доступ: микрофон".into(),
                symbol: "exclamationmark.triangle.fill",
                pulse: false,
                style: SymbolStyle::HierarchicalRed,
            }
        );
        assert_eq!(
            MenuProjection::from_status(&AppStatus::PermissionBlocked(
                PermissionKind::InputMonitoring
            )),
            MenuProjection {
                title: "● Нужен доступ: мониторинг ввода".into(),
                symbol: "exclamationmark.triangle.fill",
                pulse: false,
                style: SymbolStyle::HierarchicalRed,
            }
        );
        assert_eq!(
            MenuProjection::from_status(&AppStatus::PermissionBlocked(
                PermissionKind::Accessibility
            )),
            MenuProjection {
                title: "● Нужен доступ: универсальный доступ".into(),
                symbol: "exclamationmark.triangle.fill",
                pulse: false,
                style: SymbolStyle::HierarchicalRed,
            }
        );
        assert_eq!(
            MenuProjection::from_status(&AppStatus::Error {
                message: "Ошибка микрофона",
                recoverable: true,
            }),
            MenuProjection {
                title: "● Ошибка: Ошибка микрофона".into(),
                symbol: "exclamationmark.circle.fill",
                pulse: false,
                style: SymbolStyle::Template,
            }
        );
    }

    #[test]
    fn model_preparation_failures_expose_only_the_targeted_retry_action() {
        for status in [
            AppStatus::ModelRepairRequired,
            AppStatus::ModelPreparationFailed,
        ] {
            let action = StatusActionProjection::from_status(&status);
            assert_eq!(action.title, "Повторить подготовку модели");
            assert!(action.visible);
            assert!(action.enabled);
            assert_eq!(action.kind, Some(StatusActionKind::RetryModelPreparation));
        }
    }

    #[test]
    fn permission_migration_has_factual_status_and_one_targeted_retry() {
        assert_eq!(
            MenuProjection::from_status(&AppStatus::ResettingPermissions),
            MenuProjection {
                title: "● Сброс разрешений…".into(),
                symbol: "hourglass",
                pulse: false,
                style: SymbolStyle::Template,
            }
        );
        assert_eq!(
            MenuProjection::from_status(&AppStatus::PermissionResetFailed),
            MenuProjection {
                title: "● Не удалось сбросить разрешения".into(),
                symbol: "exclamationmark.triangle.fill",
                pulse: false,
                style: SymbolStyle::HierarchicalRed,
            }
        );
        assert_eq!(
            StatusActionProjection::from_status(&AppStatus::PermissionResetFailed),
            StatusActionProjection {
                title: "Повторить сброс разрешений",
                visible: true,
                enabled: true,
                kind: Some(StatusActionKind::RetryPermissionMigration),
            }
        );
    }

    #[test]
    fn blocking_states_use_red_warning_triangles() {
        let permission =
            MenuProjection::from_status(&AppStatus::PermissionBlocked(PermissionKind::Microphone));
        assert_eq!(permission.symbol, "exclamationmark.triangle.fill");
        assert_eq!(symbol_style(&permission), SymbolStyle::HierarchicalRed);

        let persistent = MenuProjection::from_status(&AppStatus::Error {
            message: "Модель недоступна",
            recoverable: false,
        });
        assert_eq!(persistent.symbol, "exclamationmark.triangle.fill");
        assert_eq!(symbol_style(&persistent), SymbolStyle::HierarchicalRed);
    }

    #[test]
    fn recoverable_error_keeps_template_circle() {
        let transient = MenuProjection::from_status(&AppStatus::Error {
            message: "Ошибка микрофона",
            recoverable: true,
        });
        assert_eq!(transient.symbol, "exclamationmark.circle.fill");
        assert_eq!(symbol_style(&transient), SymbolStyle::Template);
    }

    #[test]
    fn menu_descriptor_has_adjacent_trigger_and_threshold_controls() {
        assert_eq!(
            MENU_DESCRIPTOR,
            [
                MenuEntry::Status,
                MenuEntry::Version,
                MenuEntry::UpdaterAction,
                MenuEntry::PermissionSettings,
                MenuEntry::Trigger,
                MenuEntry::Threshold,
                MenuEntry::TrailingSpace,
                MenuEntry::Postprocess,
                MenuEntry::ClipboardRestoreDelay,
                MenuEntry::AsrProfile,
                MenuEntry::Separator,
                MenuEntry::Quit,
            ]
        );
    }

    #[test]
    fn postprocess_toggle_emits_new_value() {
        assert_eq!(
            toggled_postprocess(false),
            (true, MenuCommand::SetPostprocess(true))
        );
        assert_eq!(
            toggled_postprocess(true),
            (false, MenuCommand::SetPostprocess(false))
        );
    }

    #[test]
    fn trailing_space_toggle_emits_the_new_selected_value() {
        assert_eq!(
            toggled_append_space(false),
            (true, MenuCommand::SetAppendSpace(true))
        );
        assert_eq!(
            toggled_append_space(true),
            (false, MenuCommand::SetAppendSpace(false))
        );
    }

    #[test]
    fn trailing_space_command_reports_a_closed_runtime_channel() {
        let (sender, receiver) = mpsc::channel();
        drop(receiver);
        let publisher = MenuCommandPublisher::new(
            sender,
            HotkeyControl::new(Preferences::default()),
            MenuReadiness::new(true),
        );

        assert!(!publisher.send(MenuCommand::SetAppendSpace(true)));
    }

    #[test]
    fn asr_profile_projection_distinguishes_active_next_launch_and_failed_save() {
        let projection = AsrProfileMenuProjection::from_snapshot(AsrPreferenceSnapshot {
            active: AsrProfile::Balanced,
            selected: AsrProfile::Fast,
            save_failed: false,
        });
        assert_eq!(projection.active_title, "Сейчас: Сбалансированный");
        assert_eq!(projection.notice_title, "После перезапуска PTT2me: Быстрый");
        assert_eq!(projection.selected, [false, true]);

        let failed = AsrProfileMenuProjection::from_snapshot(AsrPreferenceSnapshot {
            active: AsrProfile::Balanced,
            selected: AsrProfile::Fast,
            save_failed: true,
        });
        assert_eq!(failed.active_title, projection.active_title);
        assert_eq!(failed.selected, projection.selected);
        assert_eq!(
            failed.notice_title,
            "Не удалось сохранить выбор. Выберите профиль ещё раз"
        );
        assert!(!failed.notice_title.contains("После перезапуска"));
    }

    #[test]
    fn asr_profile_command_rejects_invalid_menu_tags_and_preserves_live_hotkey() {
        assert_eq!(
            profile_command_for_tag(0),
            Some(MenuCommand::SetAsrProfile(AsrProfile::Balanced))
        );
        assert_eq!(
            profile_command_for_tag(1),
            Some(MenuCommand::SetAsrProfile(AsrProfile::Fast))
        );
        for tag in [-1, 2, 4, isize::MAX] {
            assert_eq!(profile_command_for_tag(tag), None);
        }
        let (sender, receiver) = mpsc::channel();
        let control = HotkeyControl::new(Preferences::default());
        // Profile persistence remains available during a dictation. It never
        // changes the active trigger or short-press threshold.
        let publisher =
            MenuCommandPublisher::new(sender, control.clone(), MenuReadiness::new(false));
        let start = Instant::now();
        assert_eq!(
            control.observe_for_test(observation(ObservationKind::KeyDown, 63), start),
            Some(HotkeySignal::Pressed)
        );
        assert!(publisher.send(MenuCommand::SetAsrProfile(AsrProfile::Fast)));
        assert_eq!(
            receiver.try_recv(),
            Ok(MenuCommand::SetAsrProfile(AsrProfile::Fast))
        );
        assert_eq!(
            control.observe_for_test(
                observation(ObservationKind::KeyUp, 63),
                start + Duration::from_millis(499)
            ),
            Some(HotkeySignal::Released { short: true })
        );
        drop(receiver);
        assert!(!publisher.send(MenuCommand::SetAsrProfile(AsrProfile::Balanced)));
    }

    #[test]
    fn permission_action_tracks_the_current_missing_permission() {
        assert_eq!(
            StatusActionProjection::from_status(&AppStatus::Ready),
            StatusActionProjection {
                title: "Открыть настройки…",
                visible: false,
                enabled: false,
                kind: None,
            }
        );
        for permission in [
            PermissionKind::Accessibility,
            PermissionKind::InputMonitoring,
            PermissionKind::Microphone,
        ] {
            assert_eq!(
                StatusActionProjection::from_status(&AppStatus::PermissionBlocked(permission)),
                StatusActionProjection {
                    title: "Открыть настройки…",
                    visible: true,
                    enabled: true,
                    kind: Some(StatusActionKind::Permission(permission)),
                }
            );
        }
    }

    #[test]
    fn preference_projection_marks_only_the_selected_threshold() {
        let projection = PreferenceProjection::from(Preferences {
            trigger: TriggerKey::KeyCode(54),
            threshold: HoldThreshold::MS_750,
        });
        assert_eq!(projection.trigger_title, "Правый Command");
        assert_eq!(projection.threshold_states, [false, false, true]);
    }

    fn observation(kind: ObservationKind, keycode: u16) -> KeyboardObservation {
        KeyboardObservation {
            kind,
            keycode,
            flags: 0,
            autorepeat: false,
            replay_marker: false,
        }
    }

    #[test]
    fn threshold_command_reaches_gate_before_runtime_drain() {
        let (sender, receiver) = mpsc::channel();
        let control = HotkeyControl::new(Preferences::default());
        let publisher =
            MenuCommandPublisher::new(sender, control.clone(), MenuReadiness::new(true));
        let start = Instant::now();

        assert!(publisher.send(MenuCommand::SetThreshold(HoldThreshold::MS_750)));
        assert_eq!(
            control.observe_for_test(observation(ObservationKind::KeyDown, 63), start),
            Some(HotkeySignal::Pressed)
        );
        assert_eq!(
            control.observe_for_test(
                observation(ObservationKind::KeyUp, 63),
                start + Duration::from_millis(500),
            ),
            Some(HotkeySignal::Released { short: true })
        );
        assert_eq!(
            receiver.try_recv(),
            Ok(MenuCommand::SetThreshold(HoldThreshold::MS_750))
        );
    }

    #[test]
    fn reset_trigger_command_reaches_gate_before_runtime_drain() {
        let (sender, receiver) = mpsc::channel();
        let control = HotkeyControl::new(Preferences {
            trigger: TriggerKey::KeyCode(54),
            threshold: HoldThreshold::MS_500,
        });
        let publisher =
            MenuCommandPublisher::new(sender, control.clone(), MenuReadiness::new(true));

        assert!(publisher.send(MenuCommand::ResetTrigger));
        assert_eq!(
            control.observe_for_test(observation(ObservationKind::KeyDown, 63), Instant::now(),),
            Some(HotkeySignal::Pressed)
        );
        assert_eq!(receiver.try_recv(), Ok(MenuCommand::ResetTrigger));
    }

    #[test]
    fn assignment_command_arms_gate_before_runtime_drain() {
        let (sender, receiver) = mpsc::channel();
        let control = HotkeyControl::new(Preferences::default());
        let publisher =
            MenuCommandPublisher::new(sender, control.clone(), MenuReadiness::new(true));

        assert!(publisher.begin_assignment());
        let selected_epoch = match control
            .observe_for_test(observation(ObservationKind::KeyDown, 49), Instant::now())
        {
            Some(HotkeySignal::AssignmentSelected {
                trigger: TriggerKey::KeyCode(49),
                epoch,
            }) => epoch,
            other => panic!("expected selected assignment, got {other:?}"),
        };
        assert_eq!(
            receiver.try_recv(),
            Ok(MenuCommand::BeginTriggerAssignment {
                epoch: selected_epoch,
            })
        );
    }

    #[test]
    fn non_ready_assignment_command_does_not_consume_the_next_key() {
        let (sender, receiver) = mpsc::channel();
        let control = HotkeyControl::new(Preferences::default());
        let readiness = MenuReadiness::new(false);
        let publisher = MenuCommandPublisher::new(sender, control.clone(), readiness);

        assert!(!publisher.begin_assignment());
        assert_eq!(
            control.observe_for_test(observation(ObservationKind::KeyDown, 49), Instant::now(),),
            None
        );
        assert_eq!(
            receiver.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        );
    }

    #[test]
    fn recording_uses_red_non_template_symbol_style() {
        assert_eq!(
            symbol_style(&MenuProjection::from_status(&AppStatus::Recording)),
            SymbolStyle::HierarchicalRed
        );
        assert_eq!(
            symbol_style(&MenuProjection::from_status(&AppStatus::Ready)),
            SymbolStyle::Template
        );
    }
}

#[cfg(test)]
mod asr_tests {
    use super::*;
    #[test]
    fn unavailable_asr_offers_targeted_retry_only() {
        let action = StatusActionProjection::from_status(&AppStatus::AsrUnavailable);
        assert_eq!(action.kind, Some(StatusActionKind::RetryAsr));
        assert!(action.visible && action.enabled);
        assert!(!StatusActionProjection::from_status(&AppStatus::PreparingModel).visible);
    }
}
