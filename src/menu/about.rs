use super::{menu_item, MenuTarget, CHECK_FOR_UPDATES_TITLE};
use objc2::{rc::Retained, sel};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSBackingStoreType, NSFont, NSMenu, NSMenuItem,
    NSScrollView, NSTextView, NSWindow, NSWindowStyleMask, NSWorkspace,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSString, NSURL};
use std::cell::RefCell;

pub(super) const REPOSITORY_URL: &str = "https://github.com/Torin2023/PTT2me";
pub(super) const WEBSITE_URL: &str = "https://torin2023.github.io/PTT2me/";
const HELP: &str = include_str!("help-ru.txt");

pub(super) fn version_item(
    mtm: MainThreadMarker,
    target: &MenuTarget,
) -> (Retained<NSMenuItem>, Retained<NSMenuItem>) {
    let title = concat!("PTT2me ", env!("CARGO_PKG_VERSION"));
    let parent = menu_item(mtm, title, None);
    let submenu = unsafe { NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str(title)) };
    unsafe { submenu.setAutoenablesItems(false) };
    for (title, action) in [
        ("Репозиторий на GitHub", sel!(openProjectRepository:)),
        ("Сайт PTT2me", sel!(openProjectWebsite:)),
        ("Справка…", sel!(showProjectHelp:)),
    ] {
        let item = menu_item(mtm, title, Some(action));
        // The status menu's MenuBar retains the main-thread action target.
        unsafe {
            item.setTarget(Some(target));
            item.setEnabled(true);
        }
        submenu.addItem(&item);
    }
    let check = menu_item(
        mtm,
        CHECK_FOR_UPDATES_TITLE,
        Some(sel!(performUpdaterAction:)),
    );
    unsafe {
        check.setTarget(Some(target));
        check.setEnabled(false);
        check.setHidden(true);
    }
    submenu.addItem(&check);
    parent.setSubmenu(Some(&submenu));
    unsafe { parent.setEnabled(true) };
    (parent, check)
}

pub(super) fn open_link(address: &'static str) {
    let Some(url) = (unsafe { NSURL::URLWithString(&NSString::from_str(address)) }) else {
        return;
    };
    if !unsafe { NSWorkspace::sharedWorkspace().openURL(&url) } {
        tracing::warn!(address, "could not open PTT2me project link");
    }
}

pub(super) fn show_help(mtm: MainThreadMarker, cached: &RefCell<Option<Retained<NSWindow>>>) {
    let window = cached
        .borrow_mut()
        .get_or_insert_with(|| build_help(mtm))
        .clone();
    // Present a normal window without running a modal loop or changing the
    // application's accessory activation policy.
    // Still needed on macOS 13, where the replacement API is unavailable.
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    window.makeKeyAndOrderFront(None);
}

fn build_help(mtm: MainThreadMarker) -> Retained<NSWindow> {
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(610.0, 480.0));
    // All AppKit objects are created and used on the main thread. The retained
    // window owns its scroll view; the scroll view owns the read-only text view.
    unsafe {
        let window = NSWindow::initWithContentRect_styleMask_backing_defer(
            mtm.alloc(),
            frame,
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Resizable,
            NSBackingStoreType::NSBackingStoreBuffered,
            false,
        );
        window.setReleasedWhenClosed(false);
        window.setTitle(&NSString::from_str("Справка PTT2me"));
        window.setMinSize(NSSize::new(360.0, 260.0));

        let scroll = NSScrollView::initWithFrame(mtm.alloc(), frame);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setAutoresizingMask(
            NSAutoresizingMaskOptions::NSViewWidthSizable
                | NSAutoresizingMaskOptions::NSViewHeightSizable,
        );

        let text_frame = NSRect::new(NSPoint::new(0.0, 0.0), scroll.contentSize());
        let text = NSTextView::initWithFrame(mtm.alloc(), text_frame);
        text.setEditable(false);
        text.setSelectable(true);
        text.setHorizontallyResizable(false);
        text.setVerticallyResizable(true);
        text.setAutoresizingMask(NSAutoresizingMaskOptions::NSViewWidthSizable);
        text.setTextContainerInset(NSSize::new(20.0, 18.0));
        if let Some(container) = text.textContainer() {
            container.setWidthTracksTextView(true);
        }
        scroll.setDocumentView(Some(&text));
        text.setString(&NSString::from_str(HELP));
        text.setFont(Some(&NSFont::systemFontOfSize(14.0)));
        window.setContentView(Some(&scroll));
        window.center();
        window
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_help_covers_the_visible_settings_and_recovery() {
        for topic in [
            "Клавиша активации",
            "Порог удержания",
            super::super::TRAILING_SPACE_TITLE,
            super::super::CHECK_FOR_UPDATES_TITLE,
            "Восстановление буфера",
            "Распознавание",
            "Обновления",
            "Разрешения",
            "Выйти",
        ] {
            assert!(HELP.contains(topic), "missing help topic: {topic}");
        }
        assert!(!HELP.contains("https://"));
    }
}
