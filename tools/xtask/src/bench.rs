//! `cargo xtask bench <spec>` (08, 09 §1 rule 4): the Labs bench from the CLI.
//!
//! Builds `parliq-worker` (release, default features: `backend-ort`), resolves each
//! candidate in the model registry, replays the spec's clips offline through one fresh
//! worker per candidate and writes `results/bench/<run>/scorecard.{json,md}`, labelled
//! with the host. Only M1 Pro numbers are budgets; every other host is labelled as such.

use crate::sh::{cmd, git_rev, output, output_any, run};
use anyhow::{Context, Result, bail};
use parliq_core::{ModelId, Profile};
use parliq_ipc::worker::{TimingMode, VerifiedModelInput};
use parliq_labs::bench::{
    BenchItem, BenchReport, Candidate, HostStamp, REPORT_SCHEMA, RunOptions, load_wav_i16,
    run_candidate,
};
use parliq_store::models::{self, Registry};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const USAGE: &str = "\
usage: cargo xtask bench <spec> [--label <host>] [--timing-mode background|interactive]
                         [--passes N] [--threads N] [--normal] [--root <app-support-dir>] [--record]
  <spec>   a name under bench/specs/ (e.g. `ort-e2e`) or a path to a spec JSON
  Writes results/bench/<run>/scorecard.json and scorecard.md; --record also writes the
  committed copy bench/labs/<host>/<date>-<spec>.{json,md}. Models come from the Parliq
  Dev registry unless --normal (fetch them first: cargo xtask model fetch <id> --dev).
";

#[derive(Deserialize)]
struct Spec {
    name: String,
    candidates: Vec<SpecCandidate>,
    items: Vec<SpecItem>,
    #[serde(default = "one")]
    passes: u16,
}

fn one() -> u16 {
    1
}

#[derive(Deserialize)]
struct SpecCandidate {
    model: String,
}

#[derive(Deserialize)]
struct SpecItem {
    /// Clip id; defaults to the file stem.
    id: Option<String>,
    /// Repo-relative WAV path, or a `*.wav` glob in one directory.
    path: Option<String>,
    glob: Option<String>,
    /// A file shipped in a pinned model's manifest (`reference_audio` role).
    from_model: Option<String>,
    reference: Option<String>,
    /// For globs: references by file stem (a `<stem>.txt` sidecar also works).
    #[serde(default)]
    references: BTreeMap<String, String>,
}

fn value<'a>(rest: &'a [String], flag: &str) -> Option<&'a str> {
    rest.iter()
        .position(|a| a == flag)
        .and_then(|i| rest.get(i + 1))
        .map(String::as_str)
}

fn app_support_root(rest: &[String]) -> Result<PathBuf> {
    if let Some(r) = value(rest, "--root") {
        return Ok(PathBuf::from(r));
    }
    let home = PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?);
    Ok(if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else if let Some(x) = std::env::var_os("XDG_DATA_HOME") {
        PathBuf::from(x)
    } else {
        home.join(".local/share")
    })
}

fn stem(p: &Path) -> String {
    p.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn item(id: String, path: &Path, reference: Option<String>) -> Result<BenchItem> {
    Ok(BenchItem::external(id, load_wav_i16(path)?, reference))
}

fn load_items(
    root: &Path,
    spec: &Spec,
    model_dir: &dyn Fn(&str) -> Result<PathBuf>,
) -> Result<Vec<BenchItem>> {
    let mut out = Vec::new();
    for it in &spec.items {
        match (&it.path, &it.glob, &it.from_model) {
            (Some(p), None, None) => {
                let path = root.join(p);
                out.push(item(
                    it.id.clone().unwrap_or_else(|| stem(&path)),
                    &path,
                    it.reference.clone(),
                )?);
            }
            (Some(p), None, Some(m)) => {
                let path = model_dir(m)?.join(p);
                out.push(item(
                    it.id.clone().unwrap_or_else(|| stem(&path)),
                    &path,
                    it.reference.clone(),
                )?);
            }
            (None, Some(g), None) => {
                let Some((dir, "*.wav")) = g.rsplit_once('/') else {
                    bail!("glob {g:?}: only `<dir>/*.wav` is supported");
                };
                let mut files: Vec<PathBuf> = std::fs::read_dir(root.join(dir))
                    .with_context(|| format!("glob {g}"))?
                    .filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| p.extension().is_some_and(|x| x == "wav"))
                    .collect();
                files.sort();
                for f in files {
                    let s = stem(&f);
                    let reference = it.references.get(&s).cloned().or_else(|| {
                        std::fs::read_to_string(f.with_extension("txt"))
                            .ok()
                            .map(|t| t.trim().to_owned())
                    });
                    out.push(item(s, &f, reference)?);
                }
            }
            _ => bail!("each spec item needs `path` (optionally with `from_model`) or `glob`"),
        }
    }
    if out.is_empty() {
        bail!("spec {} has no clips", spec.name);
    }
    Ok(out)
}

fn host(label: Option<&str>) -> HostStamp {
    let (_, short) = output_any(&mut cmd("hostname", &["-s"]));
    let label = label.map_or(short, str::to_owned);
    let cpu = if cfg!(target_os = "macos") {
        output_any(&mut cmd("sysctl", &["-n", "machdep.cpu.brand_string"])).1
    } else {
        std::fs::read_to_string("/proc/cpuinfo")
            .ok()
            .and_then(|t| {
                t.lines()
                    .find_map(|l| l.strip_prefix("model name"))
                    .map(|v| v.trim_start_matches([' ', '\t', ':']).to_owned())
            })
            .unwrap_or_default()
    };
    let (_, kernel) = output_any(&mut cmd("uname", &["-sr"]));
    HostStamp {
        label,
        os: kernel,
        arch: std::env::consts::ARCH.into(),
        cpu,
        logical_cpus: std::thread::available_parallelism().map_or(0, |n| n.get()),
        git_rev: git_rev(),
    }
}

pub fn bench(rest: &[String]) -> Result<()> {
    let mut positional = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--label" | "--timing-mode" | "--passes" | "--threads" | "--root" => i += 2,
            a if a.starts_with("--") => i += 1,
            a => {
                positional.push(a);
                i += 1;
            }
        }
    }
    let Some(spec_arg) = positional.first() else {
        eprint!("{USAGE}");
        bail!("bench: missing <spec>");
    };
    let root = crate::root();
    let spec_path = if spec_arg.ends_with(".json") {
        PathBuf::from(spec_arg)
    } else {
        root.join("bench/specs").join(format!("{spec_arg}.json"))
    };
    let spec: Spec = serde_json::from_str(
        &std::fs::read_to_string(&spec_path)
            .with_context(|| format!("reading {}", spec_path.display()))?,
    )
    .with_context(|| format!("parsing {}", spec_path.display()))?;
    let timing_mode = match value(rest, "--timing-mode").unwrap_or("background") {
        "background" => TimingMode::Background,
        "interactive" => TimingMode::Interactive,
        other => bail!("--timing-mode {other:?}: background or interactive"),
    };
    let passes = value(rest, "--passes")
        .map(str::parse)
        .transpose()?
        .unwrap_or(spec.passes);
    let threads = value(rest, "--threads").map(str::parse).transpose()?;
    let profile = if rest.iter().any(|a| a == "--normal") {
        Profile::Normal
    } else {
        Profile::Dev
    };

    println!("== build parliq-worker (release, backend-ort)");
    run(cmd(
        "cargo",
        &["build", "--release", "--locked", "-p", "parliq-worker"],
    )
    .current_dir(&root))?;
    let target = output(
        cmd(
            "cargo",
            &["metadata", "--format-version", "1", "--no-deps", "--locked"],
        )
        .current_dir(&root),
    )
    .ok()
    .and_then(|m| serde_json::from_str::<serde_json::Value>(&m).ok())
    .and_then(|v| v["target_directory"].as_str().map(PathBuf::from))
    .unwrap_or_else(|| root.join("target"));
    let worker_exe = target.join("release/parliq-worker");

    let reg = Registry::new(&parliq_store::data_dir(profile, &app_support_root(rest)?));
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let seeds = models::legacy_s1_dirs(std::env::var_os("PARLIQ_MODELS"), &home);
    let resolve = |id: &str| -> Result<models::InstalledModel> {
        let id = ModelId::new(id)?;
        reg.resolve(&id, &seeds)
            .with_context(|| format!("model {id} (fetch it: cargo xtask model fetch {id} --dev)"))
    };
    let items = load_items(&root, &spec, &|id| Ok(resolve(id)?.dir))?;
    println!(
        "== {} clip(s), {:.1} s of audio, {} pass(es), timing {:?}",
        items.len(),
        items
            .iter()
            .map(|i| i.pcm.len() as f64 / 16_000.0)
            .sum::<f64>(),
        passes,
        timing_mode
    );

    let opts = RunOptions {
        worker_exe,
        worker_env: vec![("PARLIQ_WORKER_LOG".into(), "warn".into())],
        passes,
        timing_mode,
        engine_threads: threads,
        prepare_timeout: Duration::from_secs(120),
        unit_timeout: Duration::from_secs(600),
        warmup: true,
        cleanup: Default::default(),
        vocab: Vec::new(),
    };
    let mut candidates = Vec::new();
    for c in &spec.candidates {
        let m = resolve(&c.model)?;
        let adapter = m.manifest.adapter_id.clone();
        let cand = Candidate {
            model: VerifiedModelInput {
                model: m.id.clone(),
                root_sha256: m.manifest.root_sha256,
                adapter_id: adapter.clone(),
                root: m.dir.clone(),
            },
            backend: m.manifest.backend.clone(),
            runtime: String::new(),
        };
        println!("== candidate {} ({adapter})", m.id);
        let r = run_candidate(&opts, &cand, &items);
        if let Some(e) = &r.error {
            eprintln!("  failed: {e}");
        }
        candidates.push(r);
    }

    let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
    let host = host(value(rest, "--label"));
    let run_id = format!("{}-{}-{}", now.as_secs(), spec.name, host.label);
    let report = BenchReport {
        schema_version: REPORT_SCHEMA,
        run_id: run_id.clone(),
        created_at_ms: now.as_millis() as u64,
        spec: spec.name.clone(),
        snapshot: None,
        replay_mode: "offline".into(),
        timing_mode,
        passes,
        host,
        candidates,
    };
    let dir = root.join("results/bench").join(&run_id);
    std::fs::create_dir_all(&dir)?;
    std::fs::write(
        dir.join("scorecard.json"),
        serde_json::to_string_pretty(&report)?,
    )?;
    let md = report.to_markdown();
    std::fs::write(dir.join("scorecard.md"), &md)?;
    println!("{md}");
    println!(
        "wrote {}/scorecard.{{json,md}}",
        dir.strip_prefix(&root).unwrap_or(&dir).display()
    );
    if rest.iter().any(|a| a == "--record") {
        let date = output(&mut cmd("date", &["-u", "+%Y-%m-%d"]))?;
        let rec = root.join("bench/labs").join(&report.host.label);
        std::fs::create_dir_all(&rec)?;
        let stem = format!("{date}-{}", spec.name);
        std::fs::copy(dir.join("scorecard.json"), rec.join(format!("{stem}.json")))?;
        std::fs::copy(dir.join("scorecard.md"), rec.join(format!("{stem}.md")))?;
        println!(
            "recorded bench/labs/{}/{stem}.{{json,md}}",
            report.host.label
        );
    }
    if report.candidates.iter().any(|c| c.status != "completed") {
        bail!("a candidate failed (see the scorecard)");
    }
    Ok(())
}
