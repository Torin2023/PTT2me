//! Isolated foreground regression: two processes with normal AppKit windows.
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

struct Cover(Child);
impl Drop for Cover {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn cover_window() {
    // Bound the lifetime even if the test parent is interrupted.
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(30));
        std::process::exit(0);
    });
    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    assert!(
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory)
            || app.activationPolicy() == NSApplicationActivationPolicy::Accessory
    );
    app.finishLaunching();
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            mtm.alloc(),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(650.0, 360.0)),
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    window.setTitle(&NSString::from_str("PTT2me isolated test cover"));
    window.center();
    window.makeKeyAndOrderFront(None);
    app.activate();
    window.orderFrontRegardless();
    println!("{}", window.windowNumber());
    std::io::stdout().flush().expect("cover window ID");
    app.run();
}

fn main() {
    if std::env::args().any(|arg| arg == "--cover-window") {
        cover_window();
        return;
    }
    let mut cover = Cover(
        Command::new(std::env::current_exe().expect("fixture executable"))
            .arg("--cover-window")
            .stdout(Stdio::piped())
            .spawn()
            .expect("start isolated cover window"),
    );
    let stdout = cover.0.stdout.take().expect("cover stdout");
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let result = BufReader::new(stdout).read_line(&mut line);
        let _ = sender.send(result.map(|_| line));
    });
    let cover_id = receiver
        .recv_timeout(Duration::from_secs(10))
        .expect("cover process did not respond")
        .expect("cannot read cover window ID")
        .trim()
        .parse::<u32>()
        .expect("invalid cover window ID");
    assert_ne!(cover_id, 0);
    ptt2me::menu::check_update_window_foreground_on_main_thread(cover_id);
}
