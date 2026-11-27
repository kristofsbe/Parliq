//! Realtime is display only (13 §2.9, AC-9.2, 05 §1): reading the preview while a take is
//! decoded never changes what `finalize` returns. Run on mini-m4:
//! `cargo test --release -p parliq-coreml --test realtime_parity -- --ignored --nocapture`.
//!
//! Fixtures: the e2e WAVs (hello, fillers, vocabulary) and the `say` long-take scripts
//! (5 s, 30 s). Each runs twice through the real Nemotron session with the same pushes:
//! once reading `preview()` after every push (far more often than the 160 ms the engine
//! thread allows), once never. The transcripts must be identical, words and timings
//! included. Then once through `EngineHandle` at real-time pace with the preview
//! subscription on, as the agent runs it, against the same take with it off.
#![cfg(target_os = "macos")]
#![allow(clippy::expect_used, clippy::unwrap_used)] // test harness

use parliq_core::{AudioFrame, ReleaseFence, SampleIndex, TakeId, Transcript};
use parliq_coreml::nemotron::NemotronEngine;
use parliq_engine::{BiasContext, EngineHandle, InferencePriority, SpeechEngine};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn models() -> PathBuf {
    std::env::var_os("PARLIQ_MODELS")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("parliq-models")
        })
}

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .to_path_buf()
}

fn say(name: &str, dir: &Path) -> Vec<f32> {
    let wav = dir.join(format!("say-{name}.wav"));
    let ok = Command::new("say")
        .args(["-v", "Samantha", "-r", "150", "-f"])
        .arg(repo().join(format!("fixtures/e2e/long/{name}.txt")))
        .args(["--file-format=WAVE", "--data-format=LEI16@16000", "-o"])
        .arg(&wav)
        .status()
        .unwrap()
        .success();
    assert!(ok, "say failed");
    parliq_audio::wav::read_mono_16k(&wav).unwrap()
}

fn fence(end: usize) -> ReleaseFence {
    ReleaseFence {
        key_up_sample: SampleIndex(end as u64),
        fence_sample: SampleIndex(end as u64),
        key_up_host_ns: 0,
        extended_for_speech: false,
    }
}

/// One live session in 10 ms pushes (ingress's block size); `read` reads the preview after
/// every push. Returns the transcript and how many non-empty previews it saw.
fn session(engine: &Rc<NemotronEngine>, audio: &[f32], read: bool) -> (Transcript, usize) {
    let mut s = engine
        .clone()
        .begin_session(BiasContext::default(), InferencePriority::Dictation)
        .unwrap();
    s.push_lead_in().unwrap();
    let mut seen = 0;
    for (i, chunk) in audio.chunks(160).enumerate() {
        s.push(AudioFrame {
            start: SampleIndex((i * 160) as u64),
            samples: chunk,
        })
        .unwrap();
        if read
            && s.preview()
                .is_some_and(|p| !p.stable_preview.is_empty() || !p.tentative_preview.is_empty())
        {
            seen += 1;
        }
    }
    (s.finalize(fence(audio.len())).unwrap(), seen)
}

// Protects AC-9.2 / 13 §2.9 (delivered text is byte-identical with realtime on or off):
// reading the preview is a read of the session's decoded pieces, never a change to them.
#[test]
#[ignore = "needs the pinned Core ML models and `say` (mini-m4)"]
fn preview_reads_never_change_the_transcript() {
    let tmp = std::env::temp_dir().join(format!("parliq-rt-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let engine = Rc::new(NemotronEngine::load(&models().join("nemotron-en"), 160).unwrap());
    engine.prewarm().unwrap();
    let mut fixtures: Vec<(String, Vec<f32>)> = ["hello", "fillers", "vocabulary"]
        .iter()
        .map(|n| {
            let wav = repo().join(format!("fixtures/e2e/{n}.wav"));
            (
                n.to_string(),
                parliq_audio::wav::read_mono_16k(&wav).unwrap(),
            )
        })
        .collect();
    for n in ["5s", "30s"] {
        fixtures.push((n.into(), say(n, &tmp)));
    }
    for (name, audio) in &fixtures {
        let (off, _) = session(&engine, audio, false);
        let (on, previews) = session(&engine, audio, true);
        eprintln!("{name}: {previews} previews read · {:?}", on.text);
        // A 1.5 s clip can finish inside the first 1120 ms chunk; longer ones must preview.
        if audio.len() > 3 * 16_000 {
            assert!(previews > 0, "{name}: the preview never showed text");
        }
        assert_eq!(on.text, off.text, "{name}");
        assert_eq!(on.words, off.words, "{name}");
        assert_eq!(on.audio_end, off.audio_end, "{name}");
    }
}

/// One take through the engine thread at real-time pace, as capture feeds it.
fn paced(handle: &EngineHandle, audio: &[f32]) -> Transcript {
    let take = TakeId::new();
    handle
        .begin(take, BiasContext::default(), InferencePriority::Dictation)
        .unwrap();
    for (i, chunk) in audio.chunks(1_600).enumerate() {
        handle
            .push(take, SampleIndex((i * 1_600) as u64), chunk.to_vec())
            .unwrap();
        std::thread::sleep(Duration::from_millis(100));
    }
    handle
        .finalize(take, fence(audio.len()))
        .unwrap()
        .wait()
        .unwrap()
}

// Protects AC-9.2 on the agent's path: the engine thread's preview subscription (the RT
// toggle) emits previews and leaves the final transcript as it is with RT off.
#[test]
#[ignore = "needs the pinned Core ML models (mini-m4)"]
fn engine_subscription_is_display_only() {
    let dir = models().join("nemotron-en");
    let handle = EngineHandle::spawn(
        move || {
            let e = NemotronEngine::load(&dir, 160)?;
            e.prewarm()?;
            Ok(Rc::new(e) as Rc<dyn SpeechEngine>)
        },
        8192,
    )
    .unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let last = Arc::new(Mutex::new(String::new()));
    let (c, l) = (count.clone(), last.clone());
    assert!(handle.observe_preview(Box::new(move |_, u| {
        c.fetch_add(1, Ordering::Relaxed);
        *l.lock().unwrap() = format!("{} {}", u.stable_preview, u.tentative_preview);
    })));
    let audio = parliq_audio::wav::read_mono_16k(&repo().join("fixtures/e2e/fillers.wav")).unwrap();
    handle.set_preview(false);
    let off = paced(&handle, &audio);
    assert_eq!(
        count.load(Ordering::Relaxed),
        0,
        "previews while unsubscribed"
    );
    handle.set_preview(true);
    let on = paced(&handle, &audio);
    let n = count.load(Ordering::Relaxed);
    eprintln!(
        "{n} previews, last {:?}; final {:?}",
        last.lock().unwrap(),
        on.text
    );
    assert!(n >= 2, "only {n} previews at real-time pace");
    assert_eq!(on.text, off.text);
    assert_eq!(on.words, off.words);
}
