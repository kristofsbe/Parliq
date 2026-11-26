//! S1 probe (12-spikes.md §S1): load each FluidInference Core ML adapter from pure Rust,
//! transcribe a WAV with a crude greedy decode, and measure what the S1 gate needs.
//!
//! ```text
//! s1_probe describe <model.mlmodelc>...
//! s1_probe run --models <dir> --adapter <id> --wav <16k-mono.wav>
//!              [--ref <text>] [--variant <id>]... [--iters 100] [--language nl-NL]
//!              [--lead-in-ms 0] [--no-cpu-compare] [--units ane|cpu]
//! ```
//!
//! Adapters: `nemotron-en`, `parakeet-unified`, `parakeet-ultra`, `nemotron-ml`.
//! Output is one JSON document on stdout. See bench/spikes/s1.md.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let res = if args.first().map(String::as_str) == Some("summarize") {
        summarize::main(&args[1..])
    } else {
        platform_main()
    };
    if let Err(e) = res {
        eprintln!("s1_probe: {e}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "macos")]
fn platform_main() -> Result<(), Box<dyn std::error::Error>> {
    probe::main()
}

#[cfg(not(target_os = "macos"))]
fn platform_main() -> Result<(), Box<dyn std::error::Error>> {
    Err("describe and run need macOS; only `summarize` runs elsewhere".into())
}

/// `s1_probe summarize <results-dir> <s1-files.txt> <s1-files.sha256>`: condenses one
/// `bench/spikes/s1-run.sh` result directory into the `bench/spikes/s1.json` record.
mod summarize {
    use std::collections::BTreeMap;
    use std::path::Path;

    use serde_json::{Value, json};

    type Res<T> = Result<T, Box<dyn std::error::Error>>;

    const ADAPTERS: [(&str, &str); 4] = [
        ("nemotron-en", "Nemotron EN Day-1 (encoder-v2)"),
        ("parakeet-unified", "Parakeet Unified EN"),
        ("parakeet-ultra", "Parakeet Ultra (nl-BE offline)"),
        ("nemotron-ml", "Nemotron 3.5 Multilingual (nl-BE streaming)"),
    ];

    fn at<'a>(v: &'a Value, path: &[&str]) -> &'a Value {
        path.iter()
            .fold(v, |v, k| v.get(*k).unwrap_or(&Value::Null))
    }

    fn condense(v: &Value) -> Value {
        if v.get("error").is_some() {
            return json!({ "variant": v["variant"], "error": v["error"], "verdict": v["verdict"] });
        }
        let enc = at(v, &["placement", "encoder"]);
        json!({
            "variant": v["variant"],
            "chunk_ms": v["chunk_ms"],
            "kind": v["kind"],
            "prompt_id": v["prompt_id"],
            "verdict": v["verdict"],
            "criteria": v["criteria"],
            "transcript": at(v, &["valid_output", "transcript"]),
            "wer_vs_ref": at(v, &["valid_output", "wer_vs_ref"]),
            "encoder_out_shape": at(v, &["valid_output", "encoder_out_shape"]),
            "encoder_placement": {
                "preferred_ane_op_pct": enc["preferred_ane_op_pct"],
                "preferred_gpu_op_pct": enc["preferred_gpu_op_pct"],
                "preferred_cpu_op_pct": enc["preferred_cpu_op_pct"],
                "ane_cost_weighted_pct": enc["ane_cost_weighted_pct"],
                "ops_with_usage": enc["ops_with_usage"],
                "cpu_ops": enc["cpu_ops"],
            },
            "decoder_placement_cpu_pct": at(v, &["placement", "decoder", "preferred_cpu_op_pct"]),
            "encoder_latency_ms": {
                "iterations": at(v, &["encoder_latency_ms", "iterations"]),
                "p50": at(v, &["encoder_latency_ms", "stats", "p50"]),
                "p95": at(v, &["encoder_latency_ms", "stats", "p95"]),
                "cpu_only_p50": at(v, &["encoder_latency_ms", "cpu_only_p50_ms"]),
                "ane_speedup_vs_cpu": at(v, &["encoder_latency_ms", "ane_speedup_vs_cpu"]),
            },
            "decoder_call_us_p50": at(v, &["transcription_pass", "decoder_call_us", "p50"]),
            "transcription_rtfx": at(v, &["transcription_pass", "rtfx"]),
            "encoder_load_ms": at(v, &["load_ms", "encoder"]),
            "footprint_bytes": {
                "after_load": at(v, &["footprint_bytes", "after_load"]),
                "iter_10": at(v, &["footprint_bytes", "iter_10"]),
                "iter_last": at(v, &["footprint_bytes", "iter_last"]),
                "delta_10_to_last": at(v, &["footprint_bytes", "delta_10_to_last"]),
                "neural_iter_last": at(v, &["footprint_bytes", "neural_iter_last"]),
            },
            "vmmap": {
                "metal_growth_bytes": at(v, &["vmmap", "metal_growth_bytes"]),
                "iosurface_resident_bytes": at(v, &["vmmap", "after_iterations", "iosurface_resident_bytes"]),
            },
        })
    }

    pub fn main(args: &[String]) -> Res<()> {
        let [dir, list, sums] = args else {
            return Err(
                "usage: s1_probe summarize <results-dir> <s1-files.txt> <s1-files.sha256>".into(),
            );
        };
        let dir = Path::new(dir);
        let mut hashes = BTreeMap::new();
        for line in std::fs::read_to_string(sums)?.lines() {
            if let Some((h, p)) = line.split_once("  ") {
                hashes.insert(p.to_owned(), h.to_owned());
            }
        }
        // local-dir -> (repo, commit, files)
        let mut pins: BTreeMap<String, (String, String, Vec<Value>)> = BTreeMap::new();
        for line in std::fs::read_to_string(list)?.lines() {
            let f: Vec<&str> = line.split_whitespace().collect();
            if let [local, repo, commit, size, path] = f.as_slice() {
                if local.starts_with('#') {
                    continue;
                }
                let e = pins
                    .entry((*local).to_owned())
                    .or_insert_with(|| ((*repo).to_owned(), (*commit).to_owned(), Vec::new()));
                e.2.push(json!({
                    "path": path,
                    "size": size.parse::<u64>().ok(),
                    "sha256": hashes.get(&format!("{local}/{path}")),
                }));
            }
        }
        let mut host = Value::Null;
        let mut adapters = Vec::new();
        for (id, name) in ADAPTERS {
            let raw_path = dir.join(format!("{id}.json"));
            let raw: Value = match std::fs::read(&raw_path) {
                Ok(b) => serde_json::from_slice(&b)?,
                Err(_) => json!({ "variants": [], "error": "not run" }),
            };
            if host.is_null() {
                host = raw["host"].clone();
            }
            let variants: Vec<Value> = raw["variants"]
                .as_array()
                .map(|v| v.iter().map(condense).collect())
                .unwrap_or_default();
            let verdicts: Vec<&str> = variants
                .iter()
                .filter_map(|v| v["verdict"].as_str())
                .collect();
            let (repo, commit, files) = pins.get(id).cloned().unwrap_or_default();
            adapters.push(json!({
                "id": id,
                "name": name,
                "hf_repo": repo,
                "hf_commit": commit,
                "files": files,
                "input": raw["input"],
                "variants": variants,
                "variants_passing": verdicts.iter().filter(|v| v.ends_with("pass")).count(),
                "variants_total": verdicts.len(),
                "raw": raw_path.file_name().and_then(|n| n.to_str()),
            }));
        }
        let gate = host["gate_host"].as_bool().unwrap_or(false);
        let doc = json!({
            "spike": "S1",
            "status": if gate { "gate" } else { "preliminary (not a gate: ANE gates run on the M1 Pro)" },
            "results_dir": dir.file_name().and_then(|n| n.to_str()),
            "host": host,
            "adapters": adapters,
        });
        println!("{}", serde_json::to_string_pretty(&doc)?);
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod probe {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{Duration, Instant};

    use parliq_coreml::footprint::{self, Footprint};
    use parliq_coreml::{
        ComputeUnits, CoreMlModel, DType, FeatureInfo, ModelIo, Placement, Tensor, compute_plan,
    };
    use serde_json::{Value, json};

    type Res<T> = Result<T, Box<dyn std::error::Error>>;

    const PLAN_TIMEOUT: Duration = Duration::from_secs(600);
    const SAMPLE_RATE: usize = 16_000;
    const HOP: usize = 160;
    const MAX_SYMBOLS_PER_STEP: usize = 10;
    const CPU_COMPARE_ITERS: usize = 10;

    // ---------------------------------------------------------------- arguments

    struct RunArgs {
        models: PathBuf,
        adapter: String,
        wav: PathBuf,
        reference: Option<String>,
        variants: Vec<String>,
        iters: usize,
        language: String,
        lead_in_ms: usize,
        cpu_compare: bool,
        units: ComputeUnits,
    }

    fn parse_run(args: &[String]) -> Res<RunArgs> {
        let mut r = RunArgs {
            models: PathBuf::new(),
            adapter: String::new(),
            wav: PathBuf::new(),
            reference: None,
            variants: Vec::new(),
            iters: 100,
            language: "nl-NL".to_owned(),
            lead_in_ms: 0,
            cpu_compare: true,
            units: ComputeUnits::CpuAndNeuralEngine,
        };
        let mut it = args.iter();
        while let Some(a) = it.next() {
            let mut val = || {
                it.next()
                    .cloned()
                    .ok_or_else(|| format!("{a} needs a value"))
            };
            match a.as_str() {
                "--models" => r.models = PathBuf::from(val()?),
                "--adapter" => r.adapter = val()?,
                "--wav" => r.wav = PathBuf::from(val()?),
                "--ref" => r.reference = Some(val()?),
                "--variant" => r.variants.push(val()?),
                "--iters" => r.iters = val()?.parse()?,
                "--language" => r.language = val()?,
                "--lead-in-ms" => r.lead_in_ms = val()?.parse()?,
                "--no-cpu-compare" => r.cpu_compare = false,
                "--units" => {
                    r.units = match val()?.as_str() {
                        "ane" => ComputeUnits::CpuAndNeuralEngine,
                        "cpu" => ComputeUnits::CpuOnly,
                        other => return Err(format!("--units ane|cpu, not {other}").into()),
                    }
                }
                other => return Err(format!("unknown argument {other}").into()),
            }
        }
        if r.adapter.is_empty() || r.wav.as_os_str().is_empty() || r.models.as_os_str().is_empty() {
            return Err(USAGE.into());
        }
        if r.iters < 10 {
            return Err("--iters must be at least 10".into());
        }
        Ok(r)
    }

    const USAGE: &str = "usage: s1_probe describe <model.mlmodelc>... | s1_probe run --models <dir> \
        --adapter <nemotron-en|parakeet-unified|parakeet-ultra|nemotron-ml> --wav <file> \
        [--ref <text>] [--variant <id>]... [--iters 100] [--language nl-NL] [--lead-in-ms 0] \
        [--no-cpu-compare] [--units ane|cpu]";

    pub fn main() -> Res<()> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        match args.first().map(String::as_str) {
            Some("describe") => describe(&args[1..]),
            Some("run") => run(&parse_run(&args[1..])?),
            _ => Err(USAGE.into()),
        }
    }

    // ---------------------------------------------------------------- JSON helpers

    fn feature_json(f: &FeatureInfo) -> Value {
        json!({
            "name": f.name, "kind": f.kind, "shape": f.shape,
            "dtype": f.dtype.map(DType::name), "constraint": f.shape_constraint,
        })
    }

    fn io_json(io: &ModelIo) -> Value {
        json!({
            "inputs": io.inputs.iter().map(feature_json).collect::<Vec<_>>(),
            "outputs": io.outputs.iter().map(feature_json).collect::<Vec<_>>(),
            "states": io.states.iter().map(feature_json).collect::<Vec<_>>(),
        })
    }

    fn placement_json(p: &Placement) -> Value {
        json!({
            "structure": p.structure,
            "ops_with_usage": p.ops_total,
            "ops_without_usage": p.ops_without_usage,
            "preferred_ane_op_pct": round2(p.preferred_ane_op_pct()),
            "preferred_gpu_op_pct": round2(p.preferred_gpu_op_pct()),
            "preferred_cpu_op_pct": round2(p.preferred_cpu_op_pct()),
            "preferred_gpu_ops": p.ops_gpu,
            "ane_cost_weighted_pct": p.ane_cost_pct().map(round2),
            "cpu_ops": p.cpu_ops,
            "gpu_ops": p.gpu_ops,
            "cpu_ops_ane_supported": p.cpu_ops_ane_supported,
        })
    }

    fn round2(v: f64) -> f64 {
        (v * 100.0).round() / 100.0
    }

    fn ms(d: Duration) -> f64 {
        d.as_secs_f64() * 1e3
    }

    fn percentile(sorted: &[f64], p: f64) -> f64 {
        if sorted.is_empty() {
            return 0.0;
        }
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let i = ((sorted.len() - 1) as f64 * p).round() as usize;
        sorted[i.min(sorted.len() - 1)]
    }

    fn stats(samples: &[f64]) -> Value {
        let mut s = samples.to_vec();
        s.sort_by(f64::total_cmp);
        #[allow(clippy::cast_precision_loss)]
        let mean = if s.is_empty() {
            0.0
        } else {
            s.iter().sum::<f64>() / s.len() as f64
        };
        json!({
            "n": s.len(),
            "p50": round3(percentile(&s, 0.50)),
            "p95": round3(percentile(&s, 0.95)),
            "mean": round3(mean),
            "min": round3(s.first().copied().unwrap_or(0.0)),
            "max": round3(s.last().copied().unwrap_or(0.0)),
        })
    }

    fn round3(v: f64) -> f64 {
        (v * 1000.0).round() / 1000.0
    }

    // ---------------------------------------------------------------- describe

    fn describe(paths: &[String]) -> Res<()> {
        let mut out = Vec::new();
        for p in paths {
            let path = PathBuf::from(p);
            let t = Instant::now();
            let m = CoreMlModel::load(&path, ComputeUnits::CpuAndNeuralEngine)?;
            let load_ms = ms(t.elapsed());
            let plan = compute_plan(&path, ComputeUnits::CpuAndNeuralEngine, PLAN_TIMEOUT)?;
            out.push(json!({
                "path": p, "load_ms": round3(load_ms), "io": io_json(&m.io()),
                "placement": placement_json(&plan),
            }));
        }
        println!("{}", serde_json::to_string_pretty(&out)?);
        Ok(())
    }

    // ---------------------------------------------------------------- inputs

    fn read_wav(path: &Path) -> Res<Vec<f32>> {
        let b = std::fs::read(path)?;
        if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
            return Err(format!("{}: not a RIFF/WAVE file", path.display()).into());
        }
        let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
        let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        let (mut fmt, mut channels, mut rate, mut bits) = (0u16, 0u16, 0u32, 0u16);
        let mut i = 12;
        while i + 8 <= b.len() {
            let id = &b[i..i + 4];
            let len = u32_at(i + 4) as usize;
            let body = i + 8;
            if body + len > b.len() {
                return Err("truncated WAV chunk".into());
            }
            if id == b"fmt " && len >= 16 {
                fmt = u16_at(body);
                channels = u16_at(body + 2);
                rate = u32_at(body + 4);
                bits = u16_at(body + 14);
            } else if id == b"data" {
                if channels != 1 || rate != 16_000 {
                    return Err(format!("need 16 kHz mono, got {rate} Hz x{channels}").into());
                }
                let data = &b[body..body + len];
                return match (fmt, bits) {
                    (1, 16) => Ok(data
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| f32::from(i16::from_le_bytes(*c)) / 32768.0)
                        .collect()),
                    (3, 32) => Ok(data
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|c| f32::from_le_bytes(*c))
                        .collect()),
                    _ => Err(format!("unsupported WAV format {fmt}/{bits} bit").into()),
                };
            }
            i = body + len + (len & 1);
        }
        Err("WAV has no data chunk".into())
    }

    fn read_json(path: &Path) -> Res<Value> {
        Ok(serde_json::from_slice(&std::fs::read(path)?)?)
    }

    fn json_usize(v: &Value, key: &str) -> Res<usize> {
        v.get(key)
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| format!("metadata has no integer `{key}`").into())
    }

    /// `{"0": "<unk>", "1": "▁t", ...}` → pieces by id.
    fn read_vocab(path: &Path) -> Res<Vec<String>> {
        let v = read_json(path)?;
        let obj = v.as_object().ok_or("vocab is not a JSON object")?;
        let mut pieces = vec![String::new(); obj.len()];
        for (k, p) in obj {
            let id: usize = k.parse()?;
            if id >= pieces.len() {
                pieces.resize(id + 1, String::new());
            }
            pieces[id] = p.as_str().unwrap_or_default().to_owned();
        }
        Ok(pieces)
    }

    fn detokenize(vocab: &[String], ids: &[usize]) -> String {
        let mut s = String::new();
        for &id in ids {
            let Some(p) = vocab.get(id) else { continue };
            // Strip backend special tokens (04 §2.1): <unk>, <|...|>, language tags like <nl-NL>.
            if p.starts_with('<') && p.ends_with('>') {
                continue;
            }
            s.push_str(p);
        }
        s.replace('\u{2581}', " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn words(s: &str) -> Vec<String> {
        s.to_lowercase()
            .split_whitespace()
            .map(|w| {
                w.chars()
                    .filter(|c| c.is_alphanumeric() || *c == '\'')
                    .collect::<String>()
            })
            .filter(|w| !w.is_empty())
            .collect()
    }

    /// Word error rate after lowercasing and stripping punctuation.
    fn wer(reference: &str, hyp: &str) -> f64 {
        let r = words(reference);
        let h = words(hyp);
        let mut prev: Vec<usize> = (0..=h.len()).collect();
        for (i, rw) in r.iter().enumerate() {
            let mut cur = vec![i + 1; h.len() + 1];
            for (j, hw) in h.iter().enumerate() {
                let sub = prev[j] + usize::from(rw != hw);
                cur[j + 1] = sub.min(prev[j + 1] + 1).min(cur[j] + 1);
            }
            prev = cur;
        }
        #[allow(clippy::cast_precision_loss)]
        let e = prev[h.len()] as f64 / r.len().max(1) as f64;
        e
    }

    // ---------------------------------------------------------------- variants

    #[derive(Clone, Copy)]
    enum Kind {
        /// Nemotron cache-aware: `pre_cache + chunk_mel` mel frames per call plus encoder caches.
        CacheAware { chunk_mel: usize, pre_cache: usize },
        /// Parakeet Unified buffered `[L, C, R]` window in 80 ms encoder frames.
        Buffered { l: usize, c: usize, r: usize },
        /// Fixed whole-clip window (15 s).
        Offline { samples: usize },
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum DecKind {
        /// `decoder_joint.mlmodelc`: token + LSTM state + encoder frame → logits + state.
        FusedRnnt,
        /// `decoder` + `joint_decision_single_step`: RNN-T with argmax inside the joint.
        SplitRnnt,
        /// `Decoder` + `JointDecisionv3`: TDT with token and duration from the joint.
        SplitTdt,
    }

    struct Variant {
        id: String,
        encoder: PathBuf,
        preproc: PathBuf,
        decoder: PathBuf,
        joint: Option<PathBuf>,
        vocab: PathBuf,
        kind: Kind,
        dec: DecKind,
        blank: usize,
        prompt_id: Option<i32>,
        chunk_ms: usize,
    }

    fn variants(root: &Path, adapter: &str, language: &str) -> Res<Vec<Variant>> {
        let mut out = Vec::new();
        match adapter {
            "nemotron-en" => {
                let base = root.join("nemotron-en");
                let shared = base.join("nemotron_coreml_1120ms");
                for tier in [560, 1120] {
                    let meta =
                        read_json(&base.join(format!("nemotron_coreml_{tier}ms/metadata.json")))?;
                    let chunk_mel = json_usize(&meta, "chunk_mel_frames")?;
                    out.push(Variant {
                        id: format!("{tier}ms"),
                        encoder: base.join(format!("encoder-v2/{tier}ms/encoder_int8_v2.mlmodelc")),
                        preproc: shared.join("preprocessor.mlmodelc"),
                        decoder: shared.join("decoder_joint.mlmodelc"),
                        joint: None,
                        vocab: shared.join("tokenizer.json"),
                        kind: Kind::CacheAware {
                            chunk_mel,
                            pre_cache: json_usize(&meta, "pre_encode_cache")?,
                        },
                        dec: DecKind::FusedRnnt,
                        blank: json_usize(&meta, "blank_idx")?,
                        prompt_id: None,
                        chunk_ms: chunk_mel * 10,
                    });
                }
            }
            "nemotron-ml" => {
                let base = root.join("nemotron-ml");
                for (model, tier) in [
                    ("latin", 1120),
                    ("multilingual", 1120),
                    ("multilingual", 2240),
                ] {
                    let dir = base.join(format!("{model}/{tier}ms"));
                    let meta = read_json(&dir.join("metadata.json"))?;
                    let prompt = meta
                        .get("prompt_dictionary")
                        .and_then(|d| d.get(language))
                        .and_then(Value::as_i64)
                        .ok_or_else(|| {
                            format!("{model}/{tier}ms has no prompt id for {language}")
                        })?;
                    let chunk_mel = json_usize(&meta, "chunk_mel_frames")?;
                    out.push(Variant {
                        id: format!("{model}-{tier}ms"),
                        encoder: base.join(format!("encoder-v2/{tier}ms/encoder_v2.mlmodelc")),
                        preproc: dir.join("preprocessor.mlmodelc"),
                        decoder: dir.join("decoder_joint.mlmodelc"),
                        joint: None,
                        vocab: dir.join("tokenizer.json"),
                        kind: Kind::CacheAware {
                            chunk_mel,
                            pre_cache: json_usize(&meta, "pre_encode_cache")?,
                        },
                        dec: DecKind::FusedRnnt,
                        blank: json_usize(&meta, "blank_idx")?,
                        prompt_id: Some(i32::try_from(prompt)?),
                        chunk_ms: chunk_mel * 10,
                    });
                }
            }
            "parakeet-unified" => {
                let base = root.join("parakeet-unified");
                let meta = read_json(&base.join("metadata.json"))?;
                let blank = json_usize(&meta, "blank_idx")?;
                let common = |id: String, encoder: PathBuf, kind: Kind, chunk_ms: usize| Variant {
                    id,
                    encoder,
                    preproc: base.join("parakeet_unified_preprocessor.mlmodelc"),
                    decoder: base.join("parakeet_unified_decoder.mlmodelc"),
                    joint: Some(base.join("parakeet_unified_joint_decision_single_step.mlmodelc")),
                    vocab: base.join("vocab.json"),
                    kind,
                    dec: DecKind::SplitRnnt,
                    blank,
                    prompt_id: None,
                    chunk_ms,
                };
                for (c, r) in [(2, 2), (7, 1), (7, 7), (13, 13)] {
                    out.push(common(
                        format!("70_{c}_{r}"),
                        base.join(format!(
                            "parakeet_unified_encoder_streaming_70_{c}_{r}_int8.mlmodelc"
                        )),
                        Kind::Buffered { l: 70, c, r },
                        c * 80,
                    ));
                }
                out.push(common(
                    "offline".to_owned(),
                    base.join("parakeet_unified_encoder_int8.mlmodelc"),
                    Kind::Offline { samples: 240_000 },
                    15_000,
                ));
            }
            "parakeet-ultra" => {
                let base = root.join("parakeet-ultra");
                let vocab = base.join("parakeet_v3_vocab.json");
                let blank = read_vocab(&vocab)?.len();
                out.push(Variant {
                    id: "offline".to_owned(),
                    encoder: base.join("Encoder.mlmodelc"),
                    preproc: base.join("Preprocessor.mlmodelc"),
                    decoder: base.join("Decoder.mlmodelc"),
                    joint: Some(base.join("JointDecisionv3.mlmodelc")),
                    vocab,
                    kind: Kind::Offline { samples: 240_000 },
                    dec: DecKind::SplitTdt,
                    blank,
                    prompt_id: None,
                    chunk_ms: 15_000,
                });
            }
            other => return Err(format!("unknown adapter {other}").into()),
        }
        Ok(out)
    }

    // ---------------------------------------------------------------- model helpers

    fn pick<'a>(features: &[FeatureInfo], options: &[&'a str]) -> Res<&'a str> {
        options
            .iter()
            .copied()
            .find(|o| features.iter().any(|f| f.name == *o))
            .ok_or_else(|| format!("none of {options:?} in {:?}", names(features)).into())
    }

    fn names(features: &[FeatureInfo]) -> Vec<&str> {
        features.iter().map(|f| f.name.as_str()).collect()
    }

    fn scalar_i32(v: i32) -> Res<Tensor> {
        let t = Tensor::zeros(&[1], DType::I32)?;
        t.write_i32(&[v])?;
        Ok(t)
    }

    fn zeros_like(f: &FeatureInfo) -> Res<Tensor> {
        Ok(Tensor::zeros(&f.shape, f.dtype.unwrap_or(DType::F32))?)
    }

    fn first_value(t: &Tensor) -> Res<f32> {
        t.to_f32_vec()?
            .first()
            .copied()
            .ok_or_else(|| "empty tensor".into())
    }

    fn to_count(v: f32) -> usize {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let n = v.max(0.0) as usize;
        n
    }

    fn argmax(v: &[f32]) -> usize {
        let mut best = 0;
        for (i, x) in v.iter().enumerate() {
            if *x > v[best] {
                best = i;
            }
        }
        best
    }

    /// The preprocessor (mel front end) for one block of audio.
    struct Preproc {
        model: CoreMlModel,
        audio_in: &'static str,
        fixed_len: Option<usize>,
    }

    impl Preproc {
        fn new(model: CoreMlModel) -> Res<Self> {
            let io = model.io();
            let audio_in = pick(&io.inputs, &["audio", "audio_signal"])?;
            let fixed_len = io
                .input(audio_in)
                .filter(|f| {
                    f.shape_constraint == "fixed" || f.shape_constraint.starts_with("enumerated")
                })
                .and_then(|f| f.shape.get(1).copied());
            Ok(Self {
                model,
                audio_in,
                fixed_len,
            })
        }

        /// Returns mel `[128, frames]` row-major, the frame count and `mel_length`.
        fn run(&self, audio: &[f32], pad_to: usize) -> Res<(Vec<f32>, usize, usize)> {
            let n = self.fixed_len.unwrap_or(pad_to.max(audio.len()));
            let mut buf = vec![0.0f32; n];
            let used = audio.len().min(n);
            buf[..used].copy_from_slice(&audio[..used]);
            let a = Tensor::zeros(&[1, n], DType::F32)?;
            a.write_f32(&buf)?;
            let len = scalar_i32(i32::try_from(used)?)?;
            let out = self
                .model
                .predict(&[(self.audio_in, &a), ("audio_length", &len)])?;
            let mel = out.get("mel")?;
            let shape = mel.shape();
            let frames = shape.last().copied().unwrap_or(0);
            let mel_len = to_count(first_value(out.get("mel_length")?)?);
            Ok((mel.to_f32_vec()?, frames, mel_len))
        }
    }

    /// Greedy transducer decode over encoder frames, keeping state across chunks.
    struct Decoder {
        kind: DecKind,
        dec: CoreMlModel,
        joint: Option<CoreMlModel>,
        blank: usize,
        enc_dim: usize,
        h: Tensor,
        c: Tensor,
        last: usize,
        tok: Tensor,
        one: Tensor,
        enc_step: Tensor,
        /// Split decoders: cached predictor output for `last` (`decoder`, `h_out`, `c_out`).
        pred: Option<(Tensor, Tensor, Tensor)>,
        frame_buf: Vec<f32>,
        out_buf: Vec<f32>,
        call_us: Vec<f64>,
        nonfinite: usize,
        tokens: Vec<usize>,
        skip: usize,
    }

    impl Decoder {
        fn new(
            kind: DecKind,
            dec: CoreMlModel,
            joint: Option<CoreMlModel>,
            blank: usize,
        ) -> Res<Self> {
            let io = dec.io();
            let h = zeros_like(io.input("h_in").ok_or("decoder has no h_in")?)?;
            let c = zeros_like(io.input("c_in").ok_or("decoder has no c_in")?)?;
            let enc_dim = 1024;
            Ok(Self {
                kind,
                dec,
                joint,
                blank,
                enc_dim,
                h,
                c,
                last: blank,
                tok: Tensor::zeros(&[1, 1], DType::I32)?,
                one: scalar_i32(1)?,
                enc_step: Tensor::zeros(&[1, enc_dim, 1], DType::F32)?,
                pred: None,
                frame_buf: vec![0.0; enc_dim],
                out_buf: Vec::new(),
                call_us: Vec::new(),
                nonfinite: 0,
                tokens: Vec::new(),
                skip: 0,
            })
        }

        fn load_frame(&mut self, enc: &[f32], t_total: usize, t: usize) -> Res<()> {
            for (ch, slot) in self.frame_buf.iter_mut().enumerate() {
                *slot = enc[ch * t_total + t];
            }
            self.enc_step.write_f32(&self.frame_buf)?;
            Ok(())
        }

        fn timed<T>(&mut self, f: impl FnOnce(&Self) -> Res<T>) -> Res<T> {
            let t0 = Instant::now();
            let r = f(self);
            self.call_us.push(t0.elapsed().as_secs_f64() * 1e6);
            r
        }

        /// Runs the split predictor for `self.last` if its output isn't cached.
        fn ensure_pred(&mut self) -> Res<()> {
            if self.pred.is_some() {
                return Ok(());
            }
            self.tok.write_i32(&[i32::try_from(self.last)?])?;
            let mut out = self.timed(|s| {
                Ok(s.dec.predict(&[
                    ("targets", &s.tok),
                    ("target_length", &s.one),
                    ("h_in", &s.h),
                    ("c_in", &s.c),
                ])?)
            })?;
            self.pred = Some((out.take("decoder")?, out.take("h_out")?, out.take("c_out")?));
            Ok(())
        }

        /// One joint step at the loaded frame: (token, duration in frames).
        fn step(&mut self) -> Res<(usize, usize)> {
            match self.kind {
                DecKind::FusedRnnt => {
                    self.tok.write_i32(&[i32::try_from(self.last)?])?;
                    let mut out = self.timed(|s| {
                        Ok(s.dec.predict(&[
                            ("token", &s.tok),
                            ("token_length", &s.one),
                            ("h_in", &s.h),
                            ("c_in", &s.c),
                            ("encoder", &s.enc_step),
                        ])?)
                    })?;
                    out.get("logits")?.read_f32(&mut self.out_buf)?;
                    self.nonfinite += self.out_buf.iter().filter(|x| !x.is_finite()).count();
                    let k = argmax(&self.out_buf);
                    if k != self.blank {
                        self.h = out.take("h_out")?;
                        self.c = out.take("c_out")?;
                    }
                    Ok((k, usize::from(k == self.blank)))
                }
                DecKind::SplitRnnt | DecKind::SplitTdt => {
                    self.ensure_pred()?;
                    let joint = self.joint.as_ref().ok_or("split decoder without joint")?;
                    let (g, _, _) = self.pred.as_ref().ok_or("predictor missing")?;
                    let t0 = Instant::now();
                    let out =
                        joint.predict(&[("encoder_step", &self.enc_step), ("decoder_step", g)])?;
                    self.call_us.push(t0.elapsed().as_secs_f64() * 1e6);
                    let k = to_count(first_value(out.get("token_id")?)?);
                    let dur = if self.kind == DecKind::SplitTdt {
                        to_count(first_value(out.get("duration")?)?)
                    } else {
                        usize::from(k == self.blank)
                    };
                    if k != self.blank
                        && let Some((_, h, c)) = self.pred.take()
                    {
                        self.h = h;
                        self.c = c;
                    }
                    Ok((k, dur))
                }
            }
        }

        /// Decodes encoder frames `[from, to)` of `enc` (`[enc_dim, t_total]` row-major).
        fn decode(&mut self, enc: &[f32], t_total: usize, from: usize, to: usize) -> Res<()> {
            if enc.len() < self.enc_dim * t_total {
                return Err("encoder output smaller than expected".into());
            }
            let mut t = from + self.skip;
            while t < to {
                self.load_frame(enc, t_total, t)?;
                let mut emitted = 0;
                let mut advanced = false;
                while emitted < MAX_SYMBOLS_PER_STEP {
                    let (k, dur) = self.step()?;
                    if k == self.blank {
                        t += dur.max(1);
                        advanced = true;
                        break;
                    }
                    self.tokens.push(k);
                    self.last = k;
                    emitted += 1;
                    if dur > 0 {
                        t += dur;
                        advanced = true;
                        break;
                    }
                }
                if !advanced {
                    t += 1;
                }
            }
            self.skip = t.saturating_sub(to);
            Ok(())
        }
    }

    // ---------------------------------------------------------------- pipeline

    /// What the encoder sees per call, kept for the latency loop.
    struct EncoderFeed {
        mel_shape: Vec<usize>,
        mels: Vec<Vec<f32>>,
        mel_len: Vec<i32>,
        /// Cache-aware: zero caches to restart from.
        caches: Option<CacheInit>,
    }

    struct CacheInit {
        channel: FeatureInfo,
        time: FeatureInfo,
    }

    struct Transcription {
        feed: EncoderFeed,
        enc_ms: Vec<f64>,
        pre_ms: Vec<f64>,
        enc_frames: usize,
        enc_nonfinite: usize,
        enc_out_shape: Vec<usize>,
    }

    fn encoder_out_name(io: &ModelIo) -> Res<&'static str> {
        pick(&io.outputs, &["encoded", "encoder"])
    }

    fn transcribe(
        v: &Variant,
        pre: &Preproc,
        enc: &CoreMlModel,
        dec: &mut Decoder,
        audio: &[f32],
    ) -> Res<Transcription> {
        let io = enc.io();
        let mel_info = io.input("mel").ok_or("encoder has no mel input")?.clone();
        let out_name = encoder_out_name(&io)?;
        let mel_t = zeros_like(&mel_info)?;
        let bins = mel_info.shape.get(1).copied().unwrap_or(128);
        let total = mel_info.shape.get(2).copied().unwrap_or(0);
        let mut tr = Transcription {
            feed: EncoderFeed {
                mel_shape: mel_info.shape.clone(),
                mels: Vec::new(),
                mel_len: Vec::new(),
                caches: None,
            },
            enc_ms: Vec::new(),
            pre_ms: Vec::new(),
            enc_frames: 0,
            enc_nonfinite: 0,
            enc_out_shape: Vec::new(),
        };
        let mut enc_vec = Vec::new();
        match v.kind {
            Kind::CacheAware {
                chunk_mel,
                pre_cache,
            } => {
                let ch_info = io.input("cache_channel").ok_or("no cache_channel")?.clone();
                let tm_info = io.input("cache_time").ok_or("no cache_time")?.clone();
                let mut cache_ch = zeros_like(&ch_info)?;
                let mut cache_tm = zeros_like(&tm_info)?;
                let mut cache_len = scalar_i32(0)?;
                let prompt = v.prompt_id.map(scalar_i32).transpose()?;
                let mel_len = scalar_i32(i32::try_from(total)?)?;
                tr.feed.caches = Some(CacheInit {
                    channel: ch_info,
                    time: tm_info,
                });
                let chunk_samples = chunk_mel * HOP;
                let mut mel_cache = vec![0.0f32; bins * pre_cache];
                let mut offset = 0;
                while offset < audio.len() {
                    let end = (offset + chunk_samples).min(audio.len());
                    let t0 = Instant::now();
                    let (mel, frames, _) = pre.run(&audio[offset..end], chunk_samples)?;
                    tr.pre_ms.push(ms(t0.elapsed()));
                    // [pre_cache cached frames | chunk mel], trimmed or zero-padded to `total`.
                    let mut input = vec![0.0f32; bins * total];
                    for b in 0..bins {
                        for j in 0..total {
                            input[b * total + j] = if j < pre_cache {
                                mel_cache[b * pre_cache + j]
                            } else if j - pre_cache < frames {
                                mel[b * frames + j - pre_cache]
                            } else {
                                0.0
                            };
                        }
                    }
                    if frames >= pre_cache {
                        for b in 0..bins {
                            for j in 0..pre_cache {
                                mel_cache[b * pre_cache + j] =
                                    mel[b * frames + frames - pre_cache + j];
                            }
                        }
                    }
                    mel_t.write_f32(&input)?;
                    let mut inputs: Vec<(&str, &Tensor)> = vec![
                        ("mel", &mel_t),
                        ("mel_length", &mel_len),
                        ("cache_channel", &cache_ch),
                        ("cache_time", &cache_tm),
                        ("cache_len", &cache_len),
                    ];
                    if let Some(p) = &prompt {
                        inputs.push(("prompt_id", p));
                    }
                    let t0 = Instant::now();
                    let mut out = enc.predict(&inputs)?;
                    tr.enc_ms.push(ms(t0.elapsed()));
                    let e = out.get(out_name)?;
                    tr.enc_out_shape = e.shape();
                    let t_total = tr.enc_out_shape.last().copied().unwrap_or(0);
                    e.read_f32(&mut enc_vec)?;
                    tr.enc_nonfinite += enc_vec.iter().filter(|x| !x.is_finite()).count();
                    cache_ch = out.take("cache_channel_out")?;
                    cache_tm = out.take("cache_time_out")?;
                    cache_len = out.take("cache_len_out")?;
                    tr.enc_frames += t_total;
                    dec.decode(&enc_vec, t_total, 0, t_total)?;
                    tr.feed.mels.push(input);
                    tr.feed.mel_len.push(i32::try_from(total)?);
                    offset += chunk_samples;
                }
            }
            Kind::Buffered { l, c, r } => {
                let frame = 8 * HOP;
                let window = (l + c + r) * frame;
                let mut k = 0;
                while k * c * frame < audio.len() {
                    let end = (k * c + c + r) * frame;
                    let mut buf = vec![0.0f32; window];
                    for (i, slot) in buf.iter_mut().enumerate() {
                        let src = (end + i).checked_sub(window);
                        if let Some(s) = src.filter(|s| *s < audio.len()) {
                            *slot = audio[s];
                        }
                    }
                    let t0 = Instant::now();
                    let (mel, frames, mel_len) = pre.run(&buf, window)?;
                    tr.pre_ms.push(ms(t0.elapsed()));
                    if frames != total {
                        return Err(format!(
                            "preprocessor gave {frames} frames, encoder wants {total}"
                        )
                        .into());
                    }
                    mel_t.write_f32(&mel)?;
                    let ml = scalar_i32(i32::try_from(mel_len)?)?;
                    let t0 = Instant::now();
                    let out = enc.predict(&[("mel", &mel_t), ("mel_length", &ml)])?;
                    tr.enc_ms.push(ms(t0.elapsed()));
                    let e = out.get(out_name)?;
                    tr.enc_out_shape = e.shape();
                    let t_total = tr.enc_out_shape.last().copied().unwrap_or(0);
                    e.read_f32(&mut enc_vec)?;
                    tr.enc_nonfinite += enc_vec.iter().filter(|x| !x.is_finite()).count();
                    let to = (l + c).min(t_total);
                    tr.enc_frames += to.saturating_sub(l);
                    dec.decode(&enc_vec, t_total, l.min(to), to)?;
                    tr.feed.mels.push(mel);
                    tr.feed.mel_len.push(i32::try_from(mel_len)?);
                    k += 1;
                }
            }
            Kind::Offline { samples } => {
                if audio.len() > samples {
                    return Err(format!(
                        "offline window is {samples} samples; clip has {}",
                        audio.len()
                    )
                    .into());
                }
                let t0 = Instant::now();
                let (mel, frames, mel_len) = pre.run(audio, samples)?;
                tr.pre_ms.push(ms(t0.elapsed()));
                if frames != total {
                    return Err(format!(
                        "preprocessor gave {frames} frames, encoder wants {total}"
                    )
                    .into());
                }
                mel_t.write_f32(&mel)?;
                let ml = scalar_i32(i32::try_from(mel_len)?)?;
                let t0 = Instant::now();
                let out = enc.predict(&[("mel", &mel_t), ("mel_length", &ml)])?;
                tr.enc_ms.push(ms(t0.elapsed()));
                let e = out.get(out_name)?;
                tr.enc_out_shape = e.shape();
                let t_total = tr.enc_out_shape.last().copied().unwrap_or(0);
                e.read_f32(&mut enc_vec)?;
                tr.enc_nonfinite += enc_vec.iter().filter(|x| !x.is_finite()).count();
                let len_name = pick(&io.outputs, &["encoded_length", "encoder_length"])?;
                let valid = to_count(first_value(out.get(len_name)?)?).min(t_total);
                tr.enc_frames = valid;
                dec.decode(&enc_vec, t_total, 0, valid)?;
                tr.feed.mels.push(mel);
                tr.feed.mel_len.push(i32::try_from(mel_len)?);
            }
        }
        Ok(tr)
    }

    struct LatencyRun {
        ms: Vec<f64>,
        fp_10: Footprint,
        fp_last: Footprint,
    }

    /// Runs the encoder `iters` times over the recorded feed, carrying caches for cache-aware
    /// models (reset at each pass over the clip). Only the predict call is timed.
    fn encoder_latency(
        enc: &CoreMlModel,
        feed: &EncoderFeed,
        prompt_id: Option<i32>,
        iters: usize,
    ) -> Res<LatencyRun> {
        let mel_t = Tensor::zeros(&feed.mel_shape, DType::F32)?;
        let prompt = prompt_id.map(scalar_i32).transpose()?;
        let mut caches: Option<(Tensor, Tensor, Tensor)> = None;
        let mut run = LatencyRun {
            ms: Vec::with_capacity(iters),
            fp_10: Footprint::default(),
            fp_last: Footprint::default(),
        };
        for i in 0..iters {
            let idx = i % feed.mels.len();
            mel_t.write_f32(&feed.mels[idx])?;
            let ml = scalar_i32(feed.mel_len[idx])?;
            let elapsed = if let Some(init) = &feed.caches {
                if idx == 0 || caches.is_none() {
                    caches = Some((
                        zeros_like(&init.channel)?,
                        zeros_like(&init.time)?,
                        scalar_i32(0)?,
                    ));
                }
                let (ch, tm, ln) = caches.take().ok_or("caches missing")?;
                let mut inputs: Vec<(&str, &Tensor)> = vec![
                    ("mel", &mel_t),
                    ("mel_length", &ml),
                    ("cache_channel", &ch),
                    ("cache_time", &tm),
                    ("cache_len", &ln),
                ];
                if let Some(p) = &prompt {
                    inputs.push(("prompt_id", p));
                }
                let t0 = Instant::now();
                let mut out = enc.predict(&inputs)?;
                let d = t0.elapsed();
                caches = Some((
                    out.take("cache_channel_out")?,
                    out.take("cache_time_out")?,
                    out.take("cache_len_out")?,
                ));
                d
            } else {
                let t0 = Instant::now();
                let out = enc.predict(&[("mel", &mel_t), ("mel_length", &ml)])?;
                let d = t0.elapsed();
                drop(out);
                d
            };
            run.ms.push(ms(elapsed));
            if i + 1 == 10 {
                run.fp_10 = footprint::current()?;
            }
            if i + 1 == iters {
                run.fp_last = footprint::current()?;
            }
        }
        Ok(run)
    }

    // ---------------------------------------------------------------- host and vmmap

    fn cmd_out(cmd: &str, args: &[&str]) -> String {
        Command::new(cmd)
            .args(args)
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .unwrap_or_default()
    }

    fn host() -> Value {
        let cpu = cmd_out("sysctl", &["-n", "machdep.cpu.brand_string"]);
        let gate = cpu.contains("M1 Pro");
        let label = if gate {
            "mbp-m1 (gate host)".to_owned()
        } else {
            format!("{} (preliminary, not a gate)", cmd_out("hostname", &["-s"]))
        };
        json!({
            "label": label,
            "gate_host": gate,
            "cpu": cpu,
            "model": cmd_out("sysctl", &["-n", "hw.model"]),
            "memory_bytes": cmd_out("sysctl", &["-n", "hw.memsize"]).parse::<u64>().ok(),
            "macos": cmd_out("sw_vers", &["-productVersion"]),
            "macos_build": cmd_out("sw_vers", &["-buildVersion"]),
        })
    }

    fn parse_size(tok: &str) -> Option<u64> {
        let (num, mult) = match tok.chars().last()? {
            'K' => (&tok[..tok.len() - 1], 1024.0),
            'M' => (&tok[..tok.len() - 1], 1024.0 * 1024.0),
            'G' => (&tok[..tok.len() - 1], 1024.0 * 1024.0 * 1024.0),
            'B' => (&tok[..tok.len() - 1], 1.0),
            _ => return None,
        };
        let v: f64 = num.parse().ok()?;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let b = (v * mult) as u64;
        Some(b)
    }

    /// `vmmap --summary` on this process, split into Metal/GPU regions (`IOAccelerator*`,
    /// `Metal*`, `AGX*`, `MTL*`) and `IOSurface` (which the Neural Engine also uses for I/O).
    fn vmmap_check() -> Value {
        let pid = std::process::id().to_string();
        let out = match Command::new("vmmap").args(["--summary", &pid]).output() {
            Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
            Ok(o) => {
                return json!({ "error": String::from_utf8_lossy(&o.stderr).trim().to_owned() });
            }
            Err(e) => return json!({ "error": e.to_string() }),
        };
        let mut regions = Vec::new();
        let (mut metal_res, mut metal_dirty, mut ios_res, mut ios_dirty) = (0u64, 0u64, 0u64, 0u64);
        let mut physical_footprint = None;
        for line in out.lines() {
            if line.starts_with("Physical footprint:") {
                physical_footprint = line.split(':').nth(1).map(|s| s.trim().to_owned());
            }
            let t = line.trim_start();
            let is_ios = t.starts_with("IOSurface");
            let is_metal = ["IOAccelerator", "Metal", "AGX", "MTL"]
                .iter()
                .any(|k| t.starts_with(k));
            if !is_ios && !is_metal {
                continue;
            }
            let toks: Vec<&str> = line.split_whitespace().collect();
            let first_size = toks.iter().position(|t| parse_size(t).is_some());
            let sizes: Vec<u64> = toks.iter().filter_map(|t| parse_size(t)).collect();
            if let (Some(i), [_, res, dir, ..]) = (first_size, sizes.as_slice()) {
                if is_ios {
                    ios_res += res;
                    ios_dirty += dir;
                } else {
                    metal_res += res;
                    metal_dirty += dir;
                }
                regions.push(json!({
                    "region": toks[..i].join(" "), "resident_bytes": res, "dirty_bytes": dir,
                    "line": line.trim(),
                }));
            }
        }
        json!({
            "metal_resident_bytes": metal_res,
            "metal_dirty_bytes": metal_dirty,
            "iosurface_resident_bytes": ios_res,
            "iosurface_dirty_bytes": ios_dirty,
            "regions": regions,
            "physical_footprint": physical_footprint,
        })
    }

    // ---------------------------------------------------------------- run

    fn load_timed(path: &Path, units: ComputeUnits) -> Res<(CoreMlModel, f64)> {
        let t0 = Instant::now();
        let m = CoreMlModel::load(path, units)?;
        Ok((m, ms(t0.elapsed())))
    }

    fn rel(root: &Path, p: &Path) -> String {
        p.strip_prefix(root).unwrap_or(p).display().to_string()
    }

    fn run_variant(a: &RunArgs, v: &Variant, audio: &[f32], gate_host: bool) -> Res<Value> {
        let units = a.units;
        eprintln!("[{}:{}] compute plans", a.adapter, v.id);
        let plan_enc = compute_plan(&v.encoder, units, PLAN_TIMEOUT)?;
        let plan_pre = compute_plan(&v.preproc, units, PLAN_TIMEOUT)?;
        let plan_dec = compute_plan(&v.decoder, units, PLAN_TIMEOUT)?;
        let plan_joint = v
            .joint
            .as_deref()
            .map(|j| compute_plan(j, units, PLAN_TIMEOUT))
            .transpose()?;

        let fp_before = footprint::current()?;
        let vm_before = vmmap_check();
        eprintln!("[{}:{}] loading", a.adapter, v.id);
        let (enc, enc_load) = load_timed(&v.encoder, units)?;
        let (pre_m, pre_load) = load_timed(&v.preproc, units)?;
        let (dec_m, dec_load) = load_timed(&v.decoder, units)?;
        let joint = v
            .joint
            .as_deref()
            .map(|j| load_timed(j, units))
            .transpose()?;
        let joint_load = joint.as_ref().map(|j| j.1);
        let fp_loaded = footprint::current()?;
        let enc_io = enc.io();
        let pre = Preproc::new(pre_m)?;
        let mut dec = Decoder::new(v.dec, dec_m, joint.map(|j| j.0), v.blank)?;

        eprintln!("[{}:{}] transcribing", a.adapter, v.id);
        let t0 = Instant::now();
        let tr = transcribe(v, &pre, &enc, &mut dec, audio)?;
        let wall = ms(t0.elapsed());
        let vocab = read_vocab(&v.vocab)?;
        let text = detokenize(&vocab, &dec.tokens);
        let wer_v = a.reference.as_deref().map(|r| round3(wer(r, &text)));

        eprintln!("[{}:{}] {} encoder iterations", a.adapter, v.id, a.iters);
        let lat = encoder_latency(&enc, &tr.feed, v.prompt_id, a.iters)?;
        let vm = vmmap_check();

        let cpu = if a.cpu_compare {
            eprintln!("[{}:{}] cpu-only comparison", a.adapter, v.id);
            let (cpu_enc, _) = load_timed(&v.encoder, ComputeUnits::CpuOnly)?;
            let r = encoder_latency(&cpu_enc, &tr.feed, v.prompt_id, CPU_COMPARE_ITERS)?;
            Some(r.ms)
        } else {
            None
        };

        let mut sorted = lat.ms.clone();
        sorted.sort_by(f64::total_cmp);
        let p50 = percentile(&sorted, 0.5);
        let cpu_p50 = cpu.as_ref().map(|c| {
            let mut s = c.clone();
            s.sort_by(f64::total_cmp);
            percentile(&s, 0.5)
        });
        let speedup = cpu_p50.map(|c| round2(c / p50.max(1e-9)));
        let delta = i128::from(lat.fp_last.phys_footprint) - i128::from(lat.fp_10.phys_footprint);
        let res = |v: &Value, k: &str| v.get(k).and_then(Value::as_u64);
        let metal = res(&vm, "metal_resident_bytes");
        let ios = res(&vm, "iosurface_resident_bytes");
        #[allow(clippy::cast_precision_loss)]
        let audio_s = audio.len() as f64 / SAMPLE_RATE as f64;

        let c1 = !text.is_empty()
            && tr.enc_nonfinite == 0
            && dec.nonfinite == 0
            && wer_v.is_none_or(|w| w <= 0.30);
        let c2_plan = plan_enc.preferred_ane_op_pct() >= 90.0 && plan_enc.ops_gpu == 0;
        let c2_lat = speedup.map(|s| s >= 2.0);
        // ADR-034: the vmmap gate is "no Metal/IOAccelerator growth over the pre-load
        // baseline". IOSurface is Core ML's MLMultiArray/ANE I/O backing (present even with
        // CPU-only units), so it's recorded, not gated.
        let metal_growth = metal
            .zip(res(&vm_before, "metal_resident_bytes"))
            .map(|(a, b)| a.saturating_sub(b));
        let c2_vm = metal_growth.map(|m| m == 0);
        let c3 = delta < 2 * 1024 * 1024;
        let all = c1 && c2_plan && c2_lat != Some(false) && c2_vm != Some(false) && c3;
        let verdict = match (gate_host, all) {
            (true, true) => "pass",
            (true, false) => "fail",
            (false, true) => "preliminary-pass",
            (false, false) => "preliminary-fail",
        };

        Ok(json!({
            "variant": v.id,
            "chunk_ms": v.chunk_ms,
            "kind": match v.kind {
                Kind::CacheAware { chunk_mel, pre_cache } => json!({"mode": "cache-aware", "chunk_mel_frames": chunk_mel, "pre_encode_cache": pre_cache}),
                Kind::Buffered { l, c, r } => json!({"mode": "buffered", "left": l, "chunk": c, "right": r, "step_ms": c * 80, "latency_ms": (c + r) * 80}),
                Kind::Offline { samples } => json!({"mode": "offline", "window_samples": samples}),
            },
            "prompt_id": v.prompt_id,
            "files": {
                "encoder": rel(&a.models, &v.encoder),
                "preprocessor": rel(&a.models, &v.preproc),
                "decoder": rel(&a.models, &v.decoder),
                "joint": v.joint.as_deref().map(|j| rel(&a.models, j)),
                "vocab": rel(&a.models, &v.vocab),
            },
            "load_ms": {
                "encoder": round3(enc_load), "preprocessor": round3(pre_load),
                "decoder": round3(dec_load), "joint": joint_load.map(round3),
                "note": "first load in this process; Core ML reuses its on-disk ANE compile cache across runs",
            },
            "encoder_io": io_json(&enc_io),
            "placement": {
                "encoder": placement_json(&plan_enc),
                "preprocessor": placement_json(&plan_pre),
                "decoder": placement_json(&plan_dec),
                "joint": plan_joint.as_ref().map(placement_json),
            },
            "valid_output": {
                "transcript": text,
                "wer_vs_ref": wer_v,
                "tokens": dec.tokens.len(),
                "encoder_out_shape": tr.enc_out_shape,
                "encoder_frames_decoded": tr.enc_frames,
                "encoder_nonfinite": tr.enc_nonfinite,
                "logits_nonfinite": dec.nonfinite,
                "encoder_calls": tr.enc_ms.len(),
            },
            "transcription_pass": {
                "audio_s": round3(audio_s),
                "wall_ms": round3(wall),
                "rtfx": round2(audio_s * 1e3 / wall.max(1e-9)),
                "preprocessor_ms": stats(&tr.pre_ms),
                "encoder_ms": stats(&tr.enc_ms),
                "decoder_call_us": stats(&dec.call_us),
            },
            "encoder_latency_ms": {
                "iterations": a.iters,
                "stats": stats(&lat.ms),
                "cpu_only_p50_ms": cpu_p50.map(round3),
                "cpu_only_iterations": cpu.as_ref().map(Vec::len),
                "ane_speedup_vs_cpu": speedup,
            },
            "footprint_bytes": {
                "before_load": fp_before.phys_footprint,
                "after_load": fp_loaded.phys_footprint,
                "iter_10": lat.fp_10.phys_footprint,
                "iter_last": lat.fp_last.phys_footprint,
                "delta_10_to_last": i64::try_from(delta).unwrap_or(i64::MAX),
                "neural_iter_10": lat.fp_10.neural_footprint,
                "neural_iter_last": lat.fp_last.neural_footprint,
                "lifetime_max_phys": lat.fp_last.lifetime_max_phys_footprint,
            },
            "vmmap": { "before_load": vm_before, "after_iterations": vm, "metal_growth_bytes": metal_growth },
            "criteria": {
                "c1_loads_valid_outputs": c1,
                "c2_plan_ane_ge_90_and_0_gpu": c2_plan,
                "c2_latency_confirms_ane_speedup_ge_2x": c2_lat,
                "c2_vmmap_0_metal_growth": c2_vm,
                "info_iosurface_resident_bytes": ios,
                "c3_footprint_delta_lt_2mib": c3,
            },
            "verdict": verdict,
        }))
    }

    fn run(a: &RunArgs) -> Res<()> {
        let host = host();
        let gate_host = host
            .get("gate_host")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut audio = read_wav(&a.wav)?;
        let lead = a.lead_in_ms * SAMPLE_RATE / 1000;
        if lead > 0 {
            audio.splice(0..0, std::iter::repeat_n(0.0, lead));
        }
        let mut results = Vec::new();
        for v in variants(&a.models, &a.adapter, &a.language)? {
            if !a.variants.is_empty() && !a.variants.contains(&v.id) {
                continue;
            }
            // Each variant's models drop at the end of `run_variant` (autorelease pools are
            // drained per call), so variants don't share residency.
            results.push(match run_variant(a, &v, &audio, gate_host) {
                Ok(r) => r,
                Err(e) => json!({ "variant": v.id, "error": e.to_string(), "verdict": if gate_host { "fail" } else { "preliminary-fail" } }),
            });
        }
        let doc = json!({
            "spike": "S1",
            "adapter": a.adapter,
            "host": host,
            "compute_units": a.units.name(),
            "input": {
                "wav": a.wav.display().to_string(),
                "reference": a.reference,
                "language": if a.adapter == "nemotron-ml" { Some(a.language.as_str()) } else { None },
                "lead_in_ms": a.lead_in_ms,
            },
            "variants": results,
        });
        println!("{}", serde_json::to_string_pretty(&doc)?);
        Ok(())
    }
}
