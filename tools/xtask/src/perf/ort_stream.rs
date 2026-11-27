//! `perf ort-stream` (M7/M8 groundwork, 04 §5, 10 §3): the ORT daily-engine path on
//! desk-1, headless, CPU EP vs CUDA EP on the same fixtures.
//!
//! Every arm runs in fresh `parliq-ort-perf` processes (one per pass, arms alternating
//! A → B → A → B like 10 §3.2's paired blocks): a fixture-playing 48 kHz mic through the
//! real capture owner, the engine thread with the `parliq-ort` engine, cleanup with the
//! agent's defaults and the delivery reducer against an in-memory target. No hotkey, no
//! device, no paste into the desktop session.
//!
//! This side samples the child from outside, tagged by the phase marks it prints:
//! `/proc/<pid>/status` (VmRSS, RssAnon, RssFile) and `/proc/<pid>/stat` CPU time at
//! 10 Hz, and `nvidia-smi` at 1 Hz for the child's VRAM plus device-wide GPU utilisation
//! and power. Writes `results/perf/<unix>-ort-stream/{report.json,report.md,items.json,
//! <arm>-<pass>.ndjson}`; `--record` copies the report to `bench/perf/<host>/`.
//!
//! The CUDA arms need the CUDA 13 runtime (cudart, cuBLAS/cuBLASLt, cuRAND) and cuDNN 9;
//! `PARLIQ_CUDA_LIBS` (a `:`-separated list of directories) is prepended to the child's
//! `LD_LIBRARY_PATH`, otherwise the system's are used. An arm that fails to load is
//! reported with its error and the rest of the run goes on.

use super::{PerfOpts, record, round3, stats};
use crate::sh::{cmd, git_rev, output, output_any, run};
use anyhow::{Context, Result, ensure};
use parliq_core::Profile;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const INT8: &str = "nemotron-en-ort-1120ms-int8";
const FP32: &str = "nemotron-en-ort-1120ms-fp32";

#[derive(Clone, Copy, Debug)]
struct Arm {
    name: &'static str,
    model: &'static str,
    cuda: bool,
    step_on_ep: bool,
    what: &'static str,
}

const ARMS: &[Arm] = &[
    Arm {
        name: "cpu-int8",
        model: INT8,
        cuda: false,
        step_on_ep: false,
        what: "CPU EP, INT8 export (today's worker engine)",
    },
    Arm {
        name: "cuda-fp32",
        model: FP32,
        cuda: true,
        step_on_ep: false,
        what: "CUDA EP encoder, FP32 export; predictor and joint on the CPU EP",
    },
    Arm {
        name: "cpu-fp32",
        model: FP32,
        cuda: false,
        step_on_ep: false,
        what: "CPU EP, FP32 export (same weights as cuda-fp32)",
    },
    Arm {
        name: "cuda-int8",
        model: INT8,
        cuda: true,
        step_on_ep: false,
        what: "CUDA EP, INT8 export (quantize/integer-matmul nodes fall back to the CPU)",
    },
    Arm {
        name: "cuda-fp32-step",
        model: FP32,
        cuda: true,
        step_on_ep: true,
        what: "CUDA EP for encoder, predictor and joint, FP32 export",
    },
];

const DEFAULT_ARMS: &str = "cpu-int8,cuda-fp32";

/// The clips with a known reference (WER is a sanity column here, not S2's scorer).
fn references() -> BTreeMap<&'static str, &'static str> {
    BTreeMap::from([
        ("hello", "Hello world."),
        (
            "librispeech-0",
            "AFTER EARLY NIGHTFALL THE YELLOW LAMPS WOULD LIGHT UP HERE AND THERE THE SQUALID QUARTER OF THE BROTHELS",
        ),
        (
            "librispeech-1",
            "GOD AS A DIRECT CONSEQUENCE OF THE SIN WHICH MAN THUS PUNISHED HAD GIVEN HER A LOVELY CHILD WHOSE PLACE WAS ON THAT SAME DISHONOURED BOSOM TO CONNECT HER PARENT FOR EVER WITH THE RACE AND DESCENT OF MORTALS AND TO BE FINALLY A BLESSED SOUL IN HEAVEN",
        ),
    ])
}

/// The take list: the e2e fixtures, the model's two LibriSpeech clips, and one long take
/// (all of them twice, 0.4 s apart) to show release cost doesn't grow with length.
fn build_items(root: &Path, int8_dir: &Path, dir: &Path) -> Result<Vec<Value>> {
    let mut items: Vec<(String, PathBuf)> = Vec::new();
    let mut fixtures: Vec<PathBuf> = std::fs::read_dir(root.join("fixtures/e2e"))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "wav"))
        .collect();
    fixtures.sort();
    for p in fixtures {
        let id = p
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        items.push((id, p));
    }
    for i in 0..2 {
        items.push((
            format!("librispeech-{i}"),
            int8_dir.join(format!("test_wavs/{i}.wav")),
        ));
    }
    let mut long = Vec::new();
    for _ in 0..2 {
        for (_, p) in &items {
            long.extend(
                parliq_audio::wav::read_mono_16k(p).with_context(|| p.display().to_string())?,
            );
            long.extend(std::iter::repeat_n(0.0f32, 6_400));
        }
    }
    let long_path = dir.join("long.wav");
    parliq_audio::wav::write_mono_16k(&long_path, &long)?;
    items.push((format!("long-{}s", long.len() / 16_000), long_path));
    items
        .into_iter()
        .map(|(id, p)| {
            let n = parliq_audio::wav::read_mono_16k(&p)?.len();
            Ok(json!({
                "id": id,
                "wav": p.display().to_string(),
                "seconds": round3(n as f64 / 16_000.0),
            }))
        })
        .collect()
}

fn build(root: &Path, cuda: bool) -> Result<PathBuf> {
    let mut c = cmd(
        "cargo",
        &["build", "--release", "--locked", "-p", "parliq-ort-perf"],
    );
    let target = if cuda {
        // The CUDA build swaps the prebuilt ONNX Runtime for the whole graph; its own
        // target dir keeps the CPU build's artifacts intact.
        c.args(["--features", "cuda"]);
        root.join("target/ort-cuda")
    } else {
        root.join("target")
    };
    c.env("CARGO_TARGET_DIR", &target);
    run(c.current_dir(root))?;
    Ok(target.join("release/parliq-ort-perf"))
}

// ---------------------------------------------------------------------------------------
// Sampling the child

#[derive(Clone, Debug)]
struct ProcSample {
    phase: String,
    t: f64,
    rss: f64,
    anon: f64,
    file: f64,
    cpu_s: f64,
}

#[derive(Clone, Debug)]
struct GpuSample {
    phase: String,
    /// Seconds since the child was spawned.
    t: f64,
    vram_mib: Option<f64>,
    util_pct: Option<f64>,
    power_w: Option<f64>,
    pstate: Option<String>,
}

fn kib_field(status: &str, key: &str) -> Option<f64> {
    status
        .lines()
        .find(|l| l.starts_with(key))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse::<f64>().ok())
        .map(|kib| kib / 1024.0)
}

fn clk_tck() -> f64 {
    output(&mut cmd("getconf", &["CLK_TCK"]))
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(100.0)
}

/// `utime + stime` of `pid`, seconds.
fn cpu_seconds(pid: u32, tck: f64) -> Option<f64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Fields after the parenthesised command name; utime and stime are 14 and 15.
    let rest = stat.rsplit_once(')')?.1;
    let f: Vec<&str> = rest.split_whitespace().collect();
    let u: f64 = f.get(11)?.parse().ok()?;
    let s: f64 = f.get(12)?.parse().ok()?;
    Some((u + s) / tck)
}

fn nvidia_smi_present() -> bool {
    output_any(&mut cmd("nvidia-smi", &["-L"])).0
}

fn gpu_sample(pid: u32, phase: &str, t: f64) -> GpuSample {
    let apps = output_any(&mut cmd(
        "nvidia-smi",
        &[
            "--query-compute-apps=pid,used_memory",
            "--format=csv,noheader,nounits",
        ],
    ))
    .1;
    let vram_mib = apps
        .lines()
        .filter_map(|l| l.split_once(','))
        .filter(|(p, _)| p.trim().parse::<u32>().ok() == Some(pid))
        .filter_map(|(_, m)| m.trim().parse::<f64>().ok())
        .reduce(f64::max);
    let dev = output_any(&mut cmd(
        "nvidia-smi",
        &[
            "--query-gpu=utilization.gpu,power.draw,pstate",
            "--format=csv,noheader,nounits",
        ],
    ))
    .1;
    let f: Vec<&str> = dev.lines().next().unwrap_or_default().split(',').collect();
    let num = |i: usize| f.get(i).and_then(|v| v.trim().parse::<f64>().ok());
    GpuSample {
        phase: phase.to_owned(),
        t,
        vram_mib,
        util_pct: num(0),
        power_w: num(1),
        pstate: f
            .get(2)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty()),
    }
}

/// Waits (≤ 30 s) for the card to drop back to its idle P-state after the previous
/// process, so each child's baseline and idle windows start from the same place.
fn settle_gpu() {
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(30) {
        let p = output_any(&mut cmd(
            "nvidia-smi",
            &["--query-gpu=pstate", "--format=csv,noheader"],
        ))
        .1;
        if p.trim() == "P8" {
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    println!("   GPU still above P8 after 30 s; going on");
}

struct ChildRun {
    lines: Vec<Value>,
    procs: Vec<ProcSample>,
    gpus: Vec<GpuSample>,
    exit: Option<i32>,
    stderr_tail: String,
}

fn drive(mut child: Child, raw: &Path, gpu: bool) -> Result<ChildRun> {
    let pid = child.id();
    let stdout = child.stdout.take().context("child stdout")?;
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let phase = Arc::new(Mutex::new(String::from("spawn")));
    let running = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let gpus = Arc::new(Mutex::new(Vec::new()));
    let spawned = Instant::now();
    let sampler = gpu.then(|| {
        let (phase, running, gpus) = (phase.clone(), running.clone(), gpus.clone());
        std::thread::spawn(move || {
            while running.load(std::sync::atomic::Ordering::Relaxed) {
                let p = phase.lock().map(|p| p.clone()).unwrap_or_default();
                let s = gpu_sample(pid, &p, spawned.elapsed().as_secs_f64());
                if let Ok(mut g) = gpus.lock() {
                    g.push(s);
                }
                std::thread::sleep(Duration::from_millis(1_000));
            }
        })
    });
    let tck = clk_tck();
    let t0 = Instant::now();
    let mut raw_out = std::fs::File::create(raw)?;
    let mut lines = Vec::new();
    let mut procs = Vec::new();
    let exit = loop {
        while let Ok(line) = rx.try_recv() {
            writeln!(raw_out, "{line}")?;
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                if v["event"] == "phase"
                    && let (Some(p), Ok(mut cur)) = (v["phase"].as_str(), phase.lock())
                {
                    *cur = p.to_owned();
                }
                if v["event"] == "take" {
                    println!(
                        "    {:<16} key-up → transcript {:>7.1} ms  {:?}",
                        v["id"].as_str().unwrap_or("?"),
                        v["key_up_to_transcript_ms"].as_f64().unwrap_or(f64::NAN),
                        v["delivered"]
                            .as_str()
                            .unwrap_or("")
                            .chars()
                            .take(60)
                            .collect::<String>()
                    );
                }
                lines.push(v);
            }
        }
        if let Some(status) = child.try_wait()? {
            break status.code();
        }
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
        if let (Some(rss), Some(cpu_s)) = (kib_field(&status, "VmRSS:"), cpu_seconds(pid, tck)) {
            procs.push(ProcSample {
                phase: phase.lock().map(|p| p.clone()).unwrap_or_default(),
                t: t0.elapsed().as_secs_f64(),
                rss,
                anon: kib_field(&status, "RssAnon:").unwrap_or(0.0),
                file: kib_field(&status, "RssFile:").unwrap_or(0.0),
                cpu_s,
            });
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    // Lines written just before exit.
    while let Ok(line) = rx.recv_timeout(Duration::from_millis(200)) {
        writeln!(raw_out, "{line}")?;
        if let Ok(v) = serde_json::from_str::<Value>(&line) {
            lines.push(v);
        }
    }
    running.store(false, std::sync::atomic::Ordering::Relaxed);
    if let Some(s) = sampler {
        let _ = s.join();
    }
    let mut stderr_tail = String::new();
    if let Some(mut e) = child.stderr.take() {
        let _ = std::io::Read::read_to_string(&mut e, &mut stderr_tail);
    }
    let tail: String = stderr_tail
        .lines()
        .rev()
        .take(6)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n");
    let gpus = gpus.lock().map(|g| g.clone()).unwrap_or_default();
    Ok(ChildRun {
        lines,
        procs,
        gpus,
        exit,
        stderr_tail: tail,
    })
}

const PHASES: &[(&str, &str)] = &[
    ("baseline", "process up, no ORT session"),
    ("idle_warm", "model loaded and prewarmed, no take (Warm)"),
    ("takes", "paced takes, realtime preview on"),
    ("idle_after", "Warm again after the takes"),
];

/// Footprint per phase from one child's samples.
fn footprint(run: &ChildRun) -> Value {
    let mut out = Map::new();
    for (p, note) in PHASES {
        let s: Vec<&ProcSample> = run.procs.iter().filter(|s| s.phase == *p).collect();
        let g: Vec<&GpuSample> = run.gpus.iter().filter(|s| s.phase == *p).collect();
        let mean = |v: &[f64]| (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64);
        let max = |v: &[f64]| v.iter().copied().reduce(f64::max);
        let rss: Vec<f64> = s.iter().map(|x| x.rss).collect();
        let cpu_pct = match (s.first(), s.last()) {
            (Some(a), Some(b)) if b.t > a.t => Some(100.0 * (b.cpu_s - a.cpu_s) / (b.t - a.t)),
            _ => None,
        };
        let vram: Vec<f64> = g.iter().filter_map(|x| x.vram_mib).collect();
        let util: Vec<f64> = g.iter().filter_map(|x| x.util_pct).collect();
        let power: Vec<f64> = g.iter().filter_map(|x| x.power_w).collect();
        let r = |v: Option<f64>| v.map(round3);
        // The performance state the card sat in for most of the phase.
        let mut pstates: BTreeMap<&str, usize> = BTreeMap::new();
        for x in &g {
            if let Some(p) = &x.pstate {
                *pstates.entry(p.as_str()).or_default() += 1;
            }
        }
        let pstate = pstates.iter().max_by_key(|(_, n)| **n).map(|(p, _)| *p);
        // How long the card stayed above P8 into the phase (`None`: never reached P8).
        let p8_after = g.first().and_then(|first| {
            g.iter()
                .find(|x| x.pstate.as_deref() == Some("P8"))
                .map(|x| x.t - first.t)
        });
        out.insert(
            (*p).to_owned(),
            json!({
                "note": note,
                "samples": s.len(),
                "rss_mib_mean": r(mean(&rss)),
                "rss_mib_max": r(max(&rss)),
                "rss_anon_mib_max": r(max(&s.iter().map(|x| x.anon).collect::<Vec<_>>())),
                "rss_file_mib_max": r(max(&s.iter().map(|x| x.file).collect::<Vec<_>>())),
                "cpu_pct_of_one_core": r(cpu_pct),
                "vram_mib_max": r(max(&vram)),
                "gpu_util_pct_mean_device": r(mean(&util)),
                "gpu_power_w_mean_device": r(mean(&power)),
                "gpu_pstate_device": pstate,
                "gpu_p8_after_s": r(p8_after),
                "phase_s": r(g.last().zip(g.first()).map(|(l, f)| l.t - f.t)),
            }),
        );
    }
    Value::Object(out)
}

// ---------------------------------------------------------------------------------------
// The scenario

fn host_stamp(gpu: bool) -> Value {
    let get = |p: &str, a: &[&str]| {
        let (ok, s) = output_any(&mut cmd(p, a));
        if ok {
            s.trim().to_owned()
        } else {
            String::new()
        }
    };
    let cpu = std::fs::read_to_string("/proc/cpuinfo")
        .unwrap_or_default()
        .lines()
        .find(|l| l.starts_with("model name"))
        .and_then(|l| l.split_once(':'))
        .map(|(_, v)| v.trim().to_owned())
        .unwrap_or_default();
    let mem_gib = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|m| kib_field(&m, "MemTotal:"))
        .map(|mib| round3(mib / 1024.0));
    json!({
        "host": get("hostname", &["-s"]),
        "os": get("uname", &["-sr"]),
        "cpu": cpu,
        "cores": std::thread::available_parallelism().map(|n| n.get()).unwrap_or(0),
        "mem_gib": mem_gib,
        "gpu": if gpu { get("nvidia-smi", &["--query-gpu=name,driver_version,memory.total", "--format=csv,noheader"]) } else { String::new() },
        "cuda_libs": std::env::var("PARLIQ_CUDA_LIBS").map(|_| "PARLIQ_CUDA_LIBS").unwrap_or("system"),
        "load_avg_start": std::fs::read_to_string("/proc/loadavg").unwrap_or_default().trim(),
        "budget_baseline_host": false,
    })
}

fn f(v: &Value) -> Option<f64> {
    v.as_f64()
}

pub(crate) fn run_ort_stream(o: &PerfOpts) -> Result<()> {
    ensure!(
        Path::new("/proc/self/status").exists(),
        "perf ort-stream samples /proc: run it on desk-1 (Linux)"
    );
    let root = crate::root();
    let names: Vec<&str> = match o.arms.as_deref().unwrap_or(DEFAULT_ARMS) {
        "all" => ARMS.iter().map(|a| a.name).collect(),
        list => list.split(',').map(str::trim).collect(),
    };
    let arms: Vec<Arm> = names
        .iter()
        .map(|n| {
            ARMS.iter()
                .find(|a| a.name == *n)
                .copied()
                .with_context(|| {
                    format!(
                        "unknown arm {n:?} ({})",
                        ARMS.iter().map(|a| a.name).collect::<Vec<_>>().join(", ")
                    )
                })
        })
        .collect::<Result<_>>()?;
    let resolver = crate::bench::Resolver::new(Profile::Dev, &crate::bench::app_support_root(&[])?);
    let mut dirs = BTreeMap::new();
    for a in &arms {
        if !dirs.contains_key(a.model) {
            dirs.insert(a.model, resolver.resolve(a.model)?.dir);
        }
    }
    let int8_dir = match dirs.get(INT8) {
        Some(d) => d.clone(),
        None => resolver.resolve(INT8)?.dir,
    };
    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let dir = root.join(format!("results/perf/{ts}-ort-stream"));
    std::fs::create_dir_all(&dir)?;
    let items = build_items(&root, &int8_dir, &dir)?;
    let items_path = dir.join("items.json");
    std::fs::write(&items_path, serde_json::to_string_pretty(&items)?)?;

    let any_cuda = arms.iter().any(|a| a.cuda);
    let gpu = any_cuda && nvidia_smi_present();
    let mut bins = BTreeMap::new();
    if !o.no_bundle || !root.join("target/release/parliq-ort-perf").exists() {
        if arms.iter().any(|a| !a.cuda) {
            bins.insert(false, build(&root, false)?);
        }
        if any_cuda {
            bins.insert(true, build(&root, true)?);
        }
    } else {
        bins.insert(false, root.join("target/release/parliq-ort-perf"));
        bins.insert(true, root.join("target/ort-cuda/release/parliq-ort-perf"));
    }
    let ld_path = {
        let extra = std::env::var("PARLIQ_CUDA_LIBS").unwrap_or_default();
        let cur = std::env::var("LD_LIBRARY_PATH").unwrap_or_default();
        [extra, cur]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(":")
    };
    let idle_ms = (o.idle_secs * 1000).to_string();

    // Paired blocks: pass-major, arms alternating, a fresh process each.
    let mut runs: BTreeMap<&str, Vec<(usize, ChildRun)>> = BTreeMap::new();
    for pass in 0..o.passes {
        for a in &arms {
            let bin = bins.get(&a.cuda).context("arm binary")?;
            let model = dirs.get(a.model).context("model dir")?;
            println!("== {} pass {}/{} ({})", a.name, pass + 1, o.passes, a.what);
            if gpu {
                settle_gpu();
            }
            let mut c = Command::new(bin);
            c.args([
                "--model",
                &model.display().to_string(),
                "--items",
                &items_path.display().to_string(),
                "--ep",
                if a.cuda { "cuda" } else { "cpu" },
                "--idle-ms",
                &idle_ms,
            ]);
            if a.step_on_ep {
                c.arg("--step-on-ep");
            }
            if a.cuda && !ld_path.is_empty() {
                c.env("LD_LIBRARY_PATH", &ld_path);
            }
            let child = c
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .with_context(|| format!("spawning {}", bin.display()))?;
            let r = drive(child, &dir.join(format!("{}-{pass}.ndjson", a.name)), gpu)?;
            if r.exit != Some(0) {
                println!("   exit {:?}: {}", r.exit, r.stderr_tail);
            }
            runs.entry(a.name).or_default().push((pass, r));
        }
    }

    let report = summarize(o, &arms, &items, &runs, &dir, gpu)?;
    let md = markdown(&report);
    std::fs::write(
        dir.join("report.json"),
        serde_json::to_string_pretty(&report)?,
    )?;
    std::fs::write(dir.join("report.md"), &md)?;
    println!("{md}");
    println!("wrote {}", dir.join("report.json").display());
    if o.record {
        // A non-default idle window is its own record (it answers a different question).
        let name = if o.idle_secs == 20 {
            "ort-stream".to_owned()
        } else {
            format!("ort-stream-idle{}s", o.idle_secs)
        };
        record(&report, &md, &name)?;
    }
    ensure!(
        report["pass"].as_bool() == Some(true),
        "perf ort-stream checks failed"
    );
    Ok(())
}

fn summarize(
    o: &PerfOpts,
    arms: &[Arm],
    items: &[Value],
    runs: &BTreeMap<&str, Vec<(usize, ChildRun)>>,
    dir: &Path,
    gpu: bool,
) -> Result<Value> {
    let refs = references();
    let long_id = items
        .iter()
        .filter_map(|i| i["id"].as_str())
        .find(|i| i.starts_with("long-"))
        .unwrap_or("long")
        .to_owned();
    let mut arms_out = Map::new();
    let mut checks = Vec::new();
    for a in arms {
        let rs = runs.get(a.name).map(Vec::as_slice).unwrap_or_default();
        let loaded: Vec<&Value> = rs
            .iter()
            .flat_map(|(_, r)| r.lines.iter().filter(|v| v["event"] == "loaded"))
            .collect();
        let takes: Vec<&Value> = rs
            .iter()
            .flat_map(|(_, r)| r.lines.iter().filter(|v| v["event"] == "take"))
            .collect();
        let completed = rs
            .iter()
            .filter(|(_, r)| r.lines.iter().any(|v| v["event"] == "done"))
            .count();
        let errors: Vec<String> = rs
            .iter()
            .filter(|(_, r)| !r.lines.iter().any(|v| v["event"] == "done"))
            .map(|(p, r)| format!("pass {p}: exit {:?}: {}", r.exit, r.stderr_tail))
            .collect();
        let clean_exit = rs.iter().filter(|(_, r)| r.exit == Some(0)).count();
        let col = |k: &str, pred: &dyn Fn(&Value) -> bool| -> Vec<f64> {
            takes
                .iter()
                .filter(|t| pred(t))
                .filter_map(|t| f(&t[k]))
                .collect()
        };
        let flat = |k: &str| -> Vec<f64> {
            takes
                .iter()
                .flat_map(|t| t[k].as_array().cloned().unwrap_or_default())
                .filter_map(|v| v.as_f64())
                .collect()
        };
        let all = |_: &Value| true;
        // The first take of each process is the cold one (mic opened at the press, the
        // engine's first real take after prewarm).
        let first = |t: &Value| t["index"] == 0;
        let warm = |t: &Value| t["index"] != 0;
        let mut by_item = Map::new();
        let mut wer = Map::new();
        let mut stable = true;
        for it in items {
            let id = it["id"].as_str().unwrap_or_default();
            let mine: Vec<&&Value> = takes.iter().filter(|t| t["id"] == id).collect();
            let texts: Vec<&str> = mine
                .iter()
                .filter_map(|t| t["delivered"].as_str())
                .collect();
            let same = texts.windows(2).all(|w| w[0] == w[1]);
            stable &= same;
            if let (Some(r), Some(t)) = (refs.get(id), texts.first()) {
                wer.insert(id.into(), json!(round3(crate::e2e::wer(r, t))));
            }
            by_item.insert(
                id.into(),
                json!({
                    "seconds": it["seconds"],
                    "key_up_to_transcript_ms": stats(&mine.iter().filter_map(|t| f(&t["key_up_to_transcript_ms"])).collect::<Vec<_>>()),
                    "fence_to_transcript_ms": stats(&mine.iter().filter_map(|t| f(&t["fence_to_transcript_ms"])).collect::<Vec<_>>()),
                    "chunk_compute_mean_ms": stats(&mine.iter().filter_map(|t| f(&t["chunk_compute_mean_ms"])).collect::<Vec<_>>()),
                    "same_text_every_pass": same,
                    "delivered": texts.first(),
                }),
            );
        }
        let receipts_ok = takes.iter().all(|t| {
            t["receipt"]["outcome"] == "Inserted"
                && t["receipt"]["evidence"] == "ExactText"
                && t["receipt"]["clipboard"] == "Restored"
        });
        let fallbacks = takes
            .iter()
            .filter(|t| !t["fallback_reason"].is_null())
            .count();
        let footprints: Vec<Value> = rs.iter().map(|(_, r)| footprint(r)).collect();
        // Per phase: the worst pass for maxima, the mean of passes for means.
        let mut fp = Map::new();
        for (p, note) in PHASES {
            let rows: Vec<&Value> = footprints.iter().map(|x| &x[*p]).collect();
            let maxk = |k: &str| rows.iter().filter_map(|r| f(&r[k])).reduce(f64::max);
            let meank = |k: &str| {
                let v: Vec<f64> = rows.iter().filter_map(|r| f(&r[k])).collect();
                (!v.is_empty()).then(|| round3(v.iter().sum::<f64>() / v.len() as f64))
            };
            fp.insert(
                (*p).to_owned(),
                json!({
                    "note": note,
                    "rss_mib_mean": meank("rss_mib_mean"),
                    "rss_mib_max": maxk("rss_mib_max"),
                    "rss_anon_mib_max": maxk("rss_anon_mib_max"),
                    "rss_file_mib_max": maxk("rss_file_mib_max"),
                    "cpu_pct_of_one_core": meank("cpu_pct_of_one_core"),
                    "vram_mib_max": maxk("vram_mib_max"),
                    "gpu_util_pct_mean_device": meank("gpu_util_pct_mean_device"),
                    "gpu_power_w_mean_device": meank("gpu_power_w_mean_device"),
                    "gpu_pstate_device_per_pass": rows.iter().map(|r| r["gpu_pstate_device"].clone()).collect::<Vec<_>>(),
                    "gpu_p8_after_s_per_pass": rows.iter().map(|r| r["gpu_p8_after_s"].clone()).collect::<Vec<_>>(),
                }),
            );
        }
        let release_long = stats(&col("key_up_to_transcript_ms", &|t: &Value| {
            t["id"] == long_id.as_str()
        }));
        let release_ls1 = stats(&col("key_up_to_transcript_ms", &|t: &Value| {
            t["id"] == "librispeech-1"
        }));
        let flat_ok = match (f(&release_long["p50"]), f(&release_ls1["p50"])) {
            (Some(l), Some(s)) => l <= 2.0 * s + 20.0,
            _ => false,
        };
        checks.push(json!({
            "name": format!("{}: every pass completed", a.name),
            "pass": completed == o.passes && errors.is_empty(),
            "detail": if errors.is_empty() { format!("{completed}/{}", o.passes) } else { errors.join(" | ") },
        }));
        let ended = rs
            .iter()
            .filter(|(_, r)| {
                r.exit == Some(0)
                    && r.lines
                        .iter()
                        .any(|v| v["event"] == "done" && v["engine_thread_ended"] == true)
            })
            .count();
        checks.push(json!({
            "name": format!("{}: the engine thread ended and the process exited 0", a.name),
            "pass": ended == o.passes,
            "detail": format!("{ended}/{}", o.passes),
        }));
        if completed > 0 {
            checks.push(json!({
                "name": format!("{}: every take delivered (Inserted, ExactText, clipboard Restored)", a.name),
                "pass": receipts_ok && !takes.is_empty(),
                "detail": format!("{} takes", takes.len()),
            }));
            checks.push(json!({
                "name": format!("{}: no fenced replay", a.name),
                "pass": fallbacks == 0,
                "detail": format!("{fallbacks} fallbacks"),
            }));
            checks.push(json!({
                "name": format!("{}: release does not grow with take length ({long_id} vs librispeech-1 p50, ≤ 2× + 20 ms)", a.name),
                "pass": flat_ok,
                "detail": format!("{} vs {} ms", release_long["p50"], release_ls1["p50"]),
            }));
        }
        let first_loaded = loaded.first();
        arms_out.insert(
            a.name.into(),
            json!({
                "what": a.what,
                "model": a.model,
                "ep": if a.cuda { "cuda" } else { "cpu" },
                "step_on_ep": a.step_on_ep,
                "runtime": first_loaded.map(|l| l["runtime"].clone()),
                "passes_completed": completed,
                "clean_exits": clean_exit,
                "errors": errors,
                "first_call": {
                    "load_ms": stats(&loaded.iter().filter_map(|l| f(&l["load_ms"])).collect::<Vec<_>>()),
                    "prewarm_ms": stats(&loaded.iter().filter_map(|l| f(&l["prewarm_ms"])).collect::<Vec<_>>()),
                    "first_take_key_up_to_transcript_ms": stats(&col("key_up_to_transcript_ms", &first)),
                },
                "metrics": {
                    "key_up_to_transcript_ms": stats(&col("key_up_to_transcript_ms", &all)),
                    "key_up_to_transcript_warm_ms": stats(&col("key_up_to_transcript_ms", &warm)),
                    "key_up_to_fence_ms": stats(&col("key_up_to_fence_ms", &all)),
                    "fence_to_transcript_ms": stats(&col("fence_to_transcript_ms", &all)),
                    "clean_ms": stats(&col("clean_ms", &all)),
                    "deliver_sim_ms": stats(&col("deliver_sim_ms", &all)),
                    "key_up_to_text_ready_ms": stats(&col("key_up_to_text_ready_ms", &all)),
                    "press_to_listening_warm_ms": stats(&col("press_to_listening_ms", &warm)),
                    "preview_cadence_ms": stats(&flat("preview_cadence_ms")),
                    "preview_lag_ms": stats(&flat("preview_lag_ms")),
                    "chunk_compute_mean_ms": stats(&col("chunk_compute_mean_ms", &all)),
                },
                "footprint": fp,
                "footprint_per_pass": footprints,
                "wer": wer,
                "same_text_every_pass": stable,
                "by_item": by_item,
            }),
        );
    }
    let pass = checks.iter().all(|c| c["pass"] == true);
    Ok(json!({
        "schema": "parliq.perf.v1",
        "scenario": "ort-stream",
        "commit": git_rev(),
        "host": host_stamp(gpu),
        "budget_eligible": false,
        "note": "desk-1 functional numbers for M7/M8 groundwork: harness key edges, a fixture-playing mic, delivery into an in-memory target. No 10 §1 budget is judged; M8 sets Linux budgets from xtask perf with real edges.",
        "config": {
            "arms": arms.iter().map(|a| a.name).collect::<Vec<_>>(),
            "passes": o.passes,
            "idle_secs": o.idle_secs,
            "items": items,
            "results_dir": dir.display().to_string(),
            "sampling": "/proc/<pid> at 10 Hz; nvidia-smi at 1 Hz (VRAM per pid; utilisation and power are device-wide)",
        },
        "arms": arms_out,
        "checks": checks,
        "pass": pass,
    }))
}

fn cell(v: &Value) -> String {
    match v.as_f64() {
        Some(x) if x.abs() >= 100.0 => format!("{x:.0}"),
        Some(x) => format!("{x:.1}"),
        None => "–".into(),
    }
}

fn p50_p95(v: &Value) -> String {
    if v["n"].as_u64().unwrap_or(0) == 0 {
        return "–".into();
    }
    format!("{} / {}", cell(&v["p50"]), cell(&v["p95"]))
}

fn markdown(r: &Value) -> String {
    let mut s = String::new();
    let h = &r["host"];
    s.push_str(&format!(
        "# perf ort-stream · {} · {}\n\n{} · {} · {}\n\nFunctional (desk-1, harness edges, in-memory delivery); `budget_eligible: false`. Passes: {}.\n\n",
        h["host"].as_str().unwrap_or("?"),
        r["commit"].as_str().unwrap_or("?"),
        h["cpu"].as_str().unwrap_or("?"),
        h["gpu"].as_str().unwrap_or(""),
        h["os"].as_str().unwrap_or(""),
        r["config"]["passes"],
    ));
    let arms = r["arms"].as_object().cloned().unwrap_or_default();
    s.push_str("| Row (p50 / p95 ms unless noted) |");
    for k in arms.keys() {
        s.push_str(&format!(" {k} |"));
    }
    s.push_str("\n|---|");
    for _ in arms.keys() {
        s.push_str("---|");
    }
    s.push('\n');
    type Row<'a> = (&'a str, &'a dyn Fn(&Value) -> String);
    let rows: &[Row] = &[
        ("Runtime", &|a| {
            a["runtime"]
                .as_str()
                .unwrap_or("–")
                .replace("ONNX Runtime ", "ORT ")
        }),
        ("Model", &|a| a["model"].as_str().unwrap_or("–").to_owned()),
        ("Load (session create)", &|a| {
            p50_p95(&a["first_call"]["load_ms"])
        }),
        ("Prewarm (first run)", &|a| {
            p50_p95(&a["first_call"]["prewarm_ms"])
        }),
        ("First take key-up → transcript", &|a| {
            p50_p95(&a["first_call"]["first_take_key_up_to_transcript_ms"])
        }),
        ("Key-up → transcript (all takes)", &|a| {
            p50_p95(&a["metrics"]["key_up_to_transcript_ms"])
        }),
        ("Key-up → transcript (warm takes)", &|a| {
            p50_p95(&a["metrics"]["key_up_to_transcript_warm_ms"])
        }),
        ("  key-up → fence (I0)", &|a| {
            p50_p95(&a["metrics"]["key_up_to_fence_ms"])
        }),
        ("  fence → transcript (I1)", &|a| {
            p50_p95(&a["metrics"]["fence_to_transcript_ms"])
        }),
        ("Cleanup", &|a| p50_p95(&a["metrics"]["clean_ms"])),
        ("Key-up → text ready (I0+I1+clean+sim. delivery)", &|a| {
            p50_p95(&a["metrics"]["key_up_to_text_ready_ms"])
        }),
        ("Encoder chunk compute (mean per take)", &|a| {
            p50_p95(&a["metrics"]["chunk_compute_mean_ms"])
        }),
        ("Preview cadence", &|a| {
            p50_p95(&a["metrics"]["preview_cadence_ms"])
        }),
        ("Preview lag behind audio", &|a| {
            p50_p95(&a["metrics"]["preview_lag_ms"])
        }),
        ("RSS idle Warm (MiB, mean)", &|a| {
            cell(&a["footprint"]["idle_warm"]["rss_mib_mean"])
        }),
        ("RSS during takes (MiB, max)", &|a| {
            cell(&a["footprint"]["takes"]["rss_mib_max"])
        }),
        ("RSS baseline, no session (MiB)", &|a| {
            cell(&a["footprint"]["baseline"]["rss_mib_mean"])
        }),
        ("VRAM idle Warm (MiB, max)", &|a| {
            cell(&a["footprint"]["idle_warm"]["vram_mib_max"])
        }),
        ("VRAM during takes (MiB, max)", &|a| {
            cell(&a["footprint"]["takes"]["vram_mib_max"])
        }),
        ("CPU idle Warm (% of a core)", &|a| {
            cell(&a["footprint"]["idle_warm"]["cpu_pct_of_one_core"])
        }),
        ("CPU during takes (% of a core)", &|a| {
            cell(&a["footprint"]["takes"]["cpu_pct_of_one_core"])
        }),
        ("GPU power during takes (W, device)", &|a| {
            cell(&a["footprint"]["takes"]["gpu_power_w_mean_device"])
        }),
        ("GPU power idle Warm (W, device)", &|a| {
            cell(&a["footprint"]["idle_warm"]["gpu_power_w_mean_device"])
        }),
        ("GPU power baseline, no session (W, device)", &|a| {
            cell(&a["footprint"]["baseline"]["gpu_power_w_mean_device"])
        }),
        ("GPU P-state idle Warm, per pass (device)", &|a| {
            a["footprint"]["idle_warm"]["gpu_pstate_device_per_pass"]
                .as_array()
                .map(|v| {
                    v.iter()
                        .map(|p| p.as_str().unwrap_or("–"))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default()
        }),
        ("Card back in P8 into idle Warm, per pass (s)", &|a| {
            a["footprint"]["idle_warm"]["gpu_p8_after_s_per_pass"]
                .as_array()
                .map(|v| v.iter().map(cell).collect::<Vec<_>>().join(" "))
                .unwrap_or_default()
        }),
        ("RSS idle Warm anon / file (MiB, max)", &|a| {
            format!(
                "{} / {}",
                cell(&a["footprint"]["idle_warm"]["rss_anon_mib_max"]),
                cell(&a["footprint"]["idle_warm"]["rss_file_mib_max"])
            )
        }),
        ("WER hello / LS-0 / LS-1", &|a| {
            format!(
                "{} / {} / {}",
                cell(&a["wer"]["hello"]),
                cell(&a["wer"]["librispeech-0"]),
                cell(&a["wer"]["librispeech-1"])
            )
        }),
        ("Same delivered text every pass (see note)", &|a| {
            a["same_text_every_pass"].to_string()
        }),
        ("Clean exits", &|a| {
            format!("{}/{}", a["clean_exits"], a["passes_completed"])
        }),
    ];
    for (label, get) in rows {
        s.push_str(&format!("| {label} |"));
        for a in arms.values() {
            s.push_str(&format!(" {} |", get(a)));
        }
        s.push('\n');
    }
    s.push_str("\n## Release by item (key-up → transcript p50 ms)\n\n| Item | s |");
    for k in arms.keys() {
        s.push_str(&format!(" {k} |"));
    }
    s.push_str("\n|---|---|");
    for _ in arms.keys() {
        s.push_str("---|");
    }
    s.push('\n');
    for it in r["config"]["items"].as_array().cloned().unwrap_or_default() {
        let id = it["id"].as_str().unwrap_or_default();
        s.push_str(&format!("| {id} | {} |", cell(&it["seconds"])));
        for a in arms.values() {
            s.push_str(&format!(
                " {} |",
                cell(&a["by_item"][id]["key_up_to_transcript_ms"]["p50"])
            ));
        }
        s.push('\n');
    }
    s.push_str("\n## Checks\n\n");
    for c in r["checks"].as_array().cloned().unwrap_or_default() {
        s.push_str(&format!(
            "- {} {} ({})\n",
            if c["pass"] == true { "PASS" } else { "FAIL" },
            c["name"].as_str().unwrap_or(""),
            c["detail"].as_str().unwrap_or("")
        ));
    }
    s.push_str("\nI0 here waits for the next 10 ms capture block plus the 03 fence (quiet shortcut or 120–200 ms tail); key edges are harness commands, so no row is a 10 §1 budget. Preview lag includes the engine thread's 160 ms preview throttle. Each take's audio carries its own pre-roll room noise and press-to-block phase, so passes don't feed identical samples and a word can differ between passes; engine determinism on identical input is `parliq-ort`'s `session_pushes_match_batch` test. VRAM is the child's per-process figure; GPU power and utilisation are device-wide (the desktop shares the card).\n");
    s
}
