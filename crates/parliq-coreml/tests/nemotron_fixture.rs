//! The M1 engine on the S1 fixture (needs the pinned models from `bench/spikes/s1-run.sh` and
//! `decoder.parliq-bin` + `decoder-golden.json` from `tools/convert/decoder_bin.py` in
//! `~/parliq-models/nemotron-en/`; run on mini-m4 with
//! `cargo test --release -p parliq-coreml --test nemotron_fixture -- --ignored --nocapture`).
//! Set `PARLIQ_S2B_OUT=<file>` to write the S2b decoder record. Without the converted pack
//! (it isn't in the model catalog), the parts that need it are skipped with a printed line.
#![cfg(target_os = "macos")]
#![allow(clippy::expect_used, clippy::unwrap_used)] // test harness

use parliq_core::{AudioFrame, ReleaseFence, SampleIndex};
use parliq_coreml::accelerate::accelerate_runner;
use parliq_coreml::nemotron::{
    CoreMlStepRunner, DECODER_BIN, DecoderKind, EncodedTake, NemotronEngine, StepModels,
};
use parliq_decode::{
    CpuDecoderRunner, DecodeError, DecodedPiece, DecoderRunner, DecoderScratch, DecoderSpec,
    DecoderState, DecoderWeights, LstmState, decode_transducer_chunk,
};
use parliq_engine::{BiasContext, CancelToken, InferencePriority, SpeechEngine};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

const REFERENCE: &str = "Parliq listens while you hold the key and pastes the text when you let go. \
    The first word is never lost, and every edit is checked before it reaches the screen. It all runs locally.";

fn root() -> PathBuf {
    std::env::var_os("PARLIQ_MODELS")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("parliq-models")
        })
}

/// The locally converted dev files in `dir` (not part of the model catalog): true when all of
/// `files` exist, else one printed line naming what's missing and how to build it.
fn converted(dir: &Path, files: &[&str], what: &str) -> bool {
    let missing: Vec<&str> = files
        .iter()
        .copied()
        .filter(|f| !dir.join(f).exists())
        .collect();
    if missing.is_empty() {
        return true;
    }
    eprintln!(
        "skipped {what}: {} missing in {} (dev-only; build with tools/convert/decoder_bin.py \
         --out decoder.parliq-bin --golden decoder-golden.json, see tools/convert/README.md)",
        missing.join(" and "),
        dir.display()
    );
    false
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

// Protects S2b (M1 engine matches the S1-qualified output: WER ≤ S1's 2.9% + one word; the
// Accelerate and portable decoders give the Core ML decoder's transcript) and 03 acceptance 6c in part (the
// same take decodes identically whatever the push size).
#[test]
#[ignore = "needs the pinned Core ML models (mini-m4)"]
fn fixture_transcribes_and_push_size_does_not_change_output() {
    let root = root();
    let audio = parliq_audio::wav::read_mono_16k(&root.join("fixtures/s1-en.wav")).unwrap();
    let engine = Rc::new(NemotronEngine::load(&root.join("nemotron-en"), 160).unwrap());
    assert_eq!(engine.decoder_kind(), DecoderKind::CoreMlStep);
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

    // The decoders over decoder.parliq-bin give the same transcript; a word may land up to
    // two encoder frames apart where Core ML's FP16 joint has a near-tie between blank and
    // the token (s2b_decoder_parity_and_speed checks the tie).
    let kinds = if converted(
        &root.join("nemotron-en"),
        &[DECODER_BIN],
        "the Accelerate and portable decoder comparison",
    ) {
        &[DecoderKind::Accelerate, DecoderKind::Cpu][..]
    } else {
        &[]
    };
    for &kind in kinds {
        let other = NemotronEngine::load_with(&root.join("nemotron-en"), 160, kind)
            .unwrap()
            .transcribe_batch(
                &audio,
                &BiasContext::default(),
                InferencePriority::Dictation,
                &CancelToken::default(),
            )
            .unwrap();
        assert_eq!(other.text, batch.text, "{kind:?}");
        for (a, b) in other.words.iter().zip(&batch.words) {
            let (a, b) = (a.samples.clone().unwrap(), b.samples.clone().unwrap());
            assert!(
                a.start.0.abs_diff(b.start.0) <= 2 * 1280 && a.end.0.abs_diff(b.end.0) <= 2 * 1280,
                "{kind:?}: {a:?} vs {b:?}"
            );
        }
    }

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

/// Records every joint's logits and times every call.
struct Probe<'a> {
    inner: &'a mut dyn DecoderRunner,
    logits: Vec<Vec<f32>>,
    pred_us: Vec<f64>,
    joint_us: Vec<f64>,
    chunk_us: Vec<f64>,
}

impl<'a> Probe<'a> {
    fn new(inner: &'a mut dyn DecoderRunner) -> Self {
        Self {
            inner,
            logits: Vec::new(),
            pred_us: Vec::new(),
            joint_us: Vec::new(),
            chunk_us: Vec::new(),
        }
    }
}

impl DecoderRunner for Probe<'_> {
    fn spec(&self) -> &DecoderSpec {
        self.inner.spec()
    }

    fn step_predictor(
        &mut self,
        token_id: u32,
        state: &mut LstmState,
        pred_out: &mut [f32],
    ) -> Result<(), DecodeError> {
        let t = Instant::now();
        self.inner.step_predictor(token_id, state, pred_out)?;
        self.pred_us.push(t.elapsed().as_secs_f64() * 1e6);
        Ok(())
    }

    fn step_joint(
        &mut self,
        enc_t: &[f32],
        pred_out: &[f32],
        logits_out: &mut [f32],
    ) -> Result<(), DecodeError> {
        let t = Instant::now();
        self.inner.step_joint(enc_t, pred_out, logits_out)?;
        self.joint_us.push(t.elapsed().as_secs_f64() * 1e6);
        self.logits.push(logits_out.to_vec());
        Ok(())
    }

    fn begin_chunk(&mut self, enc_frames: &[f32], t_len: usize) -> Result<(), DecodeError> {
        let t = Instant::now();
        self.inner.begin_chunk(enc_frames, t_len)?;
        self.chunk_us.push(t.elapsed().as_secs_f64() * 1e6);
        Ok(())
    }
}

/// Greedy decode of the take chunk by chunk (blank prime included), like one engine session.
fn decode(
    runner: &mut dyn DecoderRunner,
    eng: &NemotronEngine,
    enc: &EncodedTake,
) -> Vec<DecodedPiece> {
    let dim = eng.decoder_spec().enc_dim;
    let mut state = DecoderState::start(runner).unwrap();
    let mut scratch = DecoderScratch::new(eng.decoder_spec());
    let mut out = Vec::new();
    let mut base = 0usize;
    for &n in &enc.chunks {
        decode_transducer_chunk(
            runner,
            eng.tokenizer(),
            &enc.frames[base * dim..(base + n) * dim],
            n,
            base as u32,
            &mut state,
            &mut scratch,
            &mut out,
        )
        .unwrap();
        base += n;
    }
    out
}

fn pct(v: &[f64], p: f64) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    s[((s.len() - 1) as f64 * p).round() as usize]
}

fn argmax(l: &[f32]) -> usize {
    l.iter()
        .enumerate()
        .max_by(|p, q| p.1.total_cmp(q.1))
        .map_or(0, |m| m.0)
}

/// Joint calls the two paths made on identical inputs: up to and including the first call
/// where their decisions differ (after it, the paths step through different frames).
fn comparable(a: &[Vec<f32>], b: &[Vec<f32>]) -> usize {
    a.iter()
        .zip(b)
        .position(|(x, y)| argmax(x) != argmax(y))
        .map_or(a.len().min(b.len()), |i| i + 1)
}

/// Top-2 gap of one joint call's logits.
fn margin(l: &[f32]) -> f32 {
    let (mut a, mut b) = (f32::MIN, f32::MIN);
    for &x in l {
        if x > a {
            b = a;
            a = x;
        } else if x > b {
            b = x;
        }
    }
    a - b
}

fn max_abs(a: &[Vec<f32>], b: &[Vec<f32>]) -> f32 {
    a.iter()
        .zip(b)
        .flat_map(|(x, y)| x.iter().zip(y).map(|(p, q)| (p - q).abs()))
        .fold(0.0, f32::max)
}

/// Largest |Δ| on the logit `b` picks, per joint call (the value that decides the token).
fn max_abs_on_winner(a: &[Vec<f32>], b: &[Vec<f32>]) -> f32 {
    a.iter()
        .zip(b)
        .map(|(x, y)| {
            let w = y
                .iter()
                .enumerate()
                .max_by(|p, q| p.1.total_cmp(q.1))
                .map_or(0, |m| m.0);
            (x[w] - y[w]).abs()
        })
        .fold(0.0, f32::max)
}

/// Smallest gap between the best and second-best logit over a path's joint calls.
fn min_margin(logits: &[Vec<f32>]) -> f32 {
    logits
        .iter()
        .map(|l| {
            let (mut a, mut b) = (f32::MIN, f32::MIN);
            for &x in l {
                if x > a {
                    b = a;
                    a = x;
                } else if x > b {
                    b = x;
                }
            }
            a - b
        })
        .fold(f32::MAX, f32::min)
}

/// Worst error relative to max(1, |x|) against the float64 PyTorch golden, as (state, logits).
fn golden_err(runner: &mut dyn DecoderRunner, golden: &serde_json::Value) -> (f32, f32) {
    let spec = runner.spec().clone();
    let n = spec.lstm_layers * spec.pred_dim;
    let mut st = LstmState {
        h: vec![0.0; n],
        c: vec![0.0; n],
    };
    let mut pred = vec![0.0; spec.pred_dim];
    let mut logits = vec![0.0; spec.logits_len()];
    let v = |s: &serde_json::Value, k: &str| -> Vec<f32> {
        s[k].as_array()
            .unwrap()
            .iter()
            .map(|x| x.as_f64().unwrap() as f32)
            .collect()
    };
    let rel = |a: &[f32], b: &[f32]| {
        a.iter()
            .zip(b)
            .map(|(x, y)| (x - y).abs() / y.abs().max(1.0))
            .fold(0.0f32, f32::max)
    };
    let (mut se, mut le) = (0.0f32, 0.0f32);
    for s in golden["steps"].as_array().unwrap() {
        let tok = s["token"].as_u64().unwrap() as u32;
        runner.step_predictor(tok, &mut st, &mut pred).unwrap();
        runner.step_joint(&v(s, "enc"), &pred, &mut logits).unwrap();
        se = se
            .max(rel(&pred, &v(s, "pred_out")))
            .max(rel(&st.h, &v(s, "h")))
            .max(rel(&st.c, &v(s, "c")));
        le = le.max(rel(&logits, &v(s, "logits")));
    }
    (se, le)
}

// Protects S2b decoder parity: on identical encoder frames of the S1 fixture, the Accelerate and
// portable runners emit exactly the Core ML split decoder's token sequence; both match the
// float64 PyTorch golden; and the per-step and per-take decode times are recorded.
#[test]
#[ignore = "needs the pinned Core ML models and decoder.parliq-bin (mini-m4)"]
fn s2b_decoder_parity_and_speed() {
    const RUNS: usize = 40;
    const PROBE_ROUNDS: usize = 10;
    let root = root();
    let dir = root.join("nemotron-en");
    if !converted(
        &dir,
        &[DECODER_BIN, "decoder-golden.json"],
        "s2b_decoder_parity_and_speed",
    ) {
        return;
    }
    let audio = parliq_audio::wav::read_mono_16k(&root.join("fixtures/s1-en.wav")).unwrap();
    let eng = NemotronEngine::load_with(&dir, 160, DecoderKind::CoreMlStep).unwrap();
    let enc = eng.encode_batch(&audio).unwrap();
    let spec = eng.decoder_spec().clone();
    let weights = Arc::new(DecoderWeights::load(&dir.join(DECODER_BIN)).unwrap());

    let golden: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("decoder-golden.json")).unwrap())
            .unwrap();
    // Same bound and reasoning as parliq-decode's cpu_runner_matches_pytorch_golden.
    let (acc_s, acc_l) = golden_err(&mut accelerate_runner(weights.clone()), &golden);
    let (cpu_s, cpu_l) = golden_err(&mut CpuDecoderRunner::new(weights.clone()), &golden);
    eprintln!("golden: accelerate {acc_s:e}/{acc_l:e}, cpu {cpu_s:e}/{cpu_l:e}");
    assert!(acc_s < 1e-5 && acc_l < 1e-5 && cpu_s < 1e-5 && cpu_l < 1e-5);

    let step_models = Rc::new(StepModels::load(&dir.join("nemotron_coreml_1120ms")).unwrap());
    let mut runners: Vec<(&str, Box<dyn DecoderRunner>)> = vec![
        (
            "coreml_step",
            Box::new(CoreMlStepRunner::new(step_models, spec.clone()).unwrap()),
        ),
        ("accelerate", Box::new(accelerate_runner(weights.clone()))),
        ("cpu", Box::new(CpuDecoderRunner::new(weights.clone()))),
    ];
    let mut paths = Vec::new();
    let mut timing = serde_json::Map::new();
    // Rounds interleave the runners so load from other processes on the host hits all three.
    let mut samples: Vec<[Vec<f64>; 4]> = vec![Default::default(); runners.len()];
    for (name, runner) in &mut runners {
        decode(runner.as_mut(), &eng, &enc); // warm-up
        let mut probe = Probe::new(runner.as_mut());
        let pieces = decode(&mut probe, &eng, &enc);
        paths.push((*name, pieces, probe.logits));
    }
    for round in 0..RUNS {
        for (i, (name, runner)) in runners.iter_mut().enumerate() {
            let t = Instant::now();
            let p = decode(runner.as_mut(), &eng, &enc);
            samples[i][0].push(t.elapsed().as_secs_f64() * 1e3);
            assert_eq!(p, paths[i].1, "{name} is not deterministic");
            if round < PROBE_ROUNDS {
                let mut probe = Probe::new(runner.as_mut());
                decode(&mut probe, &eng, &enc);
                samples[i][1].extend(probe.pred_us);
                samples[i][2].extend(probe.joint_us);
                samples[i][3].extend(probe.chunk_us);
            }
        }
    }
    for ((name, _), [take_ms, pred_us, joint_us, chunk_us]) in runners.iter().zip(&samples) {
        timing.insert(
            (*name).into(),
            serde_json::json!({
                "predictor_calls_per_take": pred_us.len() / PROBE_ROUNDS,
                "joint_calls_per_take": joint_us.len() / PROBE_ROUNDS,
                "predictor_us_p50": pct(pred_us, 0.5),
                "predictor_us_p90": pct(pred_us, 0.9),
                "joint_us_p50": pct(joint_us, 0.5),
                "joint_us_p90": pct(joint_us, 0.9),
                "begin_chunk_us_p50": pct(chunk_us, 0.5),
                "take_decode_ms_p50": pct(take_ms, 0.5),
                "take_decode_ms_min": pct(take_ms, 0.0),
                "take_decode_ms_max": pct(take_ms, 1.0),
            }),
        );
    }
    let ids = |p: &[DecodedPiece]| p.iter().map(|x| x.id).collect::<Vec<_>>();
    let (core, acc, cpu) = (&paths[0], &paths[1], &paths[2]);
    assert!(!core.1.is_empty());
    assert_eq!(
        ids(&acc.1),
        ids(&core.1),
        "accelerate tokens differ from Core ML"
    );
    assert_eq!(ids(&cpu.1), ids(&core.1), "cpu tokens differ from Core ML");
    // Logits are compared on identical inputs only. A path split is allowed only on an FP16
    // near-tie of Core ML's joint (the token then lands a frame or two apart, same ids).
    let n_ac = comparable(&acc.2, &core.2);
    let n_cc = comparable(&cpu.2, &core.2);
    let split = |n: usize, other: &[Vec<f32>]| {
        (argmax(&other[n - 1]) != argmax(&core.2[n - 1])).then(|| margin(&core.2[n - 1]))
    };
    let (split_ac, split_cc) = (split(n_ac, &acc.2), split(n_cc, &cpu.2));
    for m in [split_ac, split_cc].into_iter().flatten() {
        assert!(
            m < WINNER_TOL_FP16,
            "paths split where Core ML's margin is {m}"
        );
    }
    let acc_cpu = max_abs(&acc.2, &cpu.2);
    let acc_core = max_abs(&acc.2[..n_ac], &core.2[..n_ac]);
    let cpu_core = max_abs(&cpu.2[..n_cc], &core.2[..n_cc]);
    let acc_core_win = max_abs_on_winner(&acc.2[..n_ac], &core.2[..n_ac]);
    let (margin_core, margin_acc) = (min_margin(&core.2), min_margin(&acc.2));
    eprintln!(
        "max |Δlogit|: accelerate-cpu {acc_cpu:e}, accelerate-coreml {acc_core:e}, \
         cpu-coreml {cpu_core:e} ({acc_core_win:e} on the winner); min top-2 margin \
         {margin_core} (Core ML) / {margin_acc} (Accelerate)"
    );
    // FP32 vs FP32 (summation order and vForce vs libm only): bounded like the golden test.
    assert!(acc_cpu < 1e-3, "accelerate vs cpu {acc_cpu}");
    // FP32 vs Core ML's FP16 compute: see LOGIT_TOL_FP16.
    assert!(acc_core < LOGIT_TOL_FP16, "accelerate vs coreml {acc_core}");
    assert!(cpu_core < LOGIT_TOL_FP16, "cpu vs coreml {cpu_core}");
    assert!(
        acc_core_win < WINNER_TOL_FP16,
        "on the winner {acc_core_win}"
    );

    let record = serde_json::json!({
        "fixture": "s1-en.wav",
        "audio_s": audio.len() as f64 / 16_000.0,
        "encoder_frames": enc.t_len,
        "tokens": core.1.len(),
        "token_parity": {"accelerate": true, "cpu": true},
        "golden_rel_err": {
            "accelerate": {"state": acc_s, "logits": acc_l},
            "cpu": {"state": cpu_s, "logits": cpu_l},
        },
        "max_abs_logit_diff": {
            "accelerate_vs_cpu": acc_cpu,
            "accelerate_vs_coreml_step": acc_core,
            "cpu_vs_coreml_step": cpu_core,
            "accelerate_vs_coreml_step_on_winning_logit": acc_core_win,
        },
        "min_top2_margin": {"coreml_step": margin_core, "accelerate": margin_acc},
        "joint_calls_compared": {"accelerate_vs_coreml_step": n_ac, "cpu_vs_coreml_step": n_cc},
        "path_split_at_coreml_margin": {"accelerate": split_ac, "cpu": split_cc},
        "rounds": RUNS,
        "probe_rounds": PROBE_ROUNDS,
        "timing": timing,
    });
    eprintln!("{}", serde_json::to_string_pretty(&record).unwrap());
    if let Some(out) = std::env::var_os("PARLIQ_S2B_OUT") {
        std::fs::write(out, serde_json::to_string_pretty(&record).unwrap()).unwrap();
    }
}

/// Core ML runs the split decoder in FP16: weights, every activation, the logits and the LSTM
/// state it hands back between calls (its `model.mil` casts to fp16 on entry). An FP16 ulp is
/// 2^-5 ≈ 0.03 at |logit| 32–64, each 640/1024-term dot product rounds its partial sums at that
/// scale, and the state error re-enters every step. On the fixture the largest gap was 0.99
/// (on a far-from-winning logit) and 0.19 on the logit that won; these bounds keep a 2x margin.
/// The gate itself is the exact token equality above.
const LOGIT_TOL_FP16: f32 = 2.0;
const WINNER_TOL_FP16: f32 = 0.4;
