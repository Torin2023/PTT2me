use std::sync::mpsc::{Receiver, Sender};
use std::thread::{self, JoinHandle};

use sherpa_onnx::{
    OfflineModelConfig, OfflineRecognizer, OfflineRecognizerConfig, OfflineTransducerModelConfig,
};

use crate::constants::SAMPLE_RATE;
use crate::model::ModelPaths;

pub const DEFAULT_CPU_THREADS: i32 = 2;
pub const SUPPORTED_CPU_THREADS: [i32; 3] = [1, 2, 4];

/// Validated launch configuration shared with the private worker entry point.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AsrProfile {
    #[default]
    Balanced,
    Fast,
}

impl AsrProfile {
    pub(crate) const OPTIONS: [Self; 2] = [Self::Balanced, Self::Fast];

    pub fn from_key(value: &str) -> Option<Self> {
        match value {
            "balanced" => Some(Self::Balanced),
            "fast" => Some(Self::Fast),
            _ => None,
        }
    }

    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::Fast => "fast",
        }
    }

    pub(crate) const fn title(self) -> &'static str {
        match self {
            Self::Balanced => "Сбалансированный",
            Self::Fast => "Быстрый",
        }
    }

    pub(crate) const fn cpu_threads(self) -> i32 {
        match self {
            Self::Balanced => DEFAULT_CPU_THREADS,
            Self::Fast => 4,
        }
    }
}

#[derive(Debug)]
pub enum AsrCommand {
    Load(ModelPaths),
    Transcribe(Vec<f32>),
    Shutdown,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AsrEvent {
    Loaded(Result<(), String>),
    Recognized(Result<String, String>),
}

pub fn spawn_asr_worker(
    commands: Receiver<AsrCommand>,
    events: Sender<AsrEvent>,
) -> JoinHandle<()> {
    thread::spawn(move || run_asr_worker(commands, events, SherpaRecognizerBackend::default()))
}

pub(crate) trait RecognizerBackend {
    fn load(&mut self, paths: ModelPaths) -> Result<(), String>;
    fn transcribe(&mut self, samples: &[f32]) -> Result<String, String>;
}

#[derive(Default)]
pub(crate) struct SherpaRecognizerBackend {
    recognizer: Option<TransducerRecognizer>,
    profile: AsrProfile,
}

impl SherpaRecognizerBackend {
    pub(crate) const fn for_profile(profile: AsrProfile) -> Self {
        Self {
            recognizer: None,
            profile,
        }
    }
}

// The sherpa-onnx Rust wrapper accepts UTF-8 Strings. Reject unsupported Unix bytes rather than
// silently opening a different, unverified path through lossy conversion.
fn native_model_path(path: &std::path::Path) -> Result<String, String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| "model path encoding unsupported".to_owned())
}

impl RecognizerBackend for SherpaRecognizerBackend {
    fn load(&mut self, paths: ModelPaths) -> Result<(), String> {
        self.recognizer = None;
        self.recognizer = Some(load_sherpa_recognizer(&paths, self.profile.cpu_threads())?);
        Ok(())
    }

    fn transcribe(&mut self, samples: &[f32]) -> Result<String, String> {
        let recognizer = self
            .recognizer
            .as_mut()
            .ok_or_else(|| "model is not loaded".to_owned())?;
        recognizer.transcribe(SAMPLE_RATE, samples)
    }
}

/// One reusable offline recognizer with a fresh stream for each utterance.
#[doc(hidden)]
pub struct TransducerRecognizer(OfflineRecognizer);

impl TransducerRecognizer {
    pub fn transcribe(&mut self, sample_rate: u32, samples: &[f32]) -> Result<String, String> {
        let sample_rate = i32::try_from(sample_rate)
            .map_err(|_| "sample rate exceeds native range".to_owned())?;
        if i32::try_from(samples.len()).is_err() {
            return Err("sample count exceeds native range".to_owned());
        }
        let stream = self.0.create_stream();
        stream.accept_waveform(sample_rate, samples);
        self.0.decode(&stream);
        stream
            .get_result()
            .map(|result| result.text)
            .ok_or_else(|| "could not read offline recognition result".to_owned())
    }
}

#[doc(hidden)]
pub fn load_sherpa_recognizer(
    paths: &ModelPaths,
    num_threads: i32,
) -> Result<TransducerRecognizer, String> {
    OfflineRecognizer::create(&transducer_config(paths, num_threads)?)
        .map(TransducerRecognizer)
        .ok_or_else(|| "could not create offline recognizer".to_owned())
}

fn transducer_config(
    paths: &ModelPaths,
    num_threads: i32,
) -> Result<OfflineRecognizerConfig, String> {
    if !SUPPORTED_CPU_THREADS.contains(&num_threads) {
        return Err("unsupported ASR CPU thread count".to_owned());
    }
    let mut config = OfflineRecognizerConfig {
        model_config: OfflineModelConfig {
            transducer: OfflineTransducerModelConfig {
                encoder: Some(native_model_path(paths.encoder())?),
                decoder: Some(native_model_path(paths.decoder())?),
                joiner: Some(native_model_path(paths.joiner())?),
            },
            tokens: Some(native_model_path(paths.tokens())?),
            model_type: Some("nemo_transducer".into()),
            num_threads,
            debug: false,
            provider: Some("cpu".into()),
            ..Default::default()
        },
        decoding_method: Some("greedy_search".into()),
        ..Default::default()
    };
    config.feat_config.sample_rate = SAMPLE_RATE as i32;
    config.feat_config.feature_dim = 80;
    Ok(config)
}

fn run_asr_worker<B: RecognizerBackend>(
    commands: Receiver<AsrCommand>,
    events: Sender<AsrEvent>,
    mut backend: B,
) {
    let mut model_loaded = false;

    while let Ok(command) = commands.recv() {
        match command {
            AsrCommand::Load(paths) => {
                let result = backend.load(paths);
                model_loaded = result.is_ok();
                let _ = events.send(AsrEvent::Loaded(result));
            }
            AsrCommand::Transcribe(samples) => {
                let result = if model_loaded {
                    backend.transcribe(&samples)
                } else {
                    Err("model is not loaded".to_owned())
                };
                let _ = events.send(AsrEvent::Recognized(
                    result.map(|raw| raw.trim().to_owned()),
                ));
            }
            AsrCommand::Shutdown => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::sync::{mpsc, Arc, Mutex};
    use std::thread;

    use crate::model::ModelPaths;

    use super::{run_asr_worker, AsrCommand, AsrEvent, RecognizerBackend};

    struct FakeBackend {
        load_result: Result<(), String>,
        transcriptions: VecDeque<Result<String, String>>,
        calls: Arc<Mutex<Vec<&'static str>>>,
    }

    impl Default for FakeBackend {
        fn default() -> Self {
            Self {
                load_result: Ok(()),
                transcriptions: VecDeque::new(),
                calls: Arc::new(Mutex::new(Vec::new())),
            }
        }
    }

    impl RecognizerBackend for FakeBackend {
        fn load(&mut self, _paths: ModelPaths) -> Result<(), String> {
            self.calls.lock().unwrap().push("load");
            self.load_result.clone()
        }

        fn transcribe(&mut self, _samples: &[f32]) -> Result<String, String> {
            self.calls.lock().unwrap().push("transcribe");
            self.transcriptions
                .pop_front()
                .unwrap_or_else(|| Err("missing fake transcription".into()))
        }
    }

    fn model_paths() -> ModelPaths {
        ModelPaths::for_test(
            PathBuf::from("encoder.int8.onnx"),
            PathBuf::from("decoder.onnx"),
            PathBuf::from("joiner.onnx"),
            PathBuf::from("tokens.txt"),
        )
    }

    fn run_worker(
        backend: FakeBackend,
        commands_to_send: impl FnOnce(&mpsc::Sender<AsrCommand>),
    ) -> (Vec<AsrEvent>, Arc<Mutex<Vec<&'static str>>>) {
        let calls = Arc::clone(&backend.calls);
        let (command_sender, command_receiver) = mpsc::channel();
        let (event_sender, event_receiver) = mpsc::channel();
        commands_to_send(&command_sender);
        run_asr_worker(command_receiver, event_sender, backend);
        (event_receiver.try_iter().collect(), calls)
    }

    #[test]
    fn native_versions_match_verified_shared_release() {
        assert_eq!(sherpa_onnx::version(), "2.0.4");
        assert_eq!(sherpa_onnx::onnxruntime_version(), "1.28.2");
    }

    #[test]
    fn native_configuration_never_changes_non_utf8_verified_paths() {
        use std::os::unix::ffi::OsStringExt;
        let path = PathBuf::from(std::ffi::OsString::from_vec(b"/tmp/model-\xff".to_vec()));
        assert!(super::native_model_path(&path).is_err());
        assert_eq!(
            super::native_model_path(std::path::Path::new("/tmp/модель")).unwrap(),
            "/tmp/модель"
        );
    }

    #[test]
    fn supported_performance_thread_counts_do_not_change_the_cpu2_product_default() {
        assert_eq!(super::DEFAULT_CPU_THREADS, 2);
        assert_eq!(super::SUPPORTED_CPU_THREADS, [1, 2, 4]);
        assert_eq!(
            super::SherpaRecognizerBackend::default()
                .profile
                .cpu_threads(),
            2
        );
        assert_eq!(super::AsrProfile::Balanced.cpu_threads(), 2);
        assert_eq!(super::AsrProfile::Fast.cpu_threads(), 4);
        assert_eq!(
            super::SherpaRecognizerBackend::for_profile(super::AsrProfile::Fast)
                .profile
                .cpu_threads(),
            4
        );
        let paths = model_paths();
        for threads in super::SUPPORTED_CPU_THREADS {
            let config = super::transducer_config(&paths, threads).unwrap();
            assert_eq!(config.model_config.num_threads, threads);
            assert_eq!(config.model_config.provider.as_deref(), Some("cpu"));
            assert_eq!(
                config.model_config.model_type.as_deref(),
                Some("nemo_transducer")
            );
            assert_eq!(config.decoding_method.as_deref(), Some("greedy_search"));
            assert_eq!(config.feat_config.sample_rate, 16_000);
            assert_eq!(config.feat_config.feature_dim, 80);
        }
        for threads in [-1, 0, 3, 8] {
            assert!(super::transducer_config(&paths, threads).is_err());
        }
    }

    #[test]
    fn processes_load_then_transcribe_in_command_order() {
        let (events, calls) = run_worker(
            FakeBackend {
                transcriptions: VecDeque::from([Ok("привет".into())]),
                ..Default::default()
            },
            |commands| {
                commands.send(AsrCommand::Load(model_paths())).unwrap();
                commands.send(AsrCommand::Transcribe(vec![0.25])).unwrap();
                commands.send(AsrCommand::Shutdown).unwrap();
            },
        );

        assert_eq!(
            events,
            vec![
                AsrEvent::Loaded(Ok(())),
                AsrEvent::Recognized(Ok("привет".into()))
            ]
        );
        assert_eq!(*calls.lock().unwrap(), ["load", "transcribe"]);
    }

    #[test]
    fn reports_load_failure() {
        let (events, _) = run_worker(
            FakeBackend {
                load_result: Err("broken model".into()),
                ..Default::default()
            },
            |commands| {
                commands.send(AsrCommand::Load(model_paths())).unwrap();
                commands.send(AsrCommand::Shutdown).unwrap();
            },
        );

        assert_eq!(events, vec![AsrEvent::Loaded(Err("broken model".into()))]);
    }

    #[test]
    fn rejects_transcription_before_successful_load() {
        let (events, calls) = run_worker(FakeBackend::default(), |commands| {
            commands.send(AsrCommand::Transcribe(vec![0.25])).unwrap();
            commands.send(AsrCommand::Shutdown).unwrap();
        });

        assert_eq!(
            events,
            vec![AsrEvent::Recognized(Err("model is not loaded".into()))]
        );
        assert!(calls.lock().unwrap().is_empty());
    }

    #[test]
    fn preserves_empty_recognition_output() {
        let (events, _) = run_worker(
            FakeBackend {
                transcriptions: VecDeque::from([Ok(String::new())]),
                ..Default::default()
            },
            |commands| {
                commands.send(AsrCommand::Load(model_paths())).unwrap();
                commands.send(AsrCommand::Transcribe(vec![])).unwrap();
                commands.send(AsrCommand::Shutdown).unwrap();
            },
        );

        assert_eq!(events[1], AsrEvent::Recognized(Ok(String::new())));
    }

    #[test]
    fn trims_recognition_output() {
        let (events, _) = run_worker(
            FakeBackend {
                transcriptions: VecDeque::from([Ok(" \n привет \t ".into())]),
                ..Default::default()
            },
            |commands| {
                commands.send(AsrCommand::Load(model_paths())).unwrap();
                commands.send(AsrCommand::Transcribe(vec![])).unwrap();
                commands.send(AsrCommand::Shutdown).unwrap();
            },
        );

        assert_eq!(events[1], AsrEvent::Recognized(Ok("привет".into())));
    }

    #[test]
    fn shuts_down_cleanly() {
        let (command_sender, command_receiver) = mpsc::channel();
        let (event_sender, _event_receiver) = mpsc::channel();
        let worker = thread::spawn(move || {
            run_asr_worker(command_receiver, event_sender, FakeBackend::default())
        });

        command_sender.send(AsrCommand::Shutdown).unwrap();

        worker.join().unwrap();
    }
}
