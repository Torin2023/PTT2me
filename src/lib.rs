#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
compile_error!("PTT2me supports only aarch64-apple-darwin");

pub mod asr;
mod asr_preferences;
mod asr_process;
mod asr_protocol;
mod asr_task;

/// Hidden worker entry point; dispatched before all application initialization.
#[doc(hidden)]
pub fn run_asr_worker_process(profile: asr::AsrProfile) -> i32 {
    asr_protocol::run_native_worker(profile)
}
mod accessibility_preparation;
pub mod audio;
mod audio_task;
pub mod constants;
mod diagnostics;
#[doc(hidden)]
pub mod digest_format;
mod event_wake;
pub mod hotkey;
pub mod inserter;
pub mod logging;
pub mod menu;
pub mod model;
pub mod model_store;
pub mod output_preferences;
mod performance_diagnostics;
pub mod permission_migration;
pub mod permissions;
pub mod preferences;
pub mod release_manifest;
pub mod runtime;
pub mod single_instance;
pub mod state;
mod text_formatting;
pub(crate) mod text_inserter;
pub mod update_manifest;
pub mod updater;
pub(crate) mod updater_runtime;

/// Process fixtures are compiled only for explicit test-support builds.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub mod asr_test_support {
    pub use crate::asr_protocol::{decode_samples, isolate_stdout, Frame, Kind, MAX_SAMPLES};
    pub use crate::asr_task::{
        AsrOperation, AsrTask, AsrTaskError, MODEL_LOAD_TIMEOUT, TRANSCRIPTION_TIMEOUT,
    };
}

/// Locked, non-GUI recording input for integration fixtures.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub mod audio_test_support {
    use std::time::{Duration, Instant};

    use crate::audio::AudioRecorder;
    use crate::audio_task::AudioPreparationTask;
    use crate::constants::MAX_CAPTURE_MS;
    use crate::event_wake::EventNotifier;

    pub fn capture_and_prepare(
        frames: Vec<f32>,
        rate: u32,
        channels: u16,
    ) -> Result<Vec<f32>, &'static str> {
        if !matches!(rate, 16_000 | 44_100 | 48_000 | 96_000)
            || !(1..=2).contains(&channels)
            || frames.is_empty()
            || !frames.len().is_multiple_of(usize::from(channels))
            || frames.len()
                > rate as usize * usize::from(channels) * (MAX_CAPTURE_MS as usize / 1000)
            || frames.iter().any(|frame| !frame.is_finite())
        {
            return Err("invalid fixture frames");
        }

        let mut recorder = AudioRecorder::with_test_frames(frames, rate, channels);
        recorder
            .start()
            .map_err(|_| "fixture capture start failed")?;
        let capture = recorder
            .finish()
            .map_err(|_| "fixture capture finish failed")?;
        let mut task = AudioPreparationTask::spawn_notified(EventNotifier::default());
        task.submit(1, capture)
            .map_err(|_| "audio preparation submit failed")?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(Some(prepared)) = task.poll_one() {
                return prepared
                    .result
                    .map_err(|_| "audio preparation failed")?
                    .ok_or("fixture capture prepared no audio");
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Err("audio preparation timed out")
    }
}
