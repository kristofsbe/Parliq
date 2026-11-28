//! The ORT Nemotron adapter on the pinned catalog export (`nemotron-en-ort-1120ms-int8`).
//! Skipped (with a note) when the model isn't installed: `cargo xtask model fetch
//! nemotron-en-ort-1120ms-int8 --dev`, or point `PARLIQ_ORT_MODEL` at a model root.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use parliq_core::{AudioFrame, ReleaseFence, SampleIndex};
use parliq_engine::{BiasContext, CancelToken, InferencePriority, SpeechEngine};
use parliq_ort::{OrtNemotronEngine, OrtOptions};
use std::path::PathBuf;
use std::rc::Rc;

const MODEL: &str = "nemotron-en-ort-1120ms-int8";

fn model_root() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("PARLIQ_ORT_MODEL") {
        return Some(PathBuf::from(p));
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    [
        home.join(".local/share/Parliq Dev/models/catalog")
            .join(MODEL),
        home.join("Library/Application Support/Parliq Dev/models/catalog")
            .join(MODEL),
    ]
    .into_iter()
    .find(|p| p.join("manifest.json").exists())
}

fn engine() -> Option<Rc<OrtNemotronEngine>> {
    let Some(root) = model_root() else {
        eprintln!("skipped: {MODEL} is not installed");
        return None;
    };
    Some(Rc::new(
        OrtNemotronEngine::load(&root, &OrtOptions::default()).unwrap(),
    ))
}

fn fixture(name: &str) -> Vec<f32> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/e2e")
        .join(name);
    parliq_audio::wav::read_mono_16k(&p).unwrap()
}

fn batch(e: &OrtNemotronEngine, pcm: &[f32]) -> parliq_core::Transcript {
    e.transcribe_batch(
        pcm,
        &BiasContext::default(),
        InferencePriority::LabsBench,
        &CancelToken::default(),
    )
    .unwrap()
}

// M5 backend-ort exit: the e2e `hello` fixture reads "Hello world" through ORT.
#[test]
fn hello_fixture_reads_hello_world() {
    let Some(e) = engine() else { return };
    let t = batch(&e, &fixture("hello.wav"));
    let norm: String = t
        .text
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == ' ')
        .collect();
    assert_eq!(norm.trim(), "hello world", "{:?}", t.text);
    assert!(t.words.first().and_then(|w| w.samples.clone()).is_some());
}

// Lead-in parity (AGENTS.md first-word rule) and the streaming path: a session fed in
// odd-sized pushes gives the batch transcript exactly, so live, batch and worker replay agree.
#[test]
fn session_pushes_match_batch() {
    let Some(e) = engine() else { return };
    let pcm = fixture("hello.wav");
    let whole = batch(&e, &pcm);
    let mut s = e
        .clone()
        .begin_session(BiasContext::default(), InferencePriority::LabsBench)
        .unwrap();
    s.push_lead_in().unwrap();
    let mut at = 0usize;
    for n in [1usize, 159, 4000, 777, 12_000].iter().cycle() {
        if at >= pcm.len() {
            break;
        }
        let end = (at + n).min(pcm.len());
        s.push(AudioFrame {
            start: SampleIndex(at as u64),
            samples: &pcm[at..end],
        })
        .unwrap();
        at = end;
    }
    let end = SampleIndex(pcm.len() as u64);
    let live = s
        .finalize(ReleaseFence {
            key_up_sample: end,
            fence_sample: end,
            key_up_host_ns: 0,
            extended_for_speech: false,
        })
        .unwrap();
    assert_eq!(live.text, whole.text);
    assert_eq!(live.words, whole.words);
}

// review 2026-11-28 A9: audio pushed past the fence ends the session with FenceOvershoot,
// so the scheduler replays exactly [0, fence) instead of keeping post-release words.
#[test]
fn audio_past_the_fence_asks_for_a_replay() {
    let Some(e) = engine() else { return };
    let pcm = fixture("hello.wav");
    let mut s = e
        .clone()
        .begin_session(BiasContext::default(), InferencePriority::LabsBench)
        .unwrap();
    s.push_lead_in().unwrap();
    s.push(AudioFrame {
        start: SampleIndex(0),
        samples: &pcm,
    })
    .unwrap();
    let fence = SampleIndex(pcm.len() as u64 / 2);
    let r = s.finalize(ReleaseFence {
        key_up_sample: fence,
        fence_sample: fence,
        key_up_host_ns: 0,
        extended_for_speech: false,
    });
    assert!(
        matches!(
            r,
            Err(parliq_engine::EngineError::Replay(
                parliq_core::FallbackReason::FenceOvershoot
            ))
        ),
        "{r:?}"
    );
}
