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

pub(crate) fn launch(app: &Path) -> Result<()> {
    launch_with(app, &[])
}

/// Launches the dev agent with the harness socket plus `extra` arguments.
pub(crate) fn launch_with(app: &Path, extra: &[&str]) -> Result<()> {
    let _ = std::fs::remove_file(SOCK);
    let app = app.to_string_lossy();
    let mut args = vec!["-n", app.as_ref(), "--args", "--harness", SOCK];
    args.extend_from_slice(extra);
    run(&mut cmd("open", &args))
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

/// The newest `n` transcript versions in the dev profile's History: clean text, the
/// take's resolved style, applied patch count and the guard verdict.
fn history_cleanup_rows(n: u32) -> Vec<Value> {
    let home = std::env::var("HOME").unwrap_or_default();
    let db = format!("{home}/Library/Application Support/Parliq Dev/parliq.db");
    let q = format!(
        "SELECT v.clean_text AS clean_text, \
           json_extract(t.resolved_settings_json, '$.cleanup.style') AS style, \
           json_array_length(json_extract(v.clean_record_json, '$.record.applied')) AS applied, \
           json_extract(v.clean_record_json, '$.record.report.verified') AS verified \
         FROM transcript_versions v JOIN takes t ON t.id = v.take_id \
         ORDER BY v.created_at_ms DESC LIMIT {n}"
    );
    Command::new("sqlite3")
        .args(["-readonly", "-json", &db, &q])
        .output()
        .ok()
        .and_then(|o| serde_json::from_slice(&o.stdout).ok())
        .unwrap_or_default()
}

/// The fixture rule `friday → 5` is the take's one held edit (G1, 07 §6.6 detail), and
/// the take's outcome line says so.
fn held_checks(checks: &mut Vec<Check>, events: &[Value], t: &Value, line: &str) {
    let held = &t["clean"]["held"];
    checks.push(check(
        "rule_held_by_g1",
        held.as_array().is_some_and(|h| h.len() == 1)
            && held[0]["rule"] == "dict.user_rule"
            && held[0]["by"] == "guard:G1Numbers"
            && held[0]["detail"] == "would add a number",
        held.to_string(),
    ));
    let status: Vec<&str> = events
        .iter()
        .filter(|e| e["hud"] == "done" && e["gesture"] == t["gesture"])
        .filter_map(|e| e["status"].as_str())
        .collect();
    checks.push(check(
        "hud_kept_as_said",
        status == [line],
        format!("{status:?}"),
    ));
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
    let fillers = root.join("fixtures/e2e/fillers.wav");
    route_input_to_blackhole()?;
    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let dir: PathBuf = root.join(format!("results/e2e/{ts}-{scenario}"));
    std::fs::create_dir_all(&dir)?;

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
    // cleanup-fillers: a fixture user rule that G1 must hold ("would add a number").
    let extra: &[&str] = if scenario == "cleanup-fillers" {
        &["--user-rule", "friday=5"]
    } else {
        &[]
    };
    launch_with(&app, extra)?;
    let mut s = Session::connect(&dir.join("events.jsonl"))?;
    // Let the engine load (queued commands would also work; this keeps timings clean).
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
            "cleanup-fillers" => {
                // 07/M3: "um so I think we should uh ship it on Friday" into TextEdit
                // (Light): the fillers go and every other word stays in order. The
                // launch's fixture user rule `friday → 5` must be held by G1 and shown as
                // `◆ 1 kept as said`. "inserted" is the agent's AX exact-text evidence;
                // reading the document back by AppleScript needs an Automation grant the
                // harness doesn't have, so the MP4 frames show the pasted text.
                let t = held_take(&mut s, &fillers, true, 0)?;
                checks.push(check(
                    "inserted",
                    t["outcome"] == "inserted",
                    t["outcome"].to_string(),
                ));
                let raw = words(t["raw_text"].as_str().unwrap_or_default());
                checks.push(check(
                    "raw_has_fillers",
                    raw.iter().any(|w| w == "um" || w == "uh"),
                    format!("{:?}", t["raw_text"]),
                ));
                let text = t["text"].as_str().unwrap_or_default();
                checks.push(check(
                    "fillers_removed",
                    words(text)
                        == [
                            "so", "i", "think", "we", "should", "ship", "it", "on", "friday",
                        ],
                    format!("{text:?}"),
                ));
                checks.push(check(
                    "sentence_case",
                    text.starts_with("So "),
                    format!("{text:?}"),
                ));
                let c = &t["clean"];
                checks.push(check(
                    "light_verified",
                    c["style"] == "light" && c["verified"] == true,
                    c.to_string(),
                ));
                held_checks(&mut checks, &s.events, &t, "✓ 9 w   ◆ 1 kept as said   ⌃⌥H");
                takes.push(t);

                // Styles switch per bundle id at key-down (14 M3): the same words into
                // Terminal (com.apple.Terminal → As I type) stay lowercase, no final period.
                let _ = Command::new("pkill").args(["-x", "Terminal"]).status();
                std::thread::sleep(Duration::from_millis(500));
                run(&mut cmd("open", &["-a", "Terminal"]))?;
                std::thread::sleep(Duration::from_millis(2500));
                let t = held_take(&mut s, &fillers, true, 0)?;
                checks.push(check(
                    "terminal_sent",
                    t["outcome"] == "inserted" || t["outcome"] == "unconfirmed",
                    t["outcome"].to_string(),
                ));
                let text = t["text"].as_str().unwrap_or_default();
                checks.push(check(
                    "as_i_type_in_terminal",
                    t["clean"]["style"] == "as_i_type"
                        && text.starts_with("so ")
                        && !text.ends_with('.')
                        && words(text)
                            == [
                                "so", "i", "think", "we", "should", "ship", "it", "on", "friday",
                            ],
                    format!("{text:?} {}", t["clean"]),
                ));
                held_checks(&mut checks, &s.events, &t, "→ 9 w   ◆ 1 kept as said   ⌃⌥H");
                // History holds both takes' CleanRecords and resolved styles (02b, 07 §6.10).
                std::thread::sleep(Duration::from_millis(1000));
                let rows = history_cleanup_rows(2);
                let expect = [
                    (text.to_owned(), "as_i_type"),
                    (
                        takes[0]["text"].as_str().unwrap_or_default().to_owned(),
                        "light",
                    ),
                ];
                let ok = rows.len() == 2
                    && rows.iter().zip(expect.iter()).all(|(r, (txt, style))| {
                        r["clean_text"] == txt.as_str()
                            && r["style"] == *style
                            && r["applied"].as_u64().unwrap_or(0) > 0
                            && r["verified"] == 1
                    });
                checks.push(check(
                    "history_clean_records",
                    ok,
                    serde_json::to_string(&rows).unwrap_or_default(),
                ));
                takes.push(t);
                let _ = Command::new("pkill").args(["-x", "Terminal"]).status();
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
            other => bail!(
                "unknown scenario {other:?} (hello, cleanup-fillers, first-word-cold, first-word-warm, onset-cold, draft-secure-field)"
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
