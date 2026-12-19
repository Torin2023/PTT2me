//! Positive-path 5.4 experiment on an isolated Apple Silicon macOS session.
#[allow(dead_code)] // Share the benchmark corpus validator, not its reporting.
#[path = "asr_performance/corpus.rs"]
mod corpus;
#[allow(dead_code)]
#[path = "asr_performance/quality.rs"]
mod quality;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use objc2::{msg_send, rc::autoreleasepool, sel, ClassType};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSEventMask, NSMenu,
    NSMenuItem, NSPasteboard, NSPasteboardTypeString, NSTextView, NSWindow, NSWindowStyleMask,
    NSWorkspace,
};
use objc2_foundation::{
    MainThreadMarker, NSDate, NSDefaultRunLoopMode, NSPoint, NSRect, NSSize, NSString,
};
use ptt2me::asr::AsrProfile;
use ptt2me::model_store::{embedded_model_manifest, verify_model_directory};
use ptt2me::runtime::gui_fixture::{FaultPhase, Fixture};

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightPostEventAccess() -> bool;
}

fn main() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let [worker, profile_flag, profile] = args.as_slice() {
        if worker == "--asr-worker" && profile_flag == "--profile" {
            if let Some(profile) = profile.to_str().and_then(AsrProfile::from_key) {
                return std::process::ExitCode::from(ptt2me::run_asr_worker_process(profile) as u8);
            }
        }
    }
    let result = if args.as_slice() == ["--run"] {
        run(false)
    } else if args.as_slice() == ["--preflight"] {
        run(true)
    } else {
        Err("usage: RuntimeFixture [--preflight|--run]")
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(reason) => {
            eprintln!("BLOCKED/FAILED: {reason}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn explicit_path(name: &str) -> Result<PathBuf, &'static str> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or("provide explicit absolute fixture input paths")
}

fn pump_until(mut check: impl FnMut() -> bool, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if check() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        // A bare CFRunLoop does not deliver the application's NSEvents.
        // AppKit also pumps Runtime's registered CF sources while waiting.
        let mtm = MainThreadMarker::new().expect("fixture must pump on the main thread");
        let app = NSApplication::sharedApplication(mtm);
        autoreleasepool(|_| unsafe {
            let until = NSDate::dateWithTimeIntervalSinceNow(0.005);
            if let Some(event) = app.nextEventMatchingMask_untilDate_inMode_dequeue(
                NSEventMask::Any,
                Some(&until),
                NSDefaultRunLoopMode,
                true,
            ) {
                app.sendEvent(&event);
            }
        });
    }
}

fn run(preflight: bool) -> Result<(), &'static str> {
    // This tool touches focus and the general clipboard only on the dedicated
    // hosted runner. Neither an ordinary build nor executing it locally opts in.
    if std::env::var("GITHUB_ACTIONS").as_deref() != Ok("true")
        || std::env::var("RUNNER_ENVIRONMENT").as_deref() != Ok("github-hosted")
        || std::env::var("PTT2ME_RUNTIME_FIXTURE_CONSENT").as_deref() != Ok("yes")
        || !std::env::current_exe()
            .is_ok_and(|path| path.ends_with("RuntimeFixture.app/Contents/MacOS/RuntimeFixture"))
    {
        return Err("requires a dedicated hosted Mac and explicit fixture opt-in");
    }
    if !ptt2me::permissions::SystemPermissionProbe::check().accessibility
        || !unsafe { CGPreflightPostEventAccess() }
    {
        return Err("host lacks Accessibility or event-posting access; none requested");
    }

    // Fail closed before activating any window if real-run inputs are missing.
    let inputs = if preflight {
        None
    } else {
        let model_path = explicit_path("PTT2ME_RUNTIME_FIXTURE_MODEL")?;
        let corpus_path = explicit_path("PTT2ME_RUNTIME_FIXTURE_CORPUS")?;
        let verified = verify_model_directory(
            &model_path,
            &embedded_model_manifest().map_err(|_| "invalid embedded model manifest")?,
        )
        .map_err(|_| "model verification failed")?;
        let corpus = corpus::load(&corpus_path).map_err(|_| "corpus verification failed")?;
        if corpus.cases.len() != 2 {
            return Err("provide a verified two-phrase corpus");
        }
        let references = corpus
            .cases
            .iter()
            .map(|case| {
                quality::normalize(&case.reference).map_err(|_| "invalid fixture reference")
            })
            .collect::<Result<Vec<_>, _>>()?;
        if references[0] == references[1] {
            return Err("two distinct references required");
        }
        Some((verified, corpus, references))
    };
    let mtm = MainThreadMarker::new().ok_or("fixture not on main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    // The return value can be false before the system finishes launching
    // AppKit. Check actual editor focus after activation, not this return bit.
    let _ = app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    let rect = NSRect::new(NSPoint::new(120.0, 120.0), NSSize::new(560.0, 240.0));
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            mtm.alloc(),
            rect,
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
            NSBackingStoreType::NSBackingStoreBuffered,
            false,
        )
    };
    let local = NSRect::new(NSPoint::new(0.0, 0.0), rect.size);
    let editor = unsafe { NSTextView::initWithFrame(mtm.alloc(), local) };
    unsafe { window.setReleasedWhenClosed(false) };
    window.setTitle(&NSString::from_str("PTT2me Runtime fixture"));
    window.setContentView(Some(&editor));
    if !window.makeFirstResponder(Some(&editor)) {
        return Err("fixture cannot focus its editor");
    }
    // Use AppKit's ordinary first-responder action for Command-V.
    unsafe {
        let edit = NSString::from_str("Edit");
        let menu = NSMenu::initWithTitle(mtm.alloc(), &edit);
        let group = NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &edit,
            None,
            &NSString::from_str(""),
        );
        let submenu = NSMenu::initWithTitle(mtm.alloc(), &edit);
        let paste = NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str("Paste"),
            Some(sel!(paste:)),
            &NSString::from_str("v"),
        );
        submenu.addItem(&paste);
        group.setSubmenu(Some(&submenu));
        menu.addItem(&group);
        app.setMainMenu(Some(&menu));
        app.finishLaunching();
    }
    let _ = app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    window.makeKeyAndOrderFront(None);
    #[allow(deprecated)] // Available on the project's macOS 13 deployment target.
    app.activateIgnoringOtherApps(true);

    let focus_window = window.clone();
    let focus_editor = editor.clone();
    let owns_focus = move || {
        let responder_is_editor = focus_window.firstResponder().is_some_and(|responder| {
            std::ptr::eq(&*responder, focus_editor.as_super().as_super().as_super())
        });
        let front_pid = unsafe {
            NSWorkspace::sharedWorkspace()
                .frontmostApplication()
                .map(|front| {
                    let pid: libc::pid_t = msg_send![&*front, processIdentifier];
                    pid
                })
        };
        focus_window.isKeyWindow()
            && responder_is_editor
            && front_pid == Some(std::process::id() as libc::pid_t)
    };
    if !pump_until(&owns_focus, Duration::from_secs(5)) {
        return Err("fixture editor did not acquire focus");
    }
    let Some((verified, corpus, references)) = inputs else {
        window.close();
        println!("PASS: hosted permissions and owned AppKit editor focus");
        return Ok(());
    };
    let board = unsafe { NSPasteboard::generalPasteboard() };
    let marker = NSString::from_str("PTT2me isolated fixture clipboard marker");
    unsafe {
        board.clearContents();
        if !board.setString_forType(&marker, NSPasteboardTypeString) {
            return Err("cannot initialize isolated clipboard");
        }
    }
    let mut fixture = Fixture::new(mtm, verified, owns_focus);
    let result = (|| {
        if !pump_until(|| fixture.ready(), Duration::from_secs(180)) {
            return Err("GigaAM did not become ready");
        }
        let sample = corpus.cases[0].samples.clone();
        let marker_restored =
            || unsafe { board.stringForType(NSPasteboardTypeString) }.as_deref() == Some(&*marker);
        fixture.press(sample.clone())?;
        fixture.release()?;
        if !pump_until(
            || {
                fixture.ready()
                    && fixture.clipboard_restored()
                    && !unsafe { editor.string().is_empty() }
            },
            Duration::from_secs(60),
        ) || !marker_restored()
            || quality::normalize(&unsafe { editor.string().to_string() })
                .map_err(|_| "standalone editor result out of range")?
                != references[0]
        {
            return Err("standalone phrase or clipboard did not match");
        }
        println!("PASS: single phrase");
        unsafe { editor.setString(&NSString::from_str("")) };

        let mut previous = String::new();
        for (index, case) in corpus.cases.into_iter().enumerate() {
            fixture.press(case.samples)?;
            let released = fixture.release()?;
            if !pump_until(
                || unsafe { editor.string().to_string() != previous },
                Duration::from_secs(60),
            ) {
                return Err("recognized text did not reach the editor");
            }
            let visible = released.elapsed();
            let actual = unsafe { editor.string().to_string() };
            let suffix = actual
                .strip_prefix(&previous)
                .ok_or("editor prefix changed")?;
            let words = quality::normalize(suffix).map_err(|_| "editor text out of range")?;
            if words != references[index] {
                return Err("unexpected order, missing text, or duplicate insertion");
            }
            previous = actual;
            // Do not wait for clipboard restoration before starting phrase B.
            if !pump_until(|| fixture.ready(), Duration::from_secs(3)) {
                return Err("Runtime did not admit another phrase");
            }
            println!(
                "phrase {}: release to visible {:.2} ms",
                index + 1,
                visible.as_secs_f64() * 1000.0
            );
        }
        if !pump_until(|| fixture.clipboard_restored(), Duration::from_secs(3)) {
            return Err("clipboard transaction did not settle");
        }
        if pump_until(
            || unsafe { editor.string().to_string() != previous },
            Duration::from_millis(200),
        ) || !marker_restored()
        {
            return Err("unexpected editor change or clipboard marker not restored");
        }
        println!(
            "PASS: two consecutive phrases, verified corpus SHA-256 {}",
            corpus.manifest_sha256
        );
        for phase in [FaultPhase::BeforePaste, FaultPhase::AfterPaste] {
            fixture.arm_worker_exit(phase)?;
            fixture.press(sample.clone())?;
            fixture.release()?;
            if !pump_until(
                || {
                    fixture.worker_exit_verified().is_some()
                        && fixture.ready()
                        && fixture.clipboard_restored()
                },
                Duration::from_secs(60),
            ) || fixture.worker_exit_verified() != Some(true)
                || !marker_restored()
            {
                return Err("worker-exit recovery or original restore deadline was not verified");
            }
            let actual = unsafe { editor.string().to_string() };
            let suffix = actual
                .strip_prefix(&previous)
                .ok_or("editor prefix changed after worker exit")?;
            let words =
                quality::normalize(suffix).map_err(|_| "worker-exit editor text out of range")?;
            match phase {
                FaultPhase::BeforePaste if suffix.is_empty() => {}
                FaultPhase::AfterPaste if words == references[0] => {}
                _ => return Err("worker exit caused missing or duplicate text"),
            }
            previous = actual;
            if pump_until(
                || unsafe { editor.string().to_string() != previous },
                Duration::from_millis(200),
            ) {
                return Err("late duplicated output after worker exit");
            }
            println!("PASS: worker exit at {phase:?}");
        }

        let fresh_marker = NSString::from_str("new copy in the isolated fixture");
        fixture.prepare_copy_case();
        fixture.press(sample.clone())?;
        fixture.release()?;
        if !pump_until(
            || unsafe { editor.string().to_string() != previous },
            Duration::from_secs(60),
        ) || fixture.clipboard_restored()
        {
            return Err("no live clipboard transaction after visible paste");
        }
        // Simulate a new user copy only after the actual responder inserted
        // the old temporary text. Never place new data ahead of Command-V.
        unsafe {
            board.clearContents();
            if !board.setString_forType(&fresh_marker, NSPasteboardTypeString) {
                return Err("could not copy the new fixture value");
            }
        }
        fixture.allow_copy_confirmation();
        if !pump_until(
            || fixture.ready() && fixture.clipboard_restored(),
            Duration::from_secs(3),
        ) || unsafe { board.stringForType(NSPasteboardTypeString) }.as_deref()
            != Some(&*fresh_marker)
        {
            return Err("the new clipboard value did not survive");
        }
        let actual = unsafe { editor.string().to_string() };
        let suffix = actual
            .strip_prefix(&previous)
            .ok_or("clipboard case replaced editor prefix")?;
        if quality::normalize(suffix).map_err(|_| "clipboard case text out of range")?
            != references[0]
        {
            return Err("new copy disturbed the intended paste");
        }
        println!("PASS: new clipboard value survives");
        previous = actual;

        fixture.hold_next_paste();
        fixture.press(sample)?;
        fixture.release()?;
        if !pump_until(|| fixture.paste_staged(), Duration::from_secs(60)) {
            return Err("shutdown case did not stage a paste");
        }
        fixture.finish()?;
        if unsafe { editor.string().to_string() } != previous
            || unsafe { board.stringForType(NSPasteboardTypeString) }.as_deref()
                != Some(&*fresh_marker)
        {
            return Err("shutdown did not restore its staged transaction");
        }
        println!("PASS: shutdown cleans pending paste and worker");
        Ok(())
    })();
    let cleanup = fixture.finish();
    window.close();
    result.and(cleanup)
}
