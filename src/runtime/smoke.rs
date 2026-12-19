//! Bounded bundled-model smoke check, independent of the AppKit event loop.
use super::*;
use std::path::PathBuf;
use std::process::{Child, Command};

const SMOKE_MODEL_TIMEOUT: Duration = Duration::from_secs(180);
const SMOKE_CHILD_POLL_INTERVAL: Duration = Duration::from_millis(10);
const SMOKE_TIMEOUT_EXIT_CODE: i32 = 124;

pub fn bundled_model_paths() -> Result<ModelPaths, String> {
    let executable =
        std::env::current_exe().map_err(|_| "current executable unavailable".to_owned())?;
    bundled_model_paths_from_executable(executable)
}

fn bundled_model_paths_from_executable(executable: PathBuf) -> Result<ModelPaths, String> {
    let resources = resources_dir_from_executable(&executable)?;
    let bundled = bundled_model_directory(&resources);
    let manifest = embedded_model_manifest().map_err(|error| error.to_string())?;
    verify_model_directory(&bundled, &manifest)
        .map(VerifiedModel::into_paths)
        .map_err(|error| error.to_string())
}

/// Starts a bounded child process that initializes the embedded model.
pub fn smoke_bundled_model() -> i32 {
    let Ok(executable) = std::env::current_exe() else {
        tracing::error!(error_category = "current_executable");
        return 1;
    };
    let Ok(mut child) = Command::new(executable).arg("--smoke-model-child").spawn() else {
        tracing::error!(error_category = "model_smoke_spawn");
        return 1;
    };
    wait_for_smoke_child(&mut child, SMOKE_MODEL_TIMEOUT)
}

/// Initializes the embedded model inside the watchdog child process.
pub fn smoke_bundled_model_child() -> i32 {
    let Ok(paths) = bundled_model_paths() else {
        tracing::error!(error_category = "model_resources");
        return 1;
    };

    let (commands, command_receiver) = mpsc::channel();
    let (event_sender, events) = mpsc::channel();
    let worker = spawn_asr_worker(command_receiver, event_sender);
    let load_sent = commands.send(AsrCommand::Load(paths)).is_ok();
    let loaded = load_sent && matches!(events.recv(), Ok(AsrEvent::Loaded(Ok(()))));
    let _ = commands.send(AsrCommand::Shutdown);
    let joined = worker.join().is_ok();

    if loaded && joined {
        0
    } else {
        tracing::error!(error_category = "model_load");
        1
    }
}

pub(super) fn wait_for_smoke_child(child: &mut Child, timeout: Duration) -> i32 {
    let deadline = Instant::now().checked_add(timeout);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.code().unwrap_or(1),
            Ok(None) => {}
            Err(_) => {
                tracing::error!(error_category = "model_smoke_wait");
                let _ = child.kill();
                let _ = child.wait();
                return 1;
            }
        }

        if deadline.is_none_or(|deadline| Instant::now() >= deadline) {
            tracing::error!(error_category = "model_load_timeout");
            let _ = child.kill();
            let _ = child.wait();
            return SMOKE_TIMEOUT_EXIT_CODE;
        }
        thread::sleep(SMOKE_CHILD_POLL_INTERVAL);
    }
}
