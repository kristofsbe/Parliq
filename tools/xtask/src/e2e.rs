//! `e2e <scenario>`: end-to-end proof on mini-m4 (08 · End-to-end harness).
//!
//! Installs the dev bundle with `dev-harness`, records the screen, launches the agent with
//! its control socket, drives the gesture with harness edges while a fixture WAV plays into
//! BlackHole (the default input), and asserts on the agent's event stream. Writes
//! `results/e2e/<run>/{verdict.json,events.jsonl,run.mp4}`. Harness edges never count as
//! physical key timing; the timings here are functional, never a budget.

use crate::bundle::{BundleOpts, bundle, installed_path};
use crate::sh::{cmd, git_rev, run};
use anyhow::{Context, Result, bail, ensure};
use parliq_core::Profile;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(crate) const SOCK: &str = "/tmp/parliq-e2e.sock";

struct Check {
    name: &'static str,
    pass: bool,
    detail: String,
}

fn check(name: &'static str, pass: bool, detail: impl Into<String>) -> Check {
    Check {
        name,
        pass,
        detail: detail.into(),
    }
}

/// Lower-case words without punctuation.
pub(crate) fn words(s: &str) -> Vec<String> {
    s.split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

pub(crate) struct Session {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
    log: std::fs::File,
    pub(crate) events: Vec<Value>,
    t0: Instant,
}

impl Session {
    pub(crate) fn connect(log: &Path) -> Result<Self> {
        let deadline = Instant::now() + Duration::from_secs(30);
        let stream = loop {
            match UnixStream::connect(SOCK) {
                Ok(s) => break s,
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(200))
                }
                Err(e) => bail!("agent control socket {SOCK}: {e}"),
            }
        };
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        Ok(Self {
            reader: BufReader::new(stream.try_clone()?),
            stream,
            log: std::fs::File::create(log)?,
            events: Vec::new(),
            t0: Instant::now(),
        })
    }

    pub(crate) fn edge(&mut self, e: &str) -> Result<()> {
        writeln!(self.stream, "{}", json!({ "edge": e }))?;
        writeln!(
            self.log,
            "{}",
            json!({ "sent": e, "at_ms": self.t0.elapsed().as_millis() as u64 })
        )?;
        Ok(())
    }

    /// Reads events until `stop` matches one, returning it.
    pub(crate) fn until(&mut self, what: &str, stop: impl Fn(&Value) -> bool) -> Result<Value> {
        loop {
            let mut line = String::new();
            let n = self
                .reader
                .read_line(&mut line)
                .with_context(|| format!("waiting for {what}"))?;
            ensure!(
                n > 0,
                "agent closed the control socket while waiting for {what}"
            );
            let v: Value = serde_json::from_str(&line)?;
            writeln!(self.log, "{}", line.trim())?;
            self.events.push(v.clone());
            if stop(&v) {
                return Ok(v);
            }
        }
    }

    pub(crate) fn hud(&mut self, phase: &str) -> Result<Value> {
        self.until(&format!("hud {phase}"), |v| v["hud"] == phase)
    }

    /// Injects a memory-pressure level through the harness (as the dispatch source would).
    pub(crate) fn pressure(&mut self, level: &str) -> Result<()> {
        writeln!(self.stream, "{}", json!({ "pressure": level }))?;
        writeln!(
            self.log,
            "{}",
            json!({ "sent_pressure": level, "at_ms": self.t0.elapsed().as_millis() as u64 })
        )?;
        Ok(())
    }

    pub(crate) fn take(&mut self) -> Result<Value> {
        Ok(self.until("take report", |v| v.get("take").is_some())?["take"].clone())
    }
}

/// ffmpeg's audiotoolbox index of BlackHole 2ch, looked up by name: indices shift when
/// devices come and go (AirPods auto-switching onto mini-m4 moved it from 0 to 2).
pub(crate) fn blackhole_index() -> Result<String> {
    let out = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-f",
            "lavfi",
            "-i",
            "anullsrc",
            "-t",
            "0.05",
        ])
        .args(["-f", "audiotoolbox", "-list_devices", "true", "-"])
        .output()
        .context("ffmpeg device list")?;
    let text = String::from_utf8_lossy(&out.stderr);
    for line in text.lines() {
        if line.contains("BlackHole2ch_UID")
            && let Some(i) = line.split('[').nth(2).and_then(|r| r.split(']').next())
        {
            return Ok(i.trim().to_owned());
        }
    }
    bail!("BlackHole 2ch not found among audiotoolbox devices")
}

/// The agent captures the system default input: make it BlackHole for harness runs
/// (08 · machine setup). The output route is left alone.
pub(crate) fn route_input_to_blackhole() -> Result<()> {
    run(&mut cmd(
        "SwitchAudioSource",
        &["-t", "input", "-s", "BlackHole 2ch"],
    ))
}

/// Plays a fixture into BlackHole (the default input) at real time.
pub(crate) fn play(wav: &Path) -> Result<Child> {
    let index = blackhole_index()?;
    Command::new("ffmpeg")
        .args(["-loglevel", "error", "-re", "-i"])
        .arg(wav)
        .args(["-f", "audiotoolbox", "-audio_device_index", &index, "-"])
        .stdin(Stdio::null())
        .spawn()
        .context("ffmpeg playback")
}

pub(crate) fn record(mp4: &Path) -> Result<Child> {
    Command::new("ffmpeg")
        .args([
            "-loglevel",
            "error",
            "-y",
            "-f",
            "avfoundation",
            "-capture_cursor",
            "1",
            "-framerate",
            "30",
            "-i",
            "0:none",
            "-vf",
            "scale=1920:-2",
            "-pix_fmt",
            "yuv420p",
            // Keep up with real time on a loaded mini, or `q` drops the frames still queued.
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
        ])
        .arg(mp4)
        .stdin(Stdio::piped())
        .spawn()
        .context("ffmpeg screen recording")
}

pub(crate) fn stop_recording(mut rec: Child) {
    // Let the tail of the run (outcome line, pasted text) reach the file.
    std::thread::sleep(Duration::from_secs(3));
    if let Some(stdin) = rec.stdin.as_mut() {
        let _ = stdin.write_all(b"q");
    }
    let _ = rec.wait();
}

pub(crate) fn quit_agent() {
    let _ = Command::new("pkill")
        .args(["-f", "Parliq Dev.app/Contents/MacOS/parliq"])
        .status();
    std::thread::sleep(Duration::from_millis(800));
}

/// Launches the dev agent with its control socket plus `extra` agent arguments.
pub(crate) fn launch_with(app: &Path, extra: &[&str]) -> Result<()> {
    let _ = std::fs::remove_file(SOCK);
    let app = app.to_string_lossy();
    let mut args = vec!["-n", &*app, "--args", "--harness", SOCK];
    args.extend_from_slice(extra);
    run(&mut cmd("open", &args))
}

/// Short dwell for `cold-after-park` (the agent parks this long after a take).
const SHORT_DWELL_MS: u64 = 4000;

/// Engine residency changes (`{"engine":…}`) at or after index `from` of the event log.
fn engine_states(s: &Session, from: usize) -> Vec<String> {
    s.events[from..]
        .iter()
        .filter_map(|e| e["engine"].as_str().map(str::to_owned))
        .collect()
}

/// `sudo memory_pressure -S -l <level>` (asks for the password on the terminal): sets the
/// system pressure level without allocating. Gives it 5 s, then stops it if it lingers.
fn simulate_pressure(level: &str) -> Result<()> {
    let mut child = Command::new("sudo")
        .args(["memory_pressure", "-S", "-l", level])
        .stdout(Stdio::null())
        .spawn()
        .context("sudo memory_pressure")?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "memory_pressure -S -l {level}: {status}");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    Ok(())
}

/// Checks one take that must have started from `Parked` and still pasted the fixture.
fn check_cold_take(checks: &mut Vec<Check>, s: &Session, from: usize, t: &Value) {
    checks.push(check(
        "engine_parked_at_press",
        t["engine_at_press"] == "parked",
        t["engine_at_press"].to_string(),
    ));
    let states = engine_states(s, from);
    checks.push(check(
        "press_reloaded_model",
        states.starts_with(&["loading".to_owned(), "active".to_owned()]),
        states.join(" → "),
    ));
    checks.push(check(
        "inserted",
        t["outcome"] == "inserted",
        t["outcome"].to_string(),
    ));
    let w = words(t["text"].as_str().unwrap_or_default());
    checks.push(check(
        "text",
        w == ["hello", "world"],
        format!("{:?}", t["text"]),
    ));
    checks.push(check(
        "audio_ends_at_fence",
        t["audio_samples"] == t["fence_sample"],
        format!("{} vs {}", t["audio_samples"], t["fence_sample"]),
    ));
}

/// A fresh, empty TextEdit document in front: the paste target frozen at the press.
fn open_textedit(dir: &Path) -> Result<PathBuf> {
    let _ = Command::new("pkill").args(["-x", "TextEdit"]).status();
    std::thread::sleep(Duration::from_millis(500));
    let doc = dir.join("target.txt");
    std::fs::write(&doc, "")?;
    // -F: don't restore earlier windows, so the new document is the only one and in front.
    run(&mut cmd(
        "open",
        &["-F", "-a", "TextEdit", &doc.to_string_lossy()],
    ))?;
    std::thread::sleep(Duration::from_millis(1500));
    Ok(doc)
}

fn close_textedit() {
    let _ = Command::new("pkill").args(["-x", "TextEdit"]).status();
}

fn clipboard() -> String {
    Command::new("pbpaste")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

fn set_clipboard(text: &str) -> Result<()> {
    let mut c = Command::new("pbcopy").stdin(Stdio::piped()).spawn()?;
    if let Some(stdin) = c.stdin.as_mut() {
        stdin.write_all(text.as_bytes())?;
    }
    c.wait()?;
    Ok(())
}

fn ms(a: &Value, b: &Value) -> Option<f64> {
    Some((a.as_u64()? as f64 - b.as_u64()? as f64) / 1e6)
}

/// One held take: down, (wait for listening,) play, up after the audio.
pub(crate) fn held_take(
    s: &mut Session,
    wav: &Path,
    wait_listening: bool,
    lead_ms: u64,
) -> Result<Value> {
    let player = if lead_ms > 0 {
        // Speech starts before the press: only warm pre-roll can keep it.
        let p = play(wav)?;
        std::thread::sleep(Duration::from_millis(lead_ms));
        s.edge("down")?;
        p
    } else {
        s.edge("down")?;
        if wait_listening {
            s.hud("listening")?;
        }
        play(wav)?
    };
    let status = player.wait_with_output()?.status;
    ensure!(status.success(), "fixture playback failed");
    std::thread::sleep(Duration::from_millis(300));
    s.edge("up")?;
    let take = s.take()?;
    s.hud("hidden")?;
    Ok(take)
}

pub fn e2e(scenario: &str, profile: Profile) -> Result<()> {
    ensure!(
        cfg!(target_os = "macos"),
        "run on mini-m4: `cargo xtask mini e2e {scenario}`"
    );
    ensure!(
        profile == Profile::Dev,
        "e2e runs against the dev bundle only (08)"
    );
    let root = crate::root();
    let hello = root.join("fixtures/e2e/hello.wav");
    route_input_to_blackhole()?;
    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let dir: PathBuf = root.join(format!("results/e2e/{ts}-{scenario}"));
    std::fs::create_dir_all(&dir)?;

    if scenario == "pressure-dispatch" {
        // Ask for the password once, up front; `sudo` keeps it for the rest of the run.
        run(&mut cmd("sudo", &["-v"]))?;
    }
    bundle(&BundleOpts {
        profile,
        install: true,
        harness: true,
        s8: false,
        release: true,
    })?;
    let app = installed_path(profile)?;
    quit_agent();
    let mp4 = dir.join("run.mp4");
    let rec = record(&mp4)?;
    std::thread::sleep(Duration::from_millis(1500));
    let dwell = SHORT_DWELL_MS.to_string();
    let extra: &[&str] = match scenario {
        "cold-after-park" => &["--warm-dwell-ms", &dwell],
        // Keep hot: only memory pressure may park.
        "pressure-park" | "pressure-dispatch" => &["--warm-dwell-ms", "0"],
        _ => &[],
    };
    launch_with(&app, extra)?;
    let mut s = Session::connect(&dir.join("events.jsonl"))?;
    // The agent launches Parked (04 §7.1); the first press loads the model while its audio
    // queues. The pause lets launch work settle before the first press.
    std::thread::sleep(Duration::from_secs(3));

    let mut checks = Vec::new();
    let mut takes = Vec::new();
    let sentinel = format!("parliq-e2e-sentinel-{ts}");
    let result = (|| -> Result<()> {
        set_clipboard(&sentinel)?;
        if scenario != "draft-secure-field" {
            open_textedit(&dir)?;
        }
        match scenario {
            "hello" => {
                let t = held_take(&mut s, &hello, true, 0)?;
                checks.push(check(
                    "inserted",
                    t["outcome"] == "inserted",
                    t["outcome"].to_string(),
                ));

                let w = words(t["text"].as_str().unwrap_or_default());
                checks.push(check(
                    "text",
                    w == ["hello", "world"],
                    format!("{:?}", t["text"]),
                ));
                checks.push(check(
                    "audio_ends_at_fence",
                    t["audio_samples"] == t["fence_sample"],
                    format!("{} vs {}", t["audio_samples"], t["fence_sample"]),
                ));
                takes.push(t);
            }
            "first-word-cold" => {
                // Speak right at the press, without waiting for `listening`.
                let t = held_take(&mut s, &hello, false, 0)?;
                let start = &t["start"];
                checks.push(check(
                    "capture_start_cold",
                    start["capture_start"] == "cold",
                    start.to_string(),
                ));
                checks.push(check(
                    "partial_coverage_marked",
                    start["coverage"]["kind"] == "partial"
                        && start["start_uncovered_us"].as_i64().unwrap_or(0) > 0,
                    start.to_string(),
                ));
                let w = words(t["text"].as_str().unwrap_or_default());
                checks.push(check(
                    "first_word_kept",
                    w.first().is_some_and(|f| f == "hello"),
                    format!("{:?}", t["text"]),
                ));
                takes.push(t);
            }
            "first-word-warm" => {
                let prime = held_take(&mut s, &hello, true, 0)?;
                takes.push(prime);
                std::thread::sleep(Duration::from_secs(2));
                // Speech starts ~150 ms before the press; warm pre-roll must keep it.
                let t = held_take(&mut s, &hello, false, 150)?;
                let start = &t["start"];
                checks.push(check(
                    "capture_start_warm",
                    start["capture_start"] == "warm",
                    start.to_string(),
                ));
                checks.push(check(
                    "full_coverage",
                    start["coverage"]["kind"] == "full",
                    start.to_string(),
                ));
                checks.push(check(
                    "preroll_before_press",
                    start["sample_ready_us"].as_i64().unwrap_or(0) <= -150_000,
                    start.to_string(),
                ));
                let w = words(t["text"].as_str().unwrap_or_default());
                checks.push(check(
                    "first_word_kept",
                    w.first().is_some_and(|f| f == "hello"),
                    format!("{:?}", t["text"]),
                ));
                takes.push(t);
            }
            "onset-cold" => {
                // Speech already running when a cold press opens the mic: 03's onset
                // detector must flag it, the HUD must say so, and the take stays partial.
                let t = held_take(&mut s, &hello, false, 250)?;
                checks.push(check(
                    "onset_flagged",
                    t["onset"] == "early_gate",
                    t["onset"].to_string(),
                ));
                let status: Vec<&str> = s
                    .events
                    .iter()
                    .filter(|e| e["hud"] == "done")
                    .filter_map(|e| e["status"].as_str())
                    .collect();
                checks.push(check(
                    "outcome_says_start_may_be_cut",
                    status.iter().any(|x| x.contains("start may be cut")),
                    format!("{status:?}"),
                ));
                checks.push(check(
                    "partial_coverage_marked",
                    t["start"]["coverage"]["kind"] == "partial",
                    t["start"].to_string(),
                ));
                takes.push(t);
            }
            "draft-secure-field" => {
                // 06/M1: a take into a secure field is kept as a draft with nothing posted,
                // and ⌃⌥V later pastes it into a normal field.
                let target = crate::perf::build_target_app(&root)?;
                crate::perf::launch_target_with(&target, &dir.join("target.jsonl"), &["--secure"])?;
                std::thread::sleep(Duration::from_millis(800));
                let t = held_take(&mut s, &hello, true, 0)?;
                checks.push(check(
                    "kept_as_draft",
                    t["outcome"] == "draft",
                    t["outcome"].to_string(),
                ));
                checks.push(check(
                    "reason_secure_field",
                    t["reason"] == "secure_field",
                    t["reason"].to_string(),
                ));
                crate::perf::quit_target();
                open_textedit(&dir)?;
                s.edge("paste_last")?;
                let p = s.until("paste last result", |v| v.get("paste_last").is_some())?;
                checks.push(check(
                    "paste_last_inserted",
                    p["paste_last"]["outcome"] == "inserted",
                    p["paste_last"].to_string(),
                ));
                takes.push(t);
            }
            "cold-after-park" => {
                // 04 §7.1 / S5: a take after the dwell parks the model reloads it on the press
                // and still pastes the whole take.
                let from = s.events.len();
                let first = held_take(&mut s, &hello, true, 0)?;
                check_cold_take(&mut checks, &s, from, &first);
                takes.push(first);
                let warm = engine_states(&s, from);
                checks.push(check(
                    "warm_after_take",
                    warm.last().is_some_and(|w| w == "warm"),
                    warm.join(" → "),
                ));
                let parked_wait = Instant::now();
                s.until("engine parked after the dwell", |v| v["engine"] == "parked")?;
                let waited = parked_wait.elapsed().as_millis() as u64;
                checks.push(check(
                    "parked_after_dwell",
                    waited <= SHORT_DWELL_MS + 3000,
                    format!("parked {waited} ms after the take report (dwell {SHORT_DWELL_MS} ms)"),
                ));
                std::thread::sleep(Duration::from_secs(1));
                let from = s.events.len();
                let t = held_take(&mut s, &hello, true, 0)?;
                check_cold_take(&mut checks, &s, from, &t);
                takes.push(t);
            }
            "pressure-park" => {
                // 04 §7.2 / 08 acceptance 4: Warn parks a Warm model even with Keep hot; the
                // next press reloads and pastes; Normal never loads on its own.
                let first = held_take(&mut s, &hello, true, 0)?;
                takes.push(first);
                std::thread::sleep(Duration::from_millis(500));
                s.pressure("warn")?;
                s.until("engine parked on warn", |v| v["engine"] == "parked")?;
                s.pressure("normal")?;
                s.until("normal echoed", |v| v["pressure"] == "normal")?;
                // `engine_parked_at_press` below also shows Normal loaded nothing.
                std::thread::sleep(Duration::from_secs(1));
                let from = s.events.len();
                let t = held_take(&mut s, &hello, true, 0)?;
                check_cold_take(&mut checks, &s, from, &t);
                takes.push(t);
            }
            "pressure-dispatch" => {
                // Human-run (needs sudo): the real `DISPATCH_SOURCE_TYPE_MEMORYPRESSURE` path.
                // `memory_pressure -S` sets the system level; the agent's dispatch source must
                // report it and park the Warm model.
                let first = held_take(&mut s, &hello, true, 0)?;
                takes.push(first);
                std::thread::sleep(Duration::from_millis(500));
                simulate_pressure("warn")?;
                let p = s.until("dispatch source reports warn", |v| {
                    v["pressure"] == "warn" || v["pressure"] == "critical"
                })?;
                checks.push(check("dispatch_reports_pressure", true, p.to_string()));
                s.until("engine parked on warn", |v| v["engine"] == "parked")?;
                simulate_pressure("normal")?;
                s.until("dispatch source reports normal", |v| {
                    v["pressure"] == "normal"
                })?;
                std::thread::sleep(Duration::from_secs(1));
                let from = s.events.len();
                let t = held_take(&mut s, &hello, true, 0)?;
                check_cold_take(&mut checks, &s, from, &t);
                takes.push(t);
            }
            other => bail!(
                "unknown scenario {other:?} (hello, first-word-cold, first-word-warm, onset-cold, draft-secure-field, cold-after-park, pressure-park, pressure-dispatch)"
            ),
        }
        std::thread::sleep(Duration::from_millis(800));
        let board = clipboard();
        checks.push(check(
            "clipboard_unchanged",
            board == sentinel,
            format!("{board:?}"),
        ));
        Ok(())
    })();
    // HUD order for the last take: arming → listening → … → done → hidden.
    let phases: Vec<&str> = s.events.iter().filter_map(|e| e["hud"].as_str()).collect();
    let last: Vec<&str> = match phases.iter().rposition(|p| *p == "arming") {
        Some(i) => phases[i..].to_vec(),
        None => Vec::new(),
    };
    let ordered = last.first() == Some(&"arming")
        && last.contains(&"listening")
        && last.ends_with(&["done", "hidden"]);
    if result.is_ok() {
        checks.push(check("hud_order", ordered, last.join(" → ")));
    }
    stop_recording(rec);
    close_textedit();
    quit_agent();

    let timings: Vec<Value> = takes
        .iter()
        .map(|t| {
            json!({
                "key_up_to_text_ms": ms(&t["transcript_at_ns"], &t["key_up_ns"]),
                "sample_ready_us": t["start"]["sample_ready_us"],
                "engine_at_press": t["engine_at_press"],
            })
        })
        .collect();
    let pass = result.is_ok() && checks.iter().all(|c| c.pass);
    let verdict = json!({
        "scenario": scenario,
        "commit": git_rev(),
        "pass": pass,
        "error": result.as_ref().err().map(|e| format!("{e:#}")),
        "assertions": checks.iter().map(|c| json!({"name": c.name, "pass": c.pass, "detail": c.detail})).collect::<Vec<_>>(),
        "takes": takes,
        "timings": timings,
        "note": "harness edges (not physical key timing); functional timings on mini-m4, never a budget",
        "paths": { "mp4": mp4, "events": dir.join("events.jsonl") },
    });
    let out = dir.join("verdict.json");
    std::fs::write(&out, serde_json::to_string_pretty(&verdict)?)?;
    println!("{}", serde_json::to_string_pretty(&verdict)?);
    println!("wrote {}", out.display());
    ensure!(pass, "e2e {scenario} failed");
    Ok(())
}
