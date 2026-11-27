//! `cargo xtask bench` (08, 09 §1 rule 4, §6): the Labs bench from the CLI.
//!
//! - `bench <spec>`: fixture clips from `bench/specs/<spec>.json`.
//! - `bench --corpus <id> --models a,b`: a History corpus (`pinned`, `golden`, any
//!   `bench_corpus_takes` corpus). Takes the profile's instance lock (so the agent must not
//!   be running), reads each take's sealed spool under an audio lease (ADR-063), verifies
//!   its digest, freezes a snapshot and stores the run, attempts and per-unit results
//!   (02b §Bench schema).
//! - `bench cleanup-ab (--from <scorecard.json> | --corpus <id>) --a <style> --b <style>`:
//!   09 §5.1 over frozen raw transcripts, no worker.
//!
//! Every audio run builds `parliq-worker` (release, `backend-ort`), runs one fresh worker
//! per candidate and writes `results/bench/<run>/{scorecard.json, scorecard.md,
//! scorecard.csv, takes.csv}`, labelled with the host. Only M1 Pro numbers are budgets.

use crate::sh::{cmd, git_rev, output, output_any, run};
use anyhow::{Context, Result, bail, ensure};
use parliq_core::{ModelId, Profile, SampleIndex, Transcript};
use parliq_ipc::bench::{BenchProgressView, CorpusFilter, REFERENCE_CLIPS};
use parliq_ipc::worker::{TimingMode, VerifiedModelInput};
use parliq_labs::bench::{
    BenchItem, BenchReport, Candidate, CleanupSpec, CleanupStyle, HostStamp, REPORT_SCHEMA,
    RunControl, RunOptions, SnapshotStamp, load_wav_i16, run_candidate_with,
};
use parliq_labs::cleanup_ab::{self, AbItem};
use parliq_labs::run::{self, Frozen};
use parliq_store::models::{self, Registry};
use parliq_store::{Store, StoreHandle, StoreOptions};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const USAGE: &str = "\
usage: cargo xtask bench <spec> [options]
       cargo xtask bench --corpus <id> --models <id,id…> [--history <dir>] [options]
       cargo xtask bench pin --history <dir> [--limit N]   (pins the newest N takes, default 20)
       cargo xtask bench cleanup-ab (--from <scorecard.json> | --corpus <id> [--history <dir>]
                         | --suite cleanup-fast|cleanup-full)
                         [--a off] [--b light] [--lists off|labels|labels+commands]
                         [--a-lists …] [--b-lists …]
  <spec>        a name under bench/specs/ (e.g. `ort-e2e`) or a path to a spec JSON
  --corpus      History corpus: `pinned` (last 50 pinned takes), `golden`, or any corpus with
                bench_corpus_takes rows; or `fixtures:reference-clips` (every installed
                model's pinned reference clips), stored in History too (a fresh --history is
                created). Needs the agent stopped (instance lock); Studio › Labs runs the
                same code inside the agent.
  --history     History directory (default: the profile's data directory)
  options: [--label <host>] [--timing-mode background|interactive] [--passes N] [--threads N]
           [--cleanup off|verbatim|light|as_i_type] [--no-warmup] [--normal] [--root <dir>]
           [--record]
  Writes results/bench/<run>/scorecard.{json,md,csv} and takes.csv; --record also writes
  bench/labs/<host>/<date>-<name>.{json,md,csv}. Models come from the Parliq Dev registry
  unless --normal (fetch them first: cargo xtask model fetch <id> --dev).
";

#[derive(Deserialize)]
struct Spec {
    name: String,
    candidates: Vec<SpecCandidate>,
    items: Vec<SpecItem>,
    #[serde(default = "one")]
    passes: u16,
    #[serde(default)]
    cleanup: Option<CleanupSpec>,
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
    #[serde(default)]
    expected_terms: Vec<String>,
    #[serde(default)]
    tags: Vec<String>,
}

const VALUE_FLAGS: &[&str] = &[
    "--label",
    "--timing-mode",
    "--passes",
    "--threads",
    "--root",
    "--corpus",
    "--models",
    "--history",
    "--cleanup",
    "--from",
    "--a",
    "--b",
    "--lists",
];

fn value<'a>(rest: &'a [String], flag: &str) -> Option<&'a str> {
    rest.iter()
        .position(|a| a == flag)
        .and_then(|i| rest.get(i + 1))
        .map(String::as_str)
}

fn positional(rest: &[String]) -> Vec<&str> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            a if VALUE_FLAGS.contains(&a) => i += 2,
            a if a.starts_with("--") => i += 1,
            a => {
                out.push(a);
                i += 1;
            }
        }
    }
    out
}

pub(crate) fn app_support_root(rest: &[String]) -> Result<PathBuf> {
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

fn profile(rest: &[String]) -> Profile {
    if rest.iter().any(|a| a == "--normal") {
        Profile::Normal
    } else {
        Profile::Dev
    }
}

fn stem(p: &Path) -> String {
    p.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn item(id: String, path: &Path, reference: Option<String>, it: &SpecItem) -> Result<BenchItem> {
    let mut b = BenchItem::external(id, load_wav_i16(path)?, reference);
    b.expected_terms = it.expected_terms.clone();
    b.tags = it.tags.clone();
    Ok(b)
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
                let id = it.id.clone().unwrap_or_else(|| stem(&path));
                out.push(item(id, &path, it.reference.clone(), it)?);
            }
            (Some(p), None, Some(m)) => {
                let path = model_dir(m)?.join(p);
                let id = it.id.clone().unwrap_or_else(|| stem(&path));
                out.push(item(id, &path, it.reference.clone(), it)?);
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
                    out.push(item(s, &f, reference, it)?);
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

pub fn host(label: Option<&str>) -> HostStamp {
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

/// Builds the release worker (default features: `backend-ort`) and returns its path.
pub fn build_worker(root: &Path) -> Result<PathBuf> {
    println!("== build parliq-worker (release, default backends: ORT, and Core ML on macOS)");
    run(cmd(
        "cargo",
        &["build", "--release", "--locked", "-p", "parliq-worker"],
    )
    .current_dir(root))?;
    let target = output(
        cmd(
            "cargo",
            &["metadata", "--format-version", "1", "--no-deps", "--locked"],
        )
        .current_dir(root),
    )
    .ok()
    .and_then(|m| serde_json::from_str::<serde_json::Value>(&m).ok())
    .and_then(|v| v["target_directory"].as_str().map(PathBuf::from))
    .unwrap_or_else(|| root.join("target"));
    Ok(target.join("release/parliq-worker"))
}

/// Resolves model ids in the profile's registry.
pub struct Resolver {
    reg: Registry,
    seeds: Vec<PathBuf>,
}

impl Resolver {
    pub fn new(profile: Profile, app_support: &Path) -> Self {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        Self {
            reg: Registry::new(&parliq_store::data_dir(profile, app_support)),
            seeds: models::legacy_s1_dirs(std::env::var_os("PARLIQ_MODELS"), &home),
        }
    }

    pub fn resolve(&self, id: &str) -> Result<models::InstalledModel> {
        let id = ModelId::new(id)?;
        self.reg
            .resolve(&id, &self.seeds)
            .with_context(|| format!("model {id} (fetch it: cargo xtask model fetch {id} --dev)"))
    }

    pub fn candidate(&self, id: &str) -> Result<Candidate> {
        let m = self.resolve(id)?;
        Ok(Candidate {
            model: VerifiedModelInput {
                model: m.id.clone(),
                root_sha256: m.manifest.root_sha256,
                adapter_id: m.manifest.adapter_id.clone(),
                root: m.dir.clone(),
            },
            backend: m.manifest.backend.clone(),
            runtime: String::new(),
        })
    }
}

/// History opened for a bench: the store (its own writer) under the profile's instance
/// lock, so it never shares the database with a running agent (02b).
struct History {
    dir: PathBuf,
    store: Store,
    _lock: std::fs::File,
}

impl History {
    /// `create`: a fixture-corpus run may start a fresh History (it needs no takes).
    fn open(dir: &Path, create: bool) -> Result<Self> {
        ensure!(
            create || dir.join(parliq_store::DB_FILE).exists(),
            "no History at {}",
            dir.display()
        );
        std::fs::create_dir_all(dir)?;
        let lock = std::fs::File::create(dir.join("agent.lock"))?;
        if lock.try_lock().is_err() {
            bail!(
                "the agent holds History's instance lock ({}): quit Parliq first (the agent's own bench runs from Studio)",
                dir.display()
            );
        }
        let (store, _) = Store::open(dir, StoreOptions::default())?;
        Ok(Self {
            dir: dir.to_path_buf(),
            store,
            _lock: lock,
        })
    }

    fn handle(&self) -> StoreHandle {
        self.store.handle()
    }
}

fn history_dir(rest: &[String]) -> Result<PathBuf> {
    Ok(match value(rest, "--history") {
        Some(d) => PathBuf::from(d),
        None => parliq_store::data_dir(profile(rest), &app_support_root(rest)?),
    })
}

/// Reads a History corpus into frozen items (`parliq_labs::run`, shared with the agent).
fn history_items(h: &History, corpus: &str, with_audio: bool) -> Result<Frozen> {
    let f = run::history_corpus(
        &h.store.reader()?,
        &h.store.leases(),
        &h.dir.join("takes"),
        corpus,
        &CorpusFilter::default(),
        with_audio,
    )
    .map_err(anyhow::Error::msg)?;
    if f.skipped > 0 {
        println!(
            "  {} take(s) skipped (audio not sealed, expired or unreadable)",
            f.skipped
        );
    }
    Ok(f)
}

fn cleanup_arg(v: Option<&str>, lists: Option<&str>, default: CleanupStyle) -> Result<CleanupSpec> {
    let style = match v {
        Some(s) => CleanupStyle::parse(s).with_context(|| format!("cleanup style {s:?}"))?,
        None => default,
    };
    let lists = match lists {
        None => None,
        Some(l) => Some(
            serde_json::from_value(serde_json::Value::String(l.into()))
                .with_context(|| format!("--lists {l:?}"))?,
        ),
    };
    Ok(CleanupSpec {
        style,
        lists,
        ..CleanupSpec::default()
    })
}

fn write_outputs(root: &Path, report: &BenchReport, record: bool) -> Result<PathBuf> {
    let dir = root.join("results/bench").join(&report.run_id);
    std::fs::create_dir_all(&dir)?;
    std::fs::write(
        dir.join("scorecard.json"),
        serde_json::to_string_pretty(report)?,
    )?;
    let md = report.to_markdown();
    std::fs::write(dir.join("scorecard.md"), &md)?;
    std::fs::write(dir.join("scorecard.csv"), report.scorecard_csv())?;
    std::fs::write(dir.join("takes.csv"), report.takes_csv())?;
    println!("{md}");
    println!(
        "wrote {}/{{scorecard.json,scorecard.md,scorecard.csv,takes.csv}}",
        dir.strip_prefix(root).unwrap_or(&dir).display()
    );
    if record {
        let date = output(&mut cmd("date", &["-u", "+%Y-%m-%d"]))?;
        let rec = root.join("bench/labs").join(&report.host.label);
        std::fs::create_dir_all(&rec)?;
        let stem = format!("{date}-{}", report.spec);
        for ext in ["json", "md", "csv"] {
            std::fs::copy(
                dir.join(format!("scorecard.{ext}")),
                rec.join(format!("{stem}.{ext}")),
            )?;
        }
        println!(
            "recorded bench/labs/{}/{stem}.{{json,md,csv}}",
            report.host.label
        );
    }
    Ok(dir)
}

pub fn bench(rest: &[String]) -> Result<()> {
    match rest.first().map(String::as_str) {
        Some("cleanup-ab") => return cleanup_ab_cmd(&rest[1..]),
        Some("pin") => return pin_cmd(&rest[1..]),
        _ => {}
    }
    let pos = positional(rest);
    let corpus = value(rest, "--corpus");
    let root = crate::root();
    let spec: Option<Spec> = match (pos.first(), corpus) {
        (Some(s), None) => {
            let p = if s.ends_with(".json") {
                PathBuf::from(s)
            } else {
                root.join("bench/specs").join(format!("{s}.json"))
            };
            Some(
                serde_json::from_str(
                    &std::fs::read_to_string(&p)
                        .with_context(|| format!("reading {}", p.display()))?,
                )
                .with_context(|| format!("parsing {}", p.display()))?,
            )
        }
        (None, Some(_)) => None,
        _ => {
            eprint!("{USAGE}");
            bail!("bench: give a <spec> or --corpus <id>");
        }
    };
    let timing_mode = match value(rest, "--timing-mode").unwrap_or("background") {
        "background" => TimingMode::Background,
        "interactive" => TimingMode::Interactive,
        other => bail!("--timing-mode {other:?}: background or interactive"),
    };
    let passes = value(rest, "--passes")
        .map(str::parse)
        .transpose()?
        .unwrap_or(spec.as_ref().map_or(1, |s| s.passes));
    let threads = value(rest, "--threads").map(str::parse).transpose()?;
    let resolver = Resolver::new(profile(rest), &app_support_root(rest)?);
    let cleanup = match value(rest, "--cleanup") {
        Some(_) => cleanup_arg(
            value(rest, "--cleanup"),
            value(rest, "--lists"),
            CleanupStyle::Off,
        )?,
        None => spec
            .as_ref()
            .and_then(|s| s.cleanup.clone())
            .unwrap_or_default(),
    };
    let model_ids: Vec<String> = match (&spec, value(rest, "--models")) {
        (_, Some(m)) => m.split(',').map(str::to_owned).collect(),
        (Some(s), None) => s.candidates.iter().map(|c| c.model.clone()).collect(),
        (None, None) => bail!("--corpus needs --models <id,id…>"),
    };

    let history = match corpus {
        Some(c) => Some(History::open(&history_dir(rest)?, c == REFERENCE_CLIPS)?),
        None => None,
    };
    let (items, frozen, name) = match (&spec, corpus, &history) {
        (Some(s), _, _) => (
            load_items(&root, s, &|id| Ok(resolver.resolve(id)?.dir))?,
            None,
            s.name.clone(),
        ),
        (None, Some(c), Some(_)) if c == REFERENCE_CLIPS => {
            // Every installed model's clips, as the agent freezes them (not only the
            // candidates'), so the same corpus id means the same snapshot.
            let mut ids: Vec<String> = models::catalog::all().map(|m| m.id.to_string()).collect();
            ids.extend(
                model_ids
                    .iter()
                    .filter(|m| !ids.contains(m))
                    .cloned()
                    .collect::<Vec<_>>(),
            );
            let models: Vec<_> = ids
                .iter()
                .filter_map(|id| resolver.resolve(id).ok())
                .collect();
            let mut f = run::reference_clips(&models).map_err(anyhow::Error::msg)?;
            (
                std::mem::take(&mut f.items),
                Some(f),
                "reference-clips".into(),
            )
        }
        (None, Some(c), Some(h)) => {
            let mut f = history_items(h, c, true)?;
            (std::mem::take(&mut f.items), Some(f), format!("corpus-{c}"))
        }
        _ => bail!("unreachable: spec or corpus"),
    };
    let worker_exe = build_worker(&root)?;
    println!(
        "== {} item(s), {:.1} s of audio, {} pass(es), timing {:?}, cleanup {}",
        items.len(),
        items
            .iter()
            .map(|i| i.pcm.len() as f64 / 16_000.0)
            .sum::<f64>(),
        passes,
        timing_mode,
        cleanup.style.name()
    );
    let opts = RunOptions {
        worker_exe,
        worker_env: vec![("PARLIQ_WORKER_LOG".into(), "warn".into())],
        passes,
        timing_mode,
        engine_threads: threads,
        prepare_timeout: Duration::from_secs(120),
        unit_timeout: Duration::from_secs(600),
        warmup: !rest.iter().any(|a| a == "--no-warmup"),
        cleanup: cleanup.clone(),
        vocab: Vec::new(),
        repeat: false,
    };
    let host = host(value(rest, "--label"));
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
    let run_id = format!("{}-{}-{}", now.as_secs(), name, host.label);
    let cands: Vec<run::RunCandidate> = model_ids
        .iter()
        .map(|id| {
            Ok(run::RunCandidate {
                candidate: resolver.candidate(id)?,
                cleanup: cleanup.clone(),
            })
        })
        .collect::<Result<_>>()?;

    // History runs store the snapshot, run, attempts and units (02b), as the agent does.
    let (candidates, snapshot_stamp) = match (&history, frozen) {
        (Some(h), Some(mut f)) => {
            let stored = run::admit(
                &h.handle(),
                &f,
                timing_mode,
                passes,
                serde_json::to_string(&host)?,
            )
            .map_err(anyhow::Error::msg)?;
            f.items = items;
            let progress = |p: &BenchProgressView| {
                if p.done == 0 || p.stage.finished() {
                    println!("== {} {}/{} {:?}", p.model, p.done, p.total, p.stage);
                }
            };
            let reports = run::run_attempts(
                &h.handle(),
                &stored,
                &opts,
                &cands,
                &f.items,
                run::AttemptControl {
                    progress: Some(&progress),
                    ..run::AttemptControl::default()
                },
            )
            .map_err(anyhow::Error::msg)?;
            println!(
                "== stored bench run {} in {}",
                stored.run_id,
                h.dir.display()
            );
            let stamp = SnapshotStamp {
                corpus_id: f.corpus_id.clone(),
                snapshot_id: Some(stored.snapshot_id),
                snapshot_sha256: stored.snapshot_sha256,
                item_count: f.snapshot.len() as u32,
                total_audio_sec: f.audio_sec(),
            };
            (reports, Some(stamp))
        }
        _ => {
            let mut reports = Vec::new();
            for c in &cands {
                println!(
                    "== candidate {} ({})",
                    c.candidate.model.model, c.candidate.model.adapter_id
                );
                let r = run_candidate_with(&opts, &c.candidate, &items, RunControl::default());
                if let Some(e) = &r.error {
                    eprintln!("  failed: {e}");
                }
                reports.push(r);
            }
            (reports, None)
        }
    };

    let report = BenchReport {
        schema_version: REPORT_SCHEMA,
        run_id,
        created_at_ms: now.as_millis() as u64,
        spec: name,
        snapshot: snapshot_stamp,
        replay_mode: "offline".into(),
        timing_mode,
        passes,
        host,
        candidates,
    };
    write_outputs(&root, &report, rest.iter().any(|a| a == "--record"))?;
    if report.candidates.iter().any(|c| c.status != "completed") {
        bail!("a candidate failed (see the scorecard)");
    }
    Ok(())
}

/// `bench cleanup-ab`: 09 §5.1 over frozen raw transcripts from a scorecard or History.
fn cleanup_ab_cmd(rest: &[String]) -> Result<()> {
    let root = crate::root();
    // `--lists` sets both sides; `--a-lists` / `--b-lists` override one (09 §5.1: the
    // explicit-lists on/off pair).
    let lists = value(rest, "--lists");
    let a = cleanup_arg(
        Some(value(rest, "--a").unwrap_or("off")),
        value(rest, "--a-lists").or(lists),
        CleanupStyle::Off,
    )?;
    let b = cleanup_arg(
        Some(value(rest, "--b").unwrap_or("light")),
        value(rest, "--b-lists").or(lists),
        CleanupStyle::Light,
    )?;
    let (items, title): (Vec<AbItem>, String) =
        match (value(rest, "--from"), value(rest, "--corpus")) {
            (Some(f), None) => {
                let r: BenchReport = serde_json::from_str(
                    &std::fs::read_to_string(f).with_context(|| format!("reading {f}"))?,
                )
                .with_context(|| format!("parsing {f} (a scorecard.json from `xtask bench`)"))?;
                let c = r
                    .candidates
                    .first()
                    .context("the scorecard has no candidate")?;
                let items = c
                    .items
                    .iter()
                    .filter(|i| i.pass == 0)
                    .filter_map(|i| {
                        Some(AbItem {
                            item: BenchItem {
                                id: i.id.clone(),
                                source: i.source.clone(),
                                pcm: Vec::new(),
                                reference: i.reference.clone(),
                                reference_reviewed: i.reference_reviewed,
                                expected_terms: Vec::new(),
                                tags: i.tags.clone(),
                                capture_start: i.capture_start.clone(),
                            },
                            raw: i.raw_transcript.clone()?,
                        })
                    })
                    .collect();
                (items, format!("{} · {}", r.spec, c.model_id))
            }
            (None, Some(c)) => {
                let h = History::open(&history_dir(rest)?, false)?;
                let f = history_items(&h, c, false)?;
                let items = f
                    .items
                    .into_iter()
                    .zip(f.raws)
                    .filter_map(|(item, raw)| Some(AbItem { item, raw: raw? }))
                    .collect();
                (items, format!("corpus {c}"))
            }
            (None, None) if value(rest, "--suite").is_some() => {
                let suite = value(rest, "--suite").unwrap_or_default();
                (suite_items(&root, suite)?, suite.to_owned())
            }
            _ => bail!("cleanup-ab needs --from <scorecard.json>, --corpus <id> or --suite <name>"),
        };
    ensure!(!items.is_empty(), "no frozen raw transcripts to compare");
    let label = |c: &CleanupSpec| match c.lists {
        Some(l) => format!(
            "{} lists={}",
            c.style.name(),
            serde_json::to_value(l)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default()
        ),
        None => c.style.name().to_owned(),
    };
    let (la, lb) = (label(&a), label(&b));
    let report =
        cleanup_ab::compare(&items, (&la, &a), (&lb, &b), &[]).map_err(anyhow::Error::msg)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let slug: String = title
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let dir = root.join("results/bench").join(format!(
        "{now}-cleanup-ab-{}-vs-{}-{slug}",
        la.replace([' ', '=', '+'], "-"),
        lb.replace([' ', '=', '+'], "-")
    ));
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("ab.json"), serde_json::to_string_pretty(&report)?)?;
    let md = report.to_markdown(&title);
    std::fs::write(dir.join("ab.md"), &md)?;
    std::fs::write(dir.join("rules.csv"), report.rules_csv())?;
    println!("{md}");
    println!(
        "wrote {}/{{ab.json,ab.md,rules.csv}}",
        dir.strip_prefix(&root).unwrap_or(&dir).display()
    );
    Ok(())
}

/// `cleanup-fast` / `cleanup-full` (09 §2.1): generated from 07's fixture table, so no
/// case ID is re-listed here. Text-only cases with plain input; cases that need fixture
/// rules, injected faults or an input file are skipped. The case's expected output is the
/// reference.
fn suite_items(root: &Path, suite: &str) -> Result<Vec<AbItem>> {
    #[derive(Deserialize)]
    struct Cases {
        case: Vec<Case>,
    }
    #[derive(Deserialize)]
    struct Case {
        id: String,
        #[serde(default)]
        fast: bool,
        input: Option<String>,
        expect: Option<String>,
        rules: Option<toml::Value>,
        inject: Option<toml::Value>,
    }
    let fast = match suite {
        "cleanup-fast" => true,
        "cleanup-full" => false,
        other => bail!("--suite {other:?}: cleanup-fast or cleanup-full"),
    };
    let path = root.join("crates/parliq-clean/tests/cases.toml");
    let cases: Cases = toml::from_str(&std::fs::read_to_string(&path)?)
        .with_context(|| format!("parsing {}", path.display()))?;
    Ok(cases
        .case
        .into_iter()
        .filter(|c| (!fast || c.fast) && c.rules.is_none() && c.inject.is_none())
        .filter_map(|c| {
            let input = c.input?;
            Some(AbItem {
                item: BenchItem::external(c.id, Vec::new(), c.expect),
                raw: Transcript {
                    text: input,
                    words: Vec::new(),
                    language: Some("en".into()),
                    audio_end: SampleIndex(0),
                    fallback_reason: None,
                    stats: Default::default(),
                },
            })
        })
        .collect())
}

/// `bench pin`: pins the newest `--limit` takes of a History through the writer
/// (`StoreCmd::SetPin`, as Studio's pin will), so a run-local History (an e2e or perf
/// run's) can feed the `pinned` corpus. Takes the instance lock like any History bench.
fn pin_cmd(rest: &[String]) -> Result<()> {
    let limit: u32 = value(rest, "--limit")
        .map(str::parse)
        .transpose()?
        .unwrap_or(20);
    let h = History::open(&history_dir(rest)?, false)?;
    let rows = h
        .store
        .reader()?
        .history(&parliq_store::HistoryFilter::default(), None, limit)?;
    let now = parliq_store::now_ms();
    for r in &rows {
        h.handle().post_blocking(parliq_store::StoreCmd::SetPin {
            take: r.take,
            pinned: true,
            at_ms: now,
        })?;
    }
    h.handle().flush_blocking()?;
    println!("pinned {} take(s) in {}", rows.len(), h.dir.display());
    Ok(())
}
