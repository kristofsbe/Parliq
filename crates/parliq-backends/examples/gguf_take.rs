//! One GGUF model through the segmented engine (ADR-0XX), outside the agent:
//! `cargo run --release -p parliq-backends --features backend-transcribe-cpp --example gguf_take -- <model-root> <wav> [language]`
//!
//! Plays the 16 kHz WAV into a live session in 10 ms pushes at real time ×`PACE` (default
//! 1: real time, so segments decode during the "hold"), finalizes at its end and prints the
//! text, the segments and the finalize time (the release-path decode). Then the same take
//! through `transcribe_batch` (must be identical), and the same paced live take through the
//! whole-take engine (one decode at key-up: the A/B baseline, after the same idle time).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use parliq_backends::gguf::GgufDecoder;
use parliq_core::{AudioFrame, ReleaseFence, SampleIndex, Transcript};
use parliq_engine::{BiasContext, CancelToken, InferencePriority, SegmentedEngine, SpeechEngine};
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Plays `audio` into a session at real time × `pace`; returns the transcript and the
/// finalize time in ms.
fn paced(
    engine: Rc<SegmentedEngine<GgufDecoder>>,
    audio: &[f32],
    bias: &BiasContext,
    pace: f64,
    label: &str,
) -> (Transcript, f64) {
    let end = SampleIndex(audio.len() as u64);
    let fence = ReleaseFence {
        key_up_sample: end,
        fence_sample: end,
        key_up_host_ns: 0,
        extended_for_speech: false,
    };
    let mut s = engine
        .begin_session(bias.clone(), InferencePriority::Dictation)
        .unwrap();
    s.push_lead_in().unwrap();
    let start = Instant::now();
    for (i, b) in audio.chunks(160).enumerate() {
        let due = Duration::from_secs_f64(i as f64 * 0.01 / pace);
        if let Some(wait) = due.checked_sub(start.elapsed()) {
            std::thread::sleep(wait);
        }
        let frame = AudioFrame {
            start: SampleIndex(i as u64 * 160),
            samples: b,
        };
        if let Some(u) = s.push(frame).unwrap() {
            println!(
                "  segment done at {:.2} s: {:?}",
                u.stable_through.0 as f64 / 16e3,
                u.stable_preview
            );
        }
    }
    let t = Instant::now();
    let out = s.finalize(fence).unwrap();
    let ms = t.elapsed().as_secs_f64() * 1e3;
    println!("{label} finalize (release decode) {ms:.1} ms");
    (out, ms)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let root = Path::new(&args[1]);
    let audio = parliq_audio::wav::read_mono_16k(Path::new(&args[2])).expect("wav");
    let bias = BiasContext {
        language: args.get(3).cloned(),
        ..Default::default()
    };
    let pace: f64 = std::env::var("PACE")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(1.0);
    let t0 = Instant::now();
    let seg = Rc::new(SegmentedEngine::new(
        GgufDecoder::load(root, None).expect("load"),
    ));
    seg.prewarm().unwrap();
    println!("load + prewarm {:.0} ms", t0.elapsed().as_secs_f64() * 1e3);

    let (live, _) = paced(seg.clone(), &audio, &bias, pace, "segmented");
    println!("text: {}", live.text);
    let batch = seg
        .transcribe_batch(
            &audio,
            &bias,
            InferencePriority::BatchFile,
            &CancelToken::default(),
        )
        .unwrap();
    println!("batch == live: {}", batch.text == live.text);
    drop(seg);

    let whole = Rc::new(SegmentedEngine::whole_take(
        GgufDecoder::load(root, None).expect("load"),
    ));
    whole.prewarm().unwrap();
    let (w, _) = paced(whole, &audio, &bias, pace, "whole-take");
    println!("whole text: {}", w.text);
}
