//! The M1 engine on the S1 fixture (needs the pinned models from `bench/spikes/s1-run.sh`;
//! run on mini-m4 with `cargo test -p parliq-coreml -- --ignored`).
#![cfg(target_os = "macos")]
#![allow(clippy::expect_used, clippy::unwrap_used)] // test harness

use parliq_core::{AudioFrame, ReleaseFence, SampleIndex};
use parliq_coreml::nemotron::NemotronEngine;
use parliq_engine::{BiasContext, CancelToken, InferencePriority, SpeechEngine};
use std::path::PathBuf;
use std::rc::Rc;

const REFERENCE: &str = "Parliq listens while you hold the key and pastes the text when you let go. \
    The first word is never lost, and every edit is checked before it reaches the screen. It all runs locally.";

fn root() -> PathBuf {
    std::env::var_os("PARLIQ_MODELS")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("parliq-models")
        })
}

fn words(s: &str) -> Vec<String> {
    s.split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

fn wer(reference: &str, hyp: &str) -> f64 {
    let (r, h) = (words(reference), words(hyp));
    let mut d: Vec<usize> = (0..=h.len()).collect();
    for i in 1..=r.len() {
        let mut prev = d[0];
        d[0] = i;
        for j in 1..=h.len() {
            let cur = d[j];
            d[j] = (prev + usize::from(r[i - 1] != h[j - 1]))
                .min(d[j] + 1)
                .min(d[j - 1] + 1);
            prev = cur;
        }
    }
    d[h.len()] as f64 / r.len().max(1) as f64
}

// Protects S2b (M1 engine matches the S1-qualified output: WER ≤ S1's 2.9% + one word) and
// 03 acceptance 6c in part (the same take decodes identically whatever the push size).
#[test]
#[ignore = "needs the pinned Core ML models (mini-m4)"]
fn fixture_transcribes_and_push_size_does_not_change_output() {
    let root = root();
    let audio = parliq_audio::wav::read_mono_16k(&root.join("fixtures/s1-en.wav")).unwrap();
    let engine = Rc::new(NemotronEngine::load(&root.join("nemotron-en"), 160).unwrap());
    let batch = engine
        .transcribe_batch(
            &audio,
            &BiasContext::default(),
            InferencePriority::Dictation,
            &CancelToken::default(),
        )
        .unwrap();
    eprintln!("batch: {}\n{:?}", batch.text, batch.stats);
    let e = wer(REFERENCE, &batch.text);
    assert!(e <= 0.06, "WER {e:.3}: {}", batch.text);

    // 10 ms pushes, like live ingress.
    let mut s = engine
        .clone()
        .begin_session(BiasContext::default(), InferencePriority::Dictation)
        .unwrap();
    s.push_lead_in().unwrap();
    for (i, block) in audio.chunks(160).enumerate() {
        s.push(AudioFrame {
            start: SampleIndex((i * 160) as u64),
            samples: block,
        })
        .unwrap();
    }
    let end = SampleIndex(audio.len() as u64);
    let live = s
        .finalize(ReleaseFence {
            key_up_sample: end,
            fence_sample: end,
            key_up_host_ns: 0,
            extended_for_speech: false,
        })
        .unwrap();
    assert_eq!(live.text, batch.text);
    assert_eq!(live.words, batch.words);

    // Word ranges are inside the take and ordered; the first word starts near the speech.
    let first = batch.words[0].samples.clone().unwrap();
    assert!(first.start.0 < 16_000, "first word at {first:?}");
    for w in &batch.words {
        let r = w.samples.clone().unwrap();
        assert!(r.start <= r.end && r.end <= end);
    }
}
