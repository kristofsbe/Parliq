//! 12 §S2c on desk-1: custom-term recall and false insertions, decoder biasing vs
//! cleanup-side vocabulary, over `bench/spikes/s2c/clips.json`.
//!
//! `s2c <model-root> <clips.json> <wav-dir> <out.json>`
//!
//! Every clip is decoded once per configuration (baseline, then shadow-trie variants);
//! each transcript is also cleaned (Light) with the terms alone (S5 recase + S6 snap) and
//! with their sounds-like spellings (S5 map). A term counts when its canonical or typed
//! spelling appears as whole words, case-insensitively. A false insertion is any term
//! occurrence beyond the reference's count, on any clip.
use parliq_clean::{CleanConfig, CleanInput, Rules, Scratch, Style, Target, clean};
use parliq_core::text::{TermId, TermSpec};
use parliq_decode::BiasConfig;
use parliq_engine::{BiasContext, BiasTerm, CancelToken, InferencePriority, SpeechEngine};
use serde_json::{Value, json};
use std::path::Path;

struct Clip {
    id: String,
    set: String,
    text: String,
    pcm: Vec<f32>,
}

fn norm(s: &str) -> String {
    let t: String = s
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    format!(" {} ", t.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn count(text: &str, forms: &[String]) -> usize {
    let t = norm(text);
    forms.iter().map(|f| t.matches(f.as_str()).count()).sum()
}

#[derive(Default, Clone, Copy)]
struct Score {
    hits: usize,
    total: usize,
    inserted: usize,
    inserted_term_free: usize,
}

fn score(clips: &[Clip], outs: &[String], terms: &[(String, Vec<String>)]) -> (Score, Vec<Value>) {
    let mut s = Score::default();
    let mut misses = Vec::new();
    for (c, out) in clips.iter().zip(outs) {
        for (name, forms) in terms {
            let r = count(&c.text, forms);
            let o = count(out, forms);
            s.total += r;
            s.hits += o.min(r);
            let extra = o.saturating_sub(r);
            s.inserted += extra;
            if c.set == "term_free" {
                s.inserted_term_free += extra;
            }
            if extra > 0 {
                misses.push(json!({"clip": c.id, "inserted": name, "out": out}));
            }
        }
    }
    (s, misses)
}

fn score_json(s: Score) -> Value {
    json!({
        "recall": format!("{}/{}", s.hits, s.total),
        "recall_pct": (s.hits as f64 * 1000.0 / s.total.max(1) as f64).round() / 10.0,
        "false_insertions": s.inserted,
        "false_insertions_term_free": s.inserted_term_free,
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [root, spec, wavs, out_path] = a.as_slice() else {
        return Err("usage: s2c <model-root> <clips.json> <wav-dir> <out.json>".into());
    };
    let spec: Value = serde_json::from_str(&std::fs::read_to_string(spec)?)?;
    let mut specs = Vec::new();
    let mut bias_terms = Vec::new();
    let mut forms = Vec::new();
    for (i, t) in spec["terms"].as_array().ok_or("terms")?.iter().enumerate() {
        let canonical = t["canonical"].as_str().ok_or("canonical")?.to_owned();
        let typed = t["typed"].as_str().map(str::to_owned);
        let sounds: Vec<String> = t["sounds_like"]
            .as_array()
            .map(|v| {
                v.iter()
                    .filter_map(|s| s.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let id = i as u32 + 1;
        specs.push(TermSpec {
            id: TermId(id),
            canonical: canonical.clone(),
            typed: typed.clone(),
            sounds_like: sounds.clone(),
            keep_case: false,
            force_risky: false,
        });
        bias_terms.push(BiasTerm {
            term_id: id,
            canonical: canonical.clone(),
            typed: typed.clone(),
            sounds_like: sounds,
            weight_scale: 1.0,
        });
        let mut f = vec![norm(&canonical)];
        if let Some(t) = &typed {
            f.push(norm(t));
        }
        forms.push((canonical, f));
    }
    let snap_only: Vec<TermSpec> = specs
        .iter()
        .map(|t| TermSpec {
            sounds_like: Vec::new(),
            ..t.clone()
        })
        .collect();
    let (rules_full, _) = Rules::compile(&specs, &[]).map_err(|e| format!("{e:?}"))?;
    let (rules_snap, _) = Rules::compile(&snap_only, &[]).map_err(|e| format!("{e:?}"))?;

    let mut clips = Vec::new();
    for c in spec["clips"].as_array().ok_or("clips")? {
        let id = c["id"].as_str().ok_or("id")?.to_owned();
        let pcm = parliq_audio::wav::read_mono_16k(&Path::new(wavs).join(format!("{id}.wav")))?;
        clips.push(Clip {
            id,
            set: c["set"].as_str().ok_or("set")?.to_owned(),
            text: c["text"].as_str().ok_or("text")?.to_owned(),
            pcm,
        });
    }

    let engine = parliq_ort::OrtNemotronEngine::load(Path::new(root), &Default::default())?;
    engine.prewarm()?;
    let base = BiasConfig::default();
    // `S2C_CONFIGS="name=boost,accept,prune,term_frames,stall_frames,window,rest;…"`
    // replaces the default sweep.
    let custom: Option<Vec<(String, f32, BiasConfig)>> =
        std::env::var("S2C_CONFIGS").ok().map(|s| {
            s.split(';')
                .filter_map(|c| {
                    let (name, v) = c.split_once('=')?;
                    let v: Vec<f32> = v.split(',').filter_map(|x| x.parse().ok()).collect();
                    let cfg = BiasConfig {
                        accept_boost: *v.get(1)?,
                        prune_nats: *v.get(2)?,
                        max_term_frames: *v.get(3)? as u32,
                        max_stall_frames: v.get(4).map_or(base.max_stall_frames, |x| *x as u32),
                        spawn_window_nats: v.get(5).copied().unwrap_or(base.spawn_window_nats),
                        judge_at_rest: v.get(6).is_some_and(|x| *x > 0.0),
                        ..base
                    };
                    Some((name.to_owned(), *v.first()?, cfg))
                })
                .collect()
        });
    let with = |f: fn(&mut BiasConfig)| {
        let mut c = base;
        f(&mut c);
        c
    };
    let configs: Vec<(String, f32, BiasConfig)> = custom.unwrap_or_else(|| {
        vec![
            ("baseline".into(), 0.0, base),
            ("default".into(), 2.5, base),
            ("light_boost2.0".into(), 2.0, base),
            ("strong_boost4.0".into(), 4.0, base),
            ("accept0.5".into(), 2.5, with(|c| c.accept_boost = 0.5)),
            ("accept0.0".into(), 2.5, with(|c| c.accept_boost = 0.0)),
            ("window4.0".into(), 2.5, with(|c| c.spawn_window_nats = 4.0)),
            (
                "no_rest_judge".into(),
                2.5,
                with(|c| c.judge_at_rest = false),
            ),
        ]
    });
    let cfg = CleanConfig::default();
    let mut scratch = Scratch::new();
    let mut results = Vec::new();
    for (name, boost, bias_cfg) in configs {
        engine.set_bias_config(bias_cfg);
        let ctx = BiasContext {
            language: None,
            terms: if boost > 0.0 {
                bias_terms.clone()
            } else {
                Vec::new()
            },
            boost_nats: boost,
        };
        let mut texts = Vec::new();
        let mut snap = Vec::new();
        let mut full = Vec::new();
        let (mut decode_us, mut spawned, mut accepted) = (0u64, 0u32, 0u32);
        let mut off_us = 0u64;
        let mut per_clip = Vec::new();
        let off = BiasContext::default();
        for c in &clips {
            // Three passes interleaved with three unbiased ones; the fastest decode of each
            // counts (desk-1 is shared, so the load moves), the text is identical.
            let mut best: Option<parliq_core::Transcript> = None;
            let mut best_off = u64::MAX;
            for _ in 0..3 {
                let t = engine.transcribe_batch(
                    &c.pcm,
                    &ctx,
                    InferencePriority::LabsBench,
                    &CancelToken::default(),
                )?;
                let o = engine.transcribe_batch(
                    &c.pcm,
                    &off,
                    InferencePriority::LabsBench,
                    &CancelToken::default(),
                )?;
                best_off = best_off.min(o.stats.decode_us.unwrap_or(0));
                if let Some(b) = &best {
                    assert_eq!(b.text, t.text, "{}: decoding is deterministic", c.id);
                }
                if best
                    .as_ref()
                    .is_none_or(|b| t.stats.decode_us < b.stats.decode_us)
                {
                    best = Some(t);
                }
            }
            let t = best.ok_or("no pass")?;
            off_us += best_off;
            decode_us += t.stats.decode_us.unwrap_or(0);
            spawned += t.stats.bias_spawned.unwrap_or(0);
            accepted += t.stats.bias_accepted.unwrap_or(0);
            let mut cleaned = |rules: &Rules| {
                let input = CleanInput {
                    transcript: &t,
                    style: Style::Light,
                    target: Target::Standalone { single_line: false },
                    screen_terms: &[],
                    lists: None,
                };
                clean(&input, rules, &cfg, &mut scratch).text.into_owned()
            };
            let s = cleaned(&rules_snap);
            let f = cleaned(&rules_full);
            per_clip.push(json!({"id": c.id, "raw": t.text, "clean": f,
                                 "decode_us": t.stats.decode_us,
                                 "accepted": t.stats.bias_accepted}));
            texts.push(t.text.clone());
            snap.push(s);
            full.push(f);
        }
        let base_decode = off_us;
        let (raw_s, raw_ins) = score(&clips, &texts, &forms);
        let (snap_s, _) = score(&clips, &snap, &forms);
        let (full_s, full_ins) = score(&clips, &full, &forms);
        println!(
            "{name:22} raw {}/{} ins {} | +snap {}/{} ins {} | +sounds-like {}/{} ins {} | decode {:.0} ms ({:.3}x) spawned {spawned} accepted {accepted}",
            raw_s.hits,
            raw_s.total,
            raw_s.inserted,
            snap_s.hits,
            snap_s.total,
            snap_s.inserted,
            full_s.hits,
            full_s.total,
            full_s.inserted,
            decode_us as f64 / 1e3,
            decode_us as f64 / base_decode.max(1) as f64
        );
        results.push(json!({
            "config": name,
            "boost_nats": boost,
            "bias": {
                "accept_boost": bias_cfg.accept_boost,
                "spawn_window_nats": bias_cfg.spawn_window_nats,
                "max_active": bias_cfg.max_active,
                "max_term_frames": bias_cfg.max_term_frames,
                "prune_nats": bias_cfg.prune_nats,
                "max_stall_frames": bias_cfg.max_stall_frames,
                "judge_at_rest": bias_cfg.judge_at_rest,
            },
            "decoder": score_json(raw_s),
            "decoder_insertions": raw_ins,
            "with_cleanup_terms_only": score_json(snap_s),
            "with_cleanup_sounds_like": score_json(full_s),
            "cleanup_insertions": full_ins,
            "decode_ms": decode_us as f64 / 1e3,
            "decode_ms_unbiased_interleaved": off_us as f64 / 1e3,
            "decode_ratio": decode_us as f64 / base_decode.max(1) as f64,
            "shadows_spawned": spawned,
            "shadows_accepted": accepted,
            "clips": per_clip,
        }));
    }
    let out = json!({
        "spike": "S2c",
        "model": "nemotron-en-ort-1120ms-int8",
        "runtime": parliq_ort::runtime_version(),
        "clips": clips.len(),
        "term_clips": clips.iter().filter(|c| c.set == "terms").count(),
        "term_free_clips": clips.iter().filter(|c| c.set == "term_free").count(),
        "results": results,
    });
    std::fs::write(out_path, serde_json::to_string_pretty(&out)? + "\n")?;
    Ok(())
}
