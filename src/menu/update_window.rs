use super::{MenuTarget, UpdaterMenuAction};
use crate::diagnostics;
use crate::updater::{
    ArtifactKind, SelectedArtifact, TransferProgress, UpdateFailure, UpdaterState,
};
use objc2::{rc::Retained, sel, MainThreadMarker};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSButton, NSFont, NSProgressIndicator, NSTextField, NSView,
    NSWindow, NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct UpdateView {
    headline: String,
    detail: String,
    primary: Option<(&'static str, UpdaterMenuAction, bool)>,
    close: &'static str,
    percent: Option<u8>,
}

impl UpdateView {
    fn message(headline: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            headline: headline.into(),
            detail: detail.into(),
            primary: None,
            close: "Закрыть",
            percent: None,
        }
    }

    fn with_primary(
        mut self,
        title: &'static str,
        action: UpdaterMenuAction,
        enabled: bool,
    ) -> Self {
        self.primary = Some((title, action, enabled));
        self
    }

    pub(super) fn action(&self) -> Option<UpdaterMenuAction> {
        self.primary
            .and_then(|(_, action, enabled)| enabled.then_some(action))
    }

    pub(super) fn from_state(
        state: Option<&UpdaterState>,
        open_enabled: bool,
        open_failure: Option<UpdateFailure>,
        transfer: Option<TransferProgress>,
    ) -> Self {
        use UpdaterMenuAction::{
            CheckForUpdates, DownloadUpdate, OpenDownloadedUpdate, RetryUpdate,
        };
        match state {
            None => Self::message("Проверка обновлений недоступна", ""),
            Some(UpdaterState::Idle) => {
                Self::message("Обновление PTT2me", "Проверьте, доступна ли новая версия.")
                    .with_primary("Проверить", CheckForUpdates, true)
            }
            Some(UpdaterState::Checking { .. }) => Self::message("Проверяем обновления…", ""),
            Some(UpdaterState::Current | UpdaterState::UnpublishedLocal) => {
                Self::message("Новых обновлений нет", "")
            }
            Some(
                UpdaterState::Available { release, artifact }
                | UpdaterState::DivergedLocal { release, artifact },
            ) => {
                let mut view = Self::message(
                    format!("Доступна версия {}", release.version),
                    description(artifact),
                )
                .with_primary("Скачать", DownloadUpdate, true);
                view.close = "Позже";
                view
            }
            Some(UpdaterState::RepairRequired { release, artifact }) => {
                let mut view = Self::message(
                    format!("Нужно восстановить модель для {}", release.version),
                    description(artifact),
                )
                .with_primary("Скачать", DownloadUpdate, true);
                view.close = "Позже";
                view
            }
            Some(UpdaterState::Incompatible {
                release,
                required_macos,
                ..
            }) => Self::message(
                format!(
                    "Для версии {} нужна macOS {required_macos} или новее",
                    release.version
                ),
                "Установленная версия PTT2me продолжит работать.",
            ),
            Some(UpdaterState::RecheckingModel { .. }) => Self::message(
                "Подбираем установщик…",
                "Проверяем установленную модель распознавания.",
            ),
            Some(UpdaterState::Downloading { release, .. }) => {
                match transfer.unwrap_or(TransferProgress::Percent(0)) {
                    TransferProgress::Percent(p) => {
                        let mut view = Self::message(
                            format!("Загружаем обновление {}: {p}%", release.version),
                            "Можно закрыть окно: загрузка продолжится.",
                        );
                        view.percent = Some(p);
                        view
                    }
                    TransferProgress::Verifying => Self::message(
                        "Проверяем файл…",
                        "Загрузка завершена. Проверяем, что файл не повреждён.",
                    ),
                }
            }
            Some(UpdaterState::ReadyToInstall { release, .. }) => {
                let detail = if open_failure.is_some() {
                    diagnostics::update_message(UpdateFailure::OpenDmg)
                } else if !open_enabled {
                    "Завершите диктовку, прежде чем открывать установщик."
                } else {
                    "PTT2me закроется. В окне установщика перетащите приложение в «Программы» и выберите «Заменить»."
                };
                Self::message(format!("Обновление {} загружено", release.version), detail)
                    .with_primary("Открыть DMG и выйти…", OpenDownloadedUpdate, open_enabled)
            }
            Some(UpdaterState::Opening { .. }) => Self::message("Открываем установщик…", ""),
            Some(UpdaterState::Failed { failure, .. }) => {
                let text = diagnostics::update_message(*failure);
                Self::message("Не удалось завершить обновление", text).with_primary(
                    "Повторить",
                    RetryUpdate,
                    true,
                )
            }
        }
    }
}

fn description(artifact: &SelectedArtifact) -> String {
    let size = format!("{:.1}", artifact.descriptor.size as f64 / 1_000_000.0).replace('.', ",");
    let package = match artifact.kind {
        ArtifactKind::Full => "Полная версия с моделью распознавания",
        ArtifactKind::Update => "Обновление без повторной загрузки модели",
    };
    format!("{package} · {size} МБ")
}

pub(super) struct UpdateWindow {
    window: Retained<NSWindow>,
    headline: Retained<NSTextField>,
    detail: Retained<NSTextField>,
    progress: Retained<NSProgressIndicator>,
    primary: Retained<NSButton>,
    close: Retained<NSButton>,
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

/// Only explicit menu/window actions enter this path. Rendering progress and
/// automatic checks must never raise a window or request app activation.
pub(super) fn present_manual_update_window(mtm: MainThreadMarker, window: &NSWindow) {
    // This accessory app may not own the application focus. Put the key
    // window in place before requesting cooperative activation, then order it
    // forward at its normal level even if macOS refuses that activation.
    window.makeKeyAndOrderFront(None);
    NSApplication::sharedApplication(mtm).activate();
    window.orderFrontRegardless();
}

impl UpdateWindow {
    pub(super) fn new(mtm: MainThreadMarker, target: &MenuTarget) -> Self {
        let frame = rect(0.0, 0.0, 525.0, 190.0);
        // The window remains owned by the main-thread menu target when closed.
        // NSControl targets are non-owning and live as long as these controls.
        unsafe {
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                mtm.alloc(),
                frame,
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setReleasedWhenClosed(false);
            // A reopened window belongs on the user's current desktop, not
            // on the Space where they previously checked for updates.
            window.setCollectionBehavior(NSWindowCollectionBehavior::MoveToActiveSpace);
            window.setTitle(&NSString::from_str("Обновление PTT2me"));
            let content = NSView::initWithFrame(mtm.alloc(), frame);
            let headline =
                NSTextField::labelWithString(&NSString::from_str("Проверяем обновления…"), mtm);
            headline.setFont(Some(&NSFont::boldSystemFontOfSize(18.0)));
            headline.setFrame(rect(24.0, 137.0, 477.0, 30.0));
            let detail = NSTextField::wrappingLabelWithString(&NSString::from_str(""), mtm);
            detail.setFrame(rect(24.0, 83.0, 477.0, 47.0));
            let progress =
                NSProgressIndicator::initWithFrame(mtm.alloc(), rect(24.0, 64.0, 477.0, 12.0));
            progress.setIndeterminate(false);
            progress.setMinValue(0.0);
            progress.setMaxValue(100.0);
            progress.setHidden(true);
            let primary = NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Скачать"),
                Some(target),
                Some(sel!(performUpdaterWindowAction:)),
                mtm,
            );
            primary.setFrame(rect(294.0, 20.0, 207.0, 30.0));
            primary.setHidden(true);
            let close = NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Закрыть"),
                Some(target),
                Some(sel!(closeUpdaterWindow:)),
                mtm,
            );
            close.setFrame(rect(183.0, 20.0, 104.0, 30.0));
            close.setKeyEquivalent(&NSString::from_str("\u{1b}"));
            content.addSubview(&headline);
            content.addSubview(&detail);
            content.addSubview(&progress);
            content.addSubview(&primary);
            content.addSubview(&close);
            window.setContentView(Some(&content));
            window.center();
            Self {
                window,
                headline,
                detail,
                progress,
                primary,
                close,
            }
        }
    }

    pub(super) fn window(&self) -> Retained<NSWindow> {
        self.window.clone()
    }

    pub(super) fn hide(&self) {
        self.window.orderOut(None);
    }

    pub(super) fn render(&self, view: &UpdateView) {
        self.headline
            .setStringValue(&NSString::from_str(&view.headline));
        self.detail
            .setStringValue(&NSString::from_str(&view.detail));
        self.progress.setHidden(view.percent.is_none());
        if let Some(p) = view.percent {
            self.progress.setDoubleValue(f64::from(p));
        }
        self.close.setTitle(&NSString::from_str(view.close));
        self.close.setFrame(rect(
            if view.primary.is_some() { 183.0 } else { 397.0 },
            20.0,
            104.0,
            30.0,
        ));
        self.primary.setHidden(view.primary.is_none());
        self.primary.setEnabled(view.action().is_some());
        if let Some((title, _, _)) = view.primary {
            self.primary.setTitle(&NSString::from_str(title));
        }
    }

    #[cfg(feature = "test-support")]
    pub(super) fn verify_fixture(&self) {
        use UpdaterMenuAction::DownloadUpdate;
        let offer = UpdateView::message("Доступна версия 3.0.1", "Обновление · 14,7 МБ")
            .with_primary("Скачать", DownloadUpdate, true);
        self.render(&offer);
        assert_eq!(
            self.headline.stringValue().to_string(),
            "Доступна версия 3.0.1"
        );
        assert_eq!(self.primary.title().to_string(), "Скачать");
        assert!(self.primary.isEnabled());
        // SAFETY: the fixture owns both the main-thread window and its target.
        unsafe { self.primary.performClick(None) };
        let mut download = UpdateView::message("Загружаем обновление: 42%", "");
        download.percent = Some(42);
        self.render(&download);
        assert_eq!(self.progress.doubleValue(), 42.0);
        assert!(!self.progress.isHidden());
        assert!(self.primary.isHidden());
        self.render(&UpdateView::message("Проверяем файл…", ""));
        assert!(self.progress.isHidden());
        // SAFETY: the target remains alive and receives its configured selector.
        unsafe { self.close.performClick(None) };
        assert!(!self.window.isVisible());
    }
}
