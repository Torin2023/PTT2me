//! Headless prerequisite for 5.4. No AppKit, clipboard, microphone, or TCC.
#[path = "../examples/asr_performance/corpus.rs"]
mod corpus;
#[path = "../examples/asr_performance/quality.rs"]
mod quality;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use ptt2me::asr::{AsrCommand, AsrEvent};
use ptt2me::asr_test_support::{AsrTask, AsrTaskError, MODEL_LOAD_TIMEOUT, TRANSCRIPTION_TIMEOUT};
use ptt2me::audio_test_support::capture_and_prepare;
use ptt2me::model_store::{embedded_model_manifest, verify_model_directory};

#[test]
fn isolated_native_input_prepares_stereo_48khz() {
    assert!(capture_and_prepare(vec![0.25], 48_000, 2).is_err());
    let output = capture_and_prepare(vec![0.25; 9_600], 48_000, 2).unwrap();
    assert_eq!(output.len(), 1_600);
    assert!(output[100..1_500]
        .iter()
        .all(|sample| (*sample - 0.25).abs() < 0.001));
}

struct Worker(AsrTask);
impl Drop for Worker {
    fn drop(&mut self) {
        self.0.stop();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !self.0.cleanup_complete() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if !std::thread::panicking() {
            assert!(self.0.cleanup_complete() && !self.0.cleanup_failed());
        }
    }
}

fn response(worker: &mut AsrTask, timeout: Duration) -> Result<AsrEvent, AsrTaskError> {
    let deadline = Instant::now() + timeout + Duration::from_secs(1);
    loop {
        if let Some(result) = worker.poll(Instant::now()) {
            return result;
        }
        assert!(Instant::now() < deadline, "worker response watchdog");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn explicit_path(name: &str) -> PathBuf {
    let path = PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("missing {name}")));
    assert!(path.is_absolute(), "{name} must be absolute");
    path
}

#[test]
#[ignore = "requires explicitly supplied local GigaAM v4 files and consented neutral audio"]
fn supervised_gigaam_accepts_two_distinct_prepared_captures() {
    assert_eq!(
        std::env::var("PTT2ME_FIXTURE_CONSENT").as_deref(),
        Ok("yes"),
        "explicitly consent to processing the local test recordings"
    );
    let model_dir = explicit_path("PTT2ME_FIXTURE_MODEL");
    let corpus_manifest = explicit_path("PTT2ME_FIXTURE_CORPUS");
    let manifest = embedded_model_manifest().expect("embedded model manifest");
    let verified = verify_model_directory(&model_dir, &manifest)
        .expect("fixture model failed manifest verification");
    let corpus::LoadedCorpus {
        cases,
        manifest_sha256,
    } = corpus::load(&corpus_manifest).expect("fixture corpus validation failed");
    assert!(cases.len() >= 2, "provide at least two neutral recordings");

    let mut worker = Worker(AsrTask::for_process_test(
        env!("CARGO_BIN_EXE_ptt2me").into(),
        vec!["--asr-worker".into(), "--profile".into(), "balanced".into()],
        MODEL_LOAD_TIMEOUT,
        TRANSCRIPTION_TIMEOUT,
    ));
    worker
        .0
        .send(AsrCommand::Load(verified.into_paths()), Instant::now())
        .unwrap();
    assert_eq!(
        response(&mut worker.0, MODEL_LOAD_TIMEOUT),
        Ok(AsrEvent::Loaded(Ok(())))
    );

    let mut hypotheses = Vec::with_capacity(4);
    let mut counts = quality::Counts::default();
    for case in cases[..2].iter().cycle().take(4) {
        let started = Instant::now();
        let samples = capture_and_prepare(case.samples.clone(), 16_000, 1)
            .expect("native frame fixture and background preparation");
        let prepared = started.elapsed();
        worker
            .0
            .send(AsrCommand::Transcribe(samples), Instant::now())
            .unwrap();
        let Ok(AsrEvent::Recognized(Ok(text))) = response(&mut worker.0, TRANSCRIPTION_TIMEOUT)
        else {
            panic!("real worker did not produce a successful result");
        };
        let finished = started.elapsed();
        assert!(!text.trim().is_empty(), "fixture returned empty speech");
        counts.add(&quality::score(&case.reference, &text).expect("fixture score"));
        hypotheses.push(text);
        println!(
            "{}: {} ({:.3} s), capture + preparation {:.2} ms, supervised response {:.2} ms",
            case.id,
            case.source,
            case.duration_seconds,
            prepared.as_secs_f64() * 1000.0,
            (finished - prepared).as_secs_f64() * 1000.0,
        );
    }
    // Never include hypotheses in assertion messages, even on failure.
    assert!(
        hypotheses[0] != hypotheses[1],
        "clips did not yield distinct results"
    );
    assert!(
        hypotheses[..2] == hypotheses[2..],
        "ordered repeat did not match"
    );
    println!(
        "corpus SHA-256 {manifest_sha256}, normalization {}; scores {}",
        quality::NORMALIZATION,
        serde_json::to_string(&counts.report()).unwrap()
    );
}
