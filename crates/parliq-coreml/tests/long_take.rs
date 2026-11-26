//! M2 incremental decoding on long takes (05 §6, 14 M2 exit criterion), run on mini-m4:
//! `cargo test --release -p parliq-coreml --test long_take -- --ignored --nocapture --test-threads 1`.
//!
//! The takes are the `fixtures/e2e/long/*.txt` scripts spoken by `say` (the same command
//! `xtask perf long-take` uses), so they're repeatable without committing audio. Needs the
//! pinned models in `~/parliq-models/nemotron-en/` (`bench/spikes/s1-run.sh`). Set
//! `PARLIQ_LONG_OUT=<file>` to write the JSON record.
#![cfg(target_os = "macos")]
#![allow(clippy::expect_used, clippy::unwrap_used)] // test harness

use parliq_audio::mel::{MelConfig, StatefulMel};
use parliq_core::{AudioFrame, ReleaseFence, SampleIndex, Transcript};
use parliq_coreml::nemotron::NemotronEngine;
use parliq_coreml::{ComputeUnits, CoreMlModel, DType, Tensor};
use parliq_engine::{BiasContext, CancelToken, InferencePriority, SpeechEngine};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::time::Instant;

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

/// `say` → 16 kHz mono WAV, exactly as `xtask perf long-take` makes it.
fn say(name: &str, dir: &Path) -> (Vec<f32>, String) {
    let script = repo().join(format!("fixtures/e2e/long/{name}.txt"));
    let wav = dir.join(format!("say-{name}.wav"));
    let ok = Command::new("say")
        .args(["-v", "Samantha", "-r", "150", "-f"])
        .arg(&script)
        .args(["--file-format=WAVE", "--data-format=LEI16@16000", "-o"])
        .arg(&wav)
        .status()
        .unwrap()
        .success();
    assert!(ok, "say failed");
    let text = std::fs::read_to_string(&script).unwrap();
    (parliq_audio::wav::read_mono_16k(&wav).unwrap(), text)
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

fn fence(end: usize) -> ReleaseFence {
    ReleaseFence {
        key_up_sample: SampleIndex(end as u64),
        fence_sample: SampleIndex(end as u64),
        key_up_host_ns: 0,
        extended_for_speech: false,
    }
}

/// One live session fed in pushes of `sizes` (cycled); returns the transcript and the time
/// `finalize` took (the engine's share of release-to-text).
fn live(engine: &Rc<NemotronEngine>, audio: &[f32], sizes: &[usize]) -> (Transcript, f64) {
    let mut s = engine
        .clone()
        .begin_session(BiasContext::default(), InferencePriority::Dictation)
        .unwrap();
    s.push_lead_in().unwrap();
    let (mut i, mut k) = (0, 0);
    while i < audio.len() {
        let n = sizes[k % sizes.len()].min(audio.len() - i);
        s.push(AudioFrame {
            start: SampleIndex(i as u64),
            samples: &audio[i..i + n],
        })
        .unwrap();
        i += n;
        k += 1;
    }
    let t = Instant::now();
    let tr = s.finalize(fence(audio.len())).unwrap();
    (tr, t.elapsed().as_secs_f64() * 1e3)
}

fn pct(v: &[f64], p: f64) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    s[((s.len() - 1) as f64 * p).round() as usize]
}

// Protects 05 §6 / AC-9.2 and 03 acceptance 6c on long takes: incremental output equals
// the whole-clip decode word for word (timings included) whatever the push size, with the
// 160 ms zero lead-in on both paths; and the M2 exit criterion in-process: `finalize` on a
// 120 s take costs about what it costs on a 5 s take (only the tail is left at release).
#[test]
#[ignore = "needs the pinned Core ML models and `say` (mini-m4)"]
fn long_takes_live_equals_batch_and_finalize_is_flat() {
    const ROUNDS: usize = 7;
    let tmp = std::env::temp_dir().join(format!("parliq-long-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let engine = Rc::new(NemotronEngine::load(&models().join("nemotron-en"), 160).unwrap());
    engine.prewarm().unwrap();
    let mut record = serde_json::Map::new();
    let mut p50 = Vec::new();
    for name in ["5s", "30s", "120s"] {
        let (audio, script) = say(name, &tmp);
        let batch = engine
            .transcribe_batch(
                &audio,
                &BiasContext::default(),
                InferencePriority::Dictation,
                &CancelToken::default(),
            )
            .unwrap();
        let e = wer(&script, &batch.text);
        eprintln!(
            "{name}: {:.1} s, WER {e:.3}\n  {}",
            audio.len() as f64 / 16e3,
            batch.text
        );
        assert!(e <= 0.08, "{name}: WER {e:.3}");
        // The first word is never lost (AGENTS.md): `say` speaks from the take's first ms.
        assert_eq!(words(&batch.text).first(), words(&script).first(), "{name}");
        // 10 ms like ingress, one chunk + 7 samples, and an irregular mix.
        for sizes in [&[160usize][..], &[17_927], &[1, 4_099, 480, 31_000, 77]] {
            let (t, _) = live(&engine, &audio, sizes);
            assert_eq!(t.text, batch.text, "{name} pushes {sizes:?}");
            assert_eq!(t.words, batch.words, "{name} pushes {sizes:?}");
        }
        let mut fin = Vec::new();
        for _ in 0..ROUNDS {
            fin.push(live(&engine, &audio, &[160]).1);
        }
        let m = pct(&fin, 0.5);
        p50.push(m);
        record.insert(
            name.into(),
            serde_json::json!({
                "audio_s": audio.len() as f64 / 16e3,
                "words": words(&batch.text).len(),
                "wer_vs_script": e,
                "finalize_ms_p50": m,
                "finalize_ms_min": pct(&fin, 0.0),
                "finalize_ms_max": pct(&fin, 1.0),
                "rounds": ROUNDS,
                "live_equals_batch": true,
                "stats_batch": format!("{:?}", batch.stats),
                // The mel front end's share per 1120 ms chunk (05 §2.1's < 0.4 ms target).
                "frontend_ms_per_chunk": batch.stats.frontend_us.unwrap_or(0) as f64
                    / 1e3
                    / (batch.stats.encoder_frames.unwrap_or(14) as f64 / 14.0),
            }),
        );
    }
    let out = serde_json::to_string_pretty(&record).unwrap();
    eprintln!("{out}");
    if let Some(p) = std::env::var_os("PARLIQ_LONG_OUT") {
        std::fs::write(p, &out).unwrap();
    }
    // Flat: the same tail work at release, whatever came before (same bound as perf).
    let slack = 25f64.max(0.25 * p50[0]);
    assert!(p50[2] <= p50[0] + slack, "finalize p50 {p50:?}");
}

// Protects 05 §2.1's front end swap: on interior frames (no chunk edge in the window) the
// portable mel agrees with the bundled FP16 Core ML preprocessor it replaces, within FP16
// rounding of log-mel (the < 1e-4 parity rule is checked against an f64 reference in
// parliq-audio; this catches a wrong filterbank, window or scaling on real speech).
#[test]
#[ignore = "needs the pinned Core ML models (mini-m4)"]
fn mel_agrees_with_coreml_preprocessor() {
    let audio = parliq_audio::wav::read_mono_16k(&models().join("fixtures/s1-en.wav")).unwrap();
    let pre = CoreMlModel::load(
        &models().join("nemotron-en/nemotron_coreml_1120ms/preprocessor.mlmodelc"),
        ComputeUnits::CpuAndNeuralEngine,
    )
    .unwrap();
    let n = 17_920;
    let (mut worst, mut sum, mut count) = (0f32, 0f64, 0usize);
    for chunk in audio.chunks_exact(n).take(4) {
        let a = Tensor::zeros(&[1, n], DType::F32).unwrap();
        a.write_f32(chunk).unwrap();
        let len = Tensor::zeros(&[1], DType::I32).unwrap();
        len.write_i32(&[n as i32]).unwrap();
        let out = pre
            .predict(&[("audio", &a), ("audio_length", &len)])
            .unwrap();
        let t = out.get("mel").unwrap();
        let frames = *t.shape().last().unwrap();
        let theirs = t.to_f32_vec().unwrap(); // [1, 128, frames]
        // The preprocessor saw this chunk as a whole clip; so does a fresh stream.
        let mut m = StatefulMel::new(MelConfig::nemo_128());
        let mut ours = Vec::new();
        m.push(chunk, &mut ours);
        // Frames whose window lies inside the chunk: m*160 + 256 <= n.
        let inner = (n - 256) / 160 + 1;
        for f in 2..inner {
            for b in 0..128 {
                let (x, y) = (ours[f * 128 + b], theirs[b * frames + f]);
                // FP16 can't resolve tiny powers; compare where the bin has energy.
                if y > -12.0 {
                    let d = (x - y).abs();
                    worst = worst.max(d);
                    sum += f64::from(d);
                    count += 1;
                }
            }
        }
    }
    let mean = sum / count as f64;
    eprintln!(
        "mel vs Core ML FP16 preprocessor: max |Δ| {worst}, mean |Δ| {mean:.5} over {count} bins"
    );
    assert!(mean < 0.02 && worst < 0.5, "max {worst}, mean {mean}");
}

// Protects 05 §5.2's terminal rule and S4 gate 3 (synthetic arm; the real gate is the 20
// rapid-release clips on the M1 Pro): releases cut mid-speech, with no fence tail, at 50
// points. Against a full extra chunk of silence, the default trailing silence never changes
// a word; at most it leaves out the one word the cut went through. Records, per silence,
// changed endings and how often the tail spilled into a second release chunk
// (PARLIQ_TRAIL_OUT=<file> writes the JSON).
#[test]
#[ignore = "needs the pinned Core ML models and `say` (mini-m4)"]
fn trailing_silence_on_mid_speech_cuts() {
    let tmp = std::env::temp_dir().join(format!("parliq-trail-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let mut engine = NemotronEngine::load(&models().join("nemotron-en"), 160).unwrap();
    engine.prewarm().unwrap();
    let (a30, _) = say("30s", &tmp);
    let (a120, _) = say("120s", &tmp);
    // Cuts every 0.93 s through the 30 s take and through 20–40 s of the 120 s take.
    let mut cuts: Vec<&[f32]> = Vec::new();
    let mut t = 2.0;
    while t < 28.0 {
        cuts.push(&a30[..(t * 16_000.0) as usize]);
        t += 0.93;
    }
    let mut t = 20.0;
    while t < 40.0 {
        cuts.push(&a120[..(t * 16_000.0) as usize]);
        t += 0.93;
    }
    let run = |e: &NemotronEngine, x: &[f32]| {
        e.transcribe_batch(
            x,
            &BiasContext::default(),
            InferencePriority::Dictation,
            &CancelToken::default(),
        )
        .unwrap()
    };
    engine.set_trailing_silence_ms(1_120);
    let reference: Vec<Transcript> = cuts.iter().map(|x| run(&engine, x)).collect();
    let chunk = 17_920usize;
    let mut record = serde_json::Map::new();
    let mut default_changed = Vec::new();
    for ms in [0u32, 160, 320, 640] {
        engine.set_trailing_silence_ms(ms);
        let (mut last_word_changed, mut text_changed, mut two_chunks) = (0, 0, 0);
        for (x, r) in cuts.iter().zip(&reference) {
            let t = run(&engine, x);
            let stream = x.len() + 2_560;
            let tail = stream % chunk;
            if tail + ms as usize * 16 > chunk {
                two_chunks += 1;
            }
            let (a, b) = (words(&t.text), words(&r.text));
            if a.last() != b.last() {
                last_word_changed += 1;
                let only_the_cut_word = a.len() + 1 == b.len() && b.starts_with(&a);
                if ms == super_default() && !only_the_cut_word {
                    let tail = |w: &[String]| w[w.len().saturating_sub(4)..].join(" ");
                    default_changed.push(format!("{} | {}", tail(&a), tail(&b)));
                }
            }
            if a != b {
                text_changed += 1;
            }
        }
        eprintln!(
            "{ms:4} ms: last word changed {last_word_changed}/{n}, text changed {text_changed}/{n}, \
             second release chunk {two_chunks}/{n}",
            n = cuts.len()
        );
        record.insert(
            format!("{ms}ms"),
            serde_json::json!({
                "cuts": cuts.len(),
                "last_word_changed_vs_1120ms": last_word_changed,
                "text_changed_vs_1120ms": text_changed,
                "second_release_chunk": two_chunks,
            }),
        );
    }
    let out = serde_json::to_string_pretty(&record).unwrap();
    eprintln!("{out}");
    if let Some(p) = std::env::var_os("PARLIQ_TRAIL_OUT") {
        std::fs::write(p, &out).unwrap();
    }
    assert!(default_changed.is_empty(), "{default_changed:#?}");
}

fn super_default() -> u32 {
    parliq_coreml::nemotron::TRAILING_SILENCE_MS
}

// Protects S4's 15-minute latched take (03 test 6 / 10 #10) on the engine side: the 120 s
// script eight times over (~15.5 min) streams in 10 ms pushes to the same words as the
// whole-clip decode, word ranges stay inside the take, and the timeline doesn't drift: every
// repetition starts on the same chunk phase (the period is a whole number of 1120 ms
// chunks), so from the second one on its first word must land at exactly the same offset
// (a frame-derived start moves with the chunk phase, by up to ~0.5 s, never with time).
// finalize still costs what it costs on a short take.
#[test]
#[ignore = "needs the pinned Core ML models and `say` (mini-m4)"]
fn fifteen_minute_take_keeps_the_timeline() {
    const REPS: usize = 8;
    let tmp = std::env::temp_dir().join(format!("parliq-15m-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    let engine = Rc::new(NemotronEngine::load(&models().join("nemotron-en"), 160).unwrap());
    engine.prewarm().unwrap();
    let (one, script) = say("120s", &tmp);
    // About a second of silence before each repetition, like a pause in a latched take,
    // sized so the period is a whole number of chunks.
    let lead = 16_000 + (17_920 - (16_000 + one.len()) % 17_920) % 17_920;
    let mut gap = vec![0.0f32; lead];
    gap.extend_from_slice(&one);
    let period = gap.len();
    assert_eq!(period % 17_920, 0);
    let audio: Vec<f32> = gap.iter().copied().cycle().take(period * REPS).collect();
    let t0 = Instant::now();
    let batch = engine
        .transcribe_batch(
            &audio,
            &BiasContext::default(),
            InferencePriority::Dictation,
            &CancelToken::default(),
        )
        .unwrap();
    let batch_ms = t0.elapsed().as_secs_f64() * 1e3;
    let (live_t, fin_ms) = live(&engine, &audio, &[160]);
    assert_eq!(live_t.text, batch.text);
    assert_eq!(live_t.words, batch.words);
    let w = &batch.words;
    for r in w.iter().filter_map(|x| x.samples.clone()) {
        assert!(r.start <= r.end && r.end.0 <= audio.len() as u64);
    }
    // The script's first word starts each repetition, `lead` samples in.
    let first = words(&script)[0].clone();
    let starts: Vec<u64> = w
        .iter()
        .filter(|x| words(&x.text).first() == Some(&first))
        .filter_map(|x| x.samples.clone().map(|r| r.start.0))
        .collect();
    let mut drift = Vec::new();
    for k in 0..REPS {
        let want = (k * period + lead) as i64;
        let got = starts
            .iter()
            .map(|&s| s as i64)
            .min_by_key(|s| (s - want).abs())
            .unwrap();
        drift.push(got - want);
    }
    let later = &drift[1..];
    let spread = later.iter().max().unwrap() - later.iter().min().unwrap();
    let e = wer(&script.repeat(REPS), &batch.text);
    eprintln!(
        "15 min: {:.1} s audio, batch {batch_ms:.0} ms, finalize {fin_ms:.1} ms, WER {e:.3}, \
         first-word offsets vs expected (samples) {drift:?}",
        audio.len() as f64 / 16e3
    );
    if let Some(p) = std::env::var_os("PARLIQ_15M_OUT") {
        let rec = serde_json::json!({
            "audio_s": audio.len() as f64 / 16e3, "batch_ms": batch_ms, "finalize_ms": fin_ms,
            "wer_vs_script": e, "first_word_offset_samples": drift, "words": w.len(),
            "live_equals_batch": true, "stats_batch": format!("{:?}", batch.stats),
        });
        std::fs::write(p, serde_json::to_string_pretty(&rec).unwrap()).unwrap();
    }
    assert!(e <= 0.08, "WER {e}");
    assert_eq!(spread, 0, "offsets {drift:?}");
    assert!(fin_ms < 60.0, "finalize {fin_ms} ms");
}
