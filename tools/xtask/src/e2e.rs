//! `e2e <scenario>`: end-to-end proof on mini-m4 (08 · End-to-end harness).
//!
//! Installs the dev bundle with `dev-harness`, records the screen, launches the agent with
//! its control socket, drives the gesture with harness edges while a fixture WAV plays into
//! BlackHole (the default input), and asserts on the agent's event stream. Writes
//! `results/e2e/<run>/{verdict.json,events.jsonl,run.mp4}`. Harness edges never count as
//! physical key timing; the timings here are functional, never a budget.

use crate::bundle::{BundleOpts, bundle, installed_path};
use crate::ipc::IpcClient;
use crate::sh::{cmd, git_rev, run};
use anyhow::{Context, Result, bail, ensure};
use parliq_core::Profile;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod studio_labs;

pub(crate) const SOCK: &str = "/tmp/parliq-e2e.sock";

#[path = "e2e_editor.rs"]
mod editor;
#[path = "e2e_models.rs"]
mod models;
#[path = "e2e_setup.rs"]
mod setup;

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

/// Long-take fixtures (M2): `fixtures/e2e/long/<name>.txt` spoken by `say` into a 16 kHz
/// mono WAV under `results/fixtures/`, regenerated on every run so the audio always matches
/// the script. Returns the WAV, the script and the WAV's SHA-256 (recorded in reports, so a
/// changed system voice shows up).
pub(crate) fn say_fixture(root: &Path, name: &str) -> Result<(PathBuf, String, String)> {
    let script = root.join(format!("fixtures/e2e/long/{name}.txt"));
    let text = std::fs::read_to_string(&script)
        .with_context(|| format!("{}", script.display()))?
        .trim()
        .to_owned();
    let dir = root.join("results/fixtures");
    std::fs::create_dir_all(&dir)?;
    let wav = dir.join(format!("say-{name}.wav"));
    run(&mut cmd(
        "say",
        &[
            "-v",
            "Samantha",
            "-r",
            "150",
            "-f",
            &script.to_string_lossy(),
            "--file-format=WAVE",
            "--data-format=LEI16@16000",
            "-o",
            &wav.to_string_lossy(),
        ],
    ))?;
    let sha = crate::sh::output(&mut cmd("shasum", &["-a", "256", &wav.to_string_lossy()]))?
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned();
    Ok((wav, text, sha))
}

/// Word error rate of `hyp` against `reference`, on [`words`].
pub(crate) fn wer(reference: &str, hyp: &str) -> f64 {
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

    /// How long a read may block (the default suits harness takes; a person reading a
    /// two-minute script needs longer).
    pub(crate) fn set_read_timeout(&self, d: Duration) -> Result<()> {
        self.reader.get_ref().set_read_timeout(Some(d))?;
        Ok(())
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

    /// Sends one JSON control line (e.g. `{"bench": "start", …}`).
    pub(crate) fn send(&mut self, v: &Value) -> Result<()> {
        writeln!(self.stream, "{v}")?;
        writeln!(
            self.log,
            "{}",
            json!({ "sent": v, "at_ms": self.t0.elapsed().as_millis() as u64 })
        )?;
        Ok(())
    }

    /// Runs the menu's Open Studio action through the harness.
    pub(crate) fn studio_open(&mut self) -> Result<()> {
        self.studio_open_with(&[])
    }

    /// Open Studio with extra arguments for a fresh Studio (its `--harness-script`).
    pub(crate) fn studio_open_with(&mut self, args: &[String]) -> Result<()> {
        writeln!(self.stream, "{}", json!({ "studio": "open", "args": args }))?;
        writeln!(
            self.log,
            "{}",
            json!({ "sent_studio": "open", "at_ms": self.t0.elapsed().as_millis() as u64 })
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

/// Finalizes the ffmpeg screen recording, checks its exit status, and verifies the MP4
/// is non-empty and readable by `ffprobe` (review 2026-11-28 C9).
pub(crate) fn stop_recording(mut rec: Child, mp4: &Path) -> Result<String> {
    // Let the tail of the run (outcome line, pasted text) reach the file.
    std::thread::sleep(Duration::from_secs(3));
    if let Some(mut stdin) = rec.stdin.take() {
        let _ = stdin.write_all(b"q");
        let _ = stdin.flush();
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        match rec.try_wait()? {
            Some(s) => break s,
            None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            None => {
                let _ = rec.kill();
                let _ = rec.wait();
                bail!("ffmpeg did not finalize {} within 15 s", mp4.display());
            }
        }
    };
    ensure!(
        status.success(),
        "ffmpeg recording exited with {status} for {}",
        mp4.display()
    );
    let bytes = std::fs::metadata(mp4)
        .with_context(|| format!("recording missing at {}", mp4.display()))?
        .len();
    ensure!(bytes > 0, "recording {} is empty", mp4.display());
    verify_mp4(mp4, bytes)
}

fn verify_mp4(mp4: &Path, bytes: u64) -> Result<String> {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_name,width,height",
            "-of",
            "csv=p=0",
        ])
        .arg(mp4)
        .output()
        .context("running ffprobe to verify MP4")?;
    ensure!(
        out.status.success(),
        "ffprobe rejected {}: {}",
        mp4.display(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    let stream = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    ensure!(
        !stream.is_empty(),
        "ffprobe found no video stream in {}",
        mp4.display()
    );
    Ok(format!("{stream} ({bytes} bytes)"))
}

/// SIGKILL: no drain, no seal, no flush; the crash recovery path.
fn kill_agent() {
    let _ = Command::new("pkill")
        .args(["-9", "-f", "Parliq Dev.app/Contents/MacOS/parliq"])
        .status();
    std::thread::sleep(Duration::from_millis(500));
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

/// This run's own History (`--harness-history-dir`), passed on every launch and relaunch.
/// Parallel checkouts share one dev profile, and a branch with a newer schema would
/// otherwise migrate the shared store under every other checkout's runs (08 · E2E).
static RUN_HISTORY: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Points every later launch of this process at `dir` for History and the take spool.
pub(crate) fn use_run_history(dir: &Path) {
    if let Ok(mut h) = RUN_HISTORY.lock() {
        *h = Some(dir.to_string_lossy().into_owned());
    }
}

/// The catalogue model every launch of this process asks for (`--model <id>` on `e2e` and
/// `perf`, the agent's dev-harness flag): A/B runs of another pinned export (ADR-104).
static AGENT_MODEL: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub(crate) fn use_agent_model(id: &str) {
    if let Ok(mut m) = AGENT_MODEL.lock() {
        *m = Some(id.to_owned());
    }
}

/// The `--model` every launch passes, if any (reports record it).
pub(crate) fn agent_model() -> Option<String> {
    AGENT_MODEL.lock().ok().and_then(|m| m.clone())
}

/// Launches the agent through LaunchServices with its control socket and `extra` arguments.
pub(crate) fn launch_with(app: &Path, extra: &[&str]) -> Result<()> {
    let _ = std::fs::remove_file(SOCK);
    let app = app.to_string_lossy();
    let history = RUN_HISTORY.lock().ok().and_then(|h| h.clone());
    let model = AGENT_MODEL.lock().ok().and_then(|m| m.clone());
    let mut args = vec!["-n", app.as_ref(), "--args", "--harness", SOCK];
    if let Some(h) = history.as_deref() {
        args.extend(["--harness-history-dir", h]);
    }
    if let Some(m) = model.as_deref() {
        args.extend(["--model", m]);
    }
    args.extend_from_slice(extra);
    run(&mut cmd("open", &args))
}

/// The dev agent's physical-take log (it records harness takes too, marked not physical).
fn timing_lines() -> Vec<Value> {
    std::fs::read_to_string(crate::physical::default_log(Profile::Dev))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// Held long enough to be accepted (past the 300 ms intent threshold), then Esc.
fn cancelled_take(s: &mut Session, wav: &Path) -> Result<Value> {
    s.edge("down")?;
    s.hud("listening")?;
    let player = play(wav)?;
    std::thread::sleep(Duration::from_millis(900));
    s.edge("esc")?;
    s.edge("up")?;
    let done = s.hud("done")?;
    s.hud("hidden")?;
    let _ = player.wait_with_output();
    Ok(done)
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

/// The run's History database (`use_run_history`), else the dev profile's.
fn run_db() -> PathBuf {
    match RUN_HISTORY.lock().ok().and_then(|h| h.clone()) {
        Some(dir) => PathBuf::from(dir).join("parliq.db"),
        None => PathBuf::from(std::env::var("HOME").unwrap_or_default())
            .join("Library/Application Support/Parliq Dev/parliq.db"),
    }
}

/// The newest `n` transcript versions in the run's History: clean text, the take's
/// resolved style, applied patch count and the guard verdict.
fn history_cleanup_rows(n: u32) -> Vec<Value> {
    let db = run_db().to_string_lossy().into_owned();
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

/// ADR-092 (the M1 Pro bug of 2026-11-27: copies during long holds made drafts): the
/// harness writes the clipboard while the key is held, and the take must still be
/// pasted, with the copy (not the pre-take board, not the transcript) on the board
/// afterwards. Take 1 copies mid-hold, which the 250 ms poll picks up; take 2 copies
/// just before key-up, so normally only the release catch-up read sees it.
fn clipboard_during_hold(
    s: &mut Session,
    wav: &Path,
    ts: u64,
    checks: &mut Vec<Check>,
    takes: &mut Vec<Value>,
) -> Result<()> {
    for (n, before_up) in [(1, false), (2, true)] {
        let copy = format!("parliq-e2e-copied-during-hold-{n}-{ts}");
        s.edge("down")?;
        s.hud("listening")?;
        let player = play(wav)?;
        if !before_up {
            std::thread::sleep(Duration::from_millis(600));
            set_clipboard(&copy)?;
        }
        let status = player.wait_with_output()?.status;
        ensure!(status.success(), "fixture playback failed");
        std::thread::sleep(Duration::from_millis(300));
        if before_up {
            set_clipboard(&copy)?;
        }
        s.edge("up")?;
        let mut t = s.take()?;
        s.hud("hidden")?;
        checks.push(check(
            if n == 1 {
                "inserted_mid_hold"
            } else {
                "inserted_before_up"
            },
            t["outcome"] == "inserted",
            format!("{} reason {}", t["outcome"], t["reason"]),
        ));
        checks.push(check(
            if n == 1 {
                "text_mid_hold"
            } else {
                "text_before_up"
            },
            words(t["text"].as_str().unwrap_or_default()) == ["hello", "world"],
            format!("{:?}", t["text"]),
        ));
        // The restore runs at the lease floor (500 ms) after the post.
        std::thread::sleep(Duration::from_millis(900));
        let board = clipboard();
        checks.push(check(
            if n == 1 {
                "board_holds_mid_hold_copy"
            } else {
                "board_holds_copy_before_up"
            },
            board == copy,
            format!("{board:?}"),
        ));
        t["copied_during_hold"] = json!(copy);
        takes.push(t);
    }
    // The delivery attempts' traces: restored, and more than the press read was taken.
    std::thread::sleep(Duration::from_millis(500));
    let db = run_db().to_string_lossy().into_owned();
    let q = "SELECT outcome, clipboard, reason, \
               json_extract(trace_json, '$.facts.baseline_reads') AS reads, \
               json_extract(trace_json, '$.facts.baseline_generation') AS generation \
             FROM delivery_attempts ORDER BY created_at_ms";
    let rows: Vec<Value> = Command::new("sqlite3")
        .args(["-readonly", "-json", &db, q])
        .output()
        .ok()
        .and_then(|o| serde_json::from_slice(&o.stdout).ok())
        .unwrap_or_default();
    checks.push(check(
        "attempts_restored_after_a_refresh",
        rows.len() == 2
            && rows.iter().all(|r| {
                r["clipboard"] == "restored" && r["reads"].as_u64().is_some_and(|n| n >= 2)
            }),
        serde_json::to_string(&rows).unwrap_or_default(),
    ));
    Ok(())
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

fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// The bundled dev agent's log (main.rs `init_logging`).
fn agent_log() -> String {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    std::fs::read_to_string(home.join("Library/Logs/Parliq Dev/agent.log")).unwrap_or_default()
}

fn wait_agent_exit(bound: Duration) {
    let t0 = Instant::now();
    while t0.elapsed() < bound {
        let alive = Command::new("pgrep")
            .args(["-f", "Parliq Dev.app/Contents/MacOS/parliq"])
            .output()
            .is_ok_and(|o| o.status.success());
        if !alive {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    quit_agent();
}

/// The run's three takes, oldest first; the first two move back 31 days, the second is
/// pinned. Runs with the agent stopped.
fn retention_seed(db: &Path, since_ms: i64) -> Result<[String; 3]> {
    const AGE_MS: i64 = 31 * 86_400_000;
    let c = rusqlite::Connection::open(db)?;
    c.busy_timeout(Duration::from_secs(5))?;
    let ids: Vec<String> = c
        .prepare("SELECT id FROM takes WHERE accepted_at_ms >= ?1 ORDER BY accepted_at_ms")?
        .query_map([since_ms], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let [aged, pinned, fresh]: [String; 3] = ids
        .try_into()
        .map_err(|ids: Vec<String>| anyhow::anyhow!("expected 3 takes, found {ids:?}"))?;
    for id in [&aged, &pinned] {
        c.execute(
            "UPDATE takes SET accepted_at_ms = accepted_at_ms - ?2 WHERE id = ?1",
            rusqlite::params![id, AGE_MS],
        )?;
    }
    c.execute(
        "UPDATE takes SET pinned_at_ms = ?2 WHERE id = ?1",
        rusqlite::params![pinned, unix_ms()],
    )?;
    Ok([aged, pinned, fresh])
}

/// What the store and the spool say about one take after the retention pass.
#[derive(Clone, Debug, Default)]
struct TakeFacts {
    id: String,
    dir: bool,
    audio: String,
    pinned: bool,
    versions: i64,
    text: String,
    purge: Vec<String>,
}

/// Polls until the first take's purge key is unlinked (or `bound`), then reads each of
/// `ids` (by ID: aged takes sort far behind a busy dev History).
fn retention_wait(data: &Path, ids: &[&str], bound: Duration) -> Result<Vec<TakeFacts>> {
    let aged = ids.first().copied().unwrap_or_default();
    let db = data.join("parliq.db");
    let t0 = Instant::now();
    let c = rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    c.busy_timeout(Duration::from_secs(5))?;
    let unlinked = |c: &rusqlite::Connection| -> bool {
        c.query_row(
            "SELECT count(*) FROM purge_queue WHERE entity_id = ?1 AND unlinked_at_ms IS NOT NULL",
            [aged],
            |r| r.get::<_, i64>(0),
        )
        .is_ok_and(|n| n > 0)
    };
    while !unlinked(&c) && t0.elapsed() < bound {
        std::thread::sleep(Duration::from_millis(500));
    }
    let mut out = Vec::new();
    let mut stmt = c.prepare(
        "SELECT t.id, t.audio_state, t.pinned_at_ms IS NOT NULL,
                (SELECT count(*) FROM transcript_versions v WHERE v.take_id = t.id),
                COALESCE((SELECT v.clean_text FROM transcript_versions v WHERE v.take_id = t.id
                          ORDER BY v.ordinal DESC LIMIT 1), '')
         FROM takes t WHERE t.id = ?1",
    )?;
    let mut rows = Vec::new();
    for id in ids {
        rows.push(stmt.query_row([id], |r| {
            Ok(TakeFacts {
                id: r.get(0)?,
                audio: r.get(1)?,
                pinned: r.get(2)?,
                versions: r.get(3)?,
                text: r.get(4)?,
                ..TakeFacts::default()
            })
        }));
    }
    for row in rows {
        let mut f = row?;
        f.dir = data.join("takes").join(&f.id).exists();
        let mut q = c.prepare(
            "SELECT kind || ':' || CASE WHEN unlinked_at_ms IS NULL THEN 'pending'
                                        ELSE 'unlinked' END
             FROM purge_queue WHERE entity_id = ?1 ORDER BY kind",
        )?;
        f.purge = q
            .query_map([&f.id], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        out.push(f);
    }
    Ok(out)
}

/// Puts every settings group back to the typed default (one revision), if any differs.
fn reset_settings(ipc: &mut IpcClient) -> Result<()> {
    let (revision, current) = ipc.settings()?;
    let defaults = serde_json::to_value(parliq_core::SettingsV1::default())?;
    if current == defaults {
        return Ok(());
    }
    let d = parliq_core::SettingsV1::default();
    let patch = parliq_core::settings::SettingsPatch {
        input: Some(d.input),
        audio: Some(d.audio),
        engine: Some(d.engine),
        output: Some(d.output),
        cleanup: Some(d.cleanup),
        labs: Some(d.labs),
        retention: Some(d.retention),
    };
    let r = ipc.call(parliq_ipc::IpcRequest::UpdateSettings {
        expected: parliq_core::SettingsRevision::new(revision)?,
        patch: Box::new(patch),
    })?;
    ensure!(
        matches!(r, parliq_ipc::IpcResponse::Ack { .. }),
        "settings reset: {r:?}"
    );
    println!("settings reset to defaults (was revision {revision})");
    Ok(())
}

/// `settings-live` (14 M4 IPC row): change `audio.warm_window` over IPC while the agent
/// runs and prove the next take uses it, without a restart. Take 1 opens the default
/// 120 s window, so take 2 starts warm; `off` over IPC closes the window at once (the
/// subscriber sees the committed `settings` invalidation and the status delta), take 3
/// starts cold under the new revision and leaves no window behind. The default is restored.
fn settings_live(
    s: &mut Session,
    ipc: &mut IpcClient,
    hello: &Path,
    checks: &mut Vec<Check>,
    takes: &mut Vec<Value>,
) -> Result<()> {
    use parliq_ipc::{IpcEvent, Topic};
    let (rev0, _) = ipc.settings()?;
    ipc.subscribe(vec![Topic::Settings, Topic::Status])?;
    let words_ok = |t: &Value| words(t["text"].as_str().unwrap_or_default()) == ["hello", "world"];

    let t1 = held_take(s, hello, true, 0)?;
    std::thread::sleep(Duration::from_secs(1));
    let t2 = held_take(s, hello, true, 0)?;
    checks.push(check(
        "default_window_keeps_mic_warm",
        t2["start"]["capture_start"] == "warm",
        t2["start"].to_string(),
    ));
    checks.push(check(
        "takes_admitted_under_initial_revision",
        t1["settings_revision"] == rev0 && t2["settings_revision"] == rev0,
        format!(
            "{} {} (rev {rev0})",
            t1["settings_revision"], t2["settings_revision"]
        ),
    ));

    let rev1 = ipc.set("audio.warm_window", Value::from("off"))?;
    let applied = s.until("agent applies the revision", |v| v["settings"] == rev1)?;
    checks.push(check("applied_live", true, applied.to_string()));
    // The coordinator applies the revision, then capture stops the warm mic.
    let closed = s.until("warm window closes", |v| v["mic"] == false)?;
    checks.push(check("warm_window_closed_now", true, closed.to_string()));
    let (mut invalidated, mut status) = (false, false);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !(invalidated && status) && Instant::now() < deadline {
        match ipc.event(Duration::from_secs(1)) {
            Ok(IpcEvent::StoreChanged { topics, .. }) if topics.contains(&Topic::Settings) => {
                invalidated = true;
            }
            Ok(IpcEvent::StatusChanged { delta, .. })
                if delta.settings_revision.map(|r| r.get()) == Some(rev1) =>
            {
                status = true;
            }
            _ => {}
        }
    }
    checks.push(check(
        "subscriber_invalidated",
        invalidated && status,
        format!("store_changed(settings) {invalidated}, status settings_revision {status}"),
    ));

    let from3 = s.events.len();
    let t3 = held_take(s, hello, true, 0)?;
    checks.push(check(
        "next_take_cold_under_new_revision",
        t3["start"]["capture_start"] == "cold" && t3["settings_revision"] == rev1,
        format!("{} rev {}", t3["start"], t3["settings_revision"]),
    ));
    // With the window off the mic stops at the take's end (usually before its report).
    let stopped = s.events[from3..]
        .iter()
        .rposition(|v| v.get("mic").is_some())
        .map(|i| s.events[from3 + i].clone());
    let after = match stopped {
        Some(v) if v["mic"] == false => v,
        _ => s.until("no window after the take", |v| v["mic"] == false)?,
    };
    checks.push(check("no_window_after_take", true, after.to_string()));
    checks.push(check(
        "inserted",
        [&t1, &t2, &t3].iter().all(|t| t["outcome"] == "inserted"),
        format!("{} {} {}", t1["outcome"], t2["outcome"], t3["outcome"]),
    ));
    checks.push(check(
        "text",
        [&t1, &t2, &t3].iter().all(|t| words_ok(t)),
        format!("{:?} {:?} {:?}", t1["text"], t2["text"], t3["text"]),
    ));
    takes.extend([t1, t2, t3]);

    let rev2 = ipc.set("audio.warm_window", Value::from("120s"))?;
    s.until("default restored", |v| v["settings"] == rev2)?;
    let (now, settings) = ipc.settings()?;
    checks.push(check(
        "restored",
        now == rev2 && settings["audio"]["warm_window"] == "120s",
        format!("revision {now}: {}", settings["audio"]["warm_window"]),
    ));
    Ok(())
}

/// e2e `per-app-style` (02b `cleanup.per_app_style`, 07 §6.7): TextEdit (Light by default)
/// keeps the fillers once a saved rule makes it Verbatim; the change applies between
/// gestures without a restart, and the take records the resolved style.
fn per_app_style(
    s: &mut Session,
    ipc: &mut IpcClient,
    fillers: &Path,
    checks: &mut Vec<Check>,
    takes: &mut Vec<Value>,
) -> Result<()> {
    let light = held_take(s, fillers, true, 0)?;
    let text = light["text"].as_str().unwrap_or_default().to_owned();
    checks.push(check(
        "light_by_default",
        light["clean"]["style"] == "light" && !words(&text).iter().any(|w| w == "um" || w == "uh"),
        format!("{text:?} {}", light["clean"]["style"]),
    ));
    takes.push(light);
    let (_, settings) = ipc.settings()?;
    let mut apps = settings["cleanup"]["per_app_style"].clone();
    apps["com.apple.TextEdit"] = Value::from("verbatim");
    let rev = ipc.set("cleanup.per_app_style", apps)?;
    s.until("settings applied", |v| v["settings"] == rev)?;
    std::thread::sleep(Duration::from_millis(500));
    let verbatim = held_take(s, fillers, true, 0)?;
    let text = verbatim["text"].as_str().unwrap_or_default().to_owned();
    let raw = verbatim["raw_text"].as_str().unwrap_or_default().to_owned();
    checks.push(check(
        "verbatim_keeps_fillers",
        verbatim["clean"]["style"] == "verbatim"
            && words(&text).iter().any(|w| w == "um" || w == "uh")
            && words(&text) == words(&raw),
        format!("{text:?} (raw {raw:?}) {}", verbatim["clean"]["style"]),
    ));
    checks.push(check(
        "outcome_inserted",
        verbatim["outcome"] == "inserted",
        verbatim["outcome"].to_string(),
    ));
    checks.push(check(
        "take_records_settings_revision",
        verbatim["settings_revision"] == rev,
        format!("{} vs {rev}", verbatim["settings_revision"]),
    ));
    std::thread::sleep(Duration::from_millis(1000));
    let rows = history_cleanup_rows(2);
    checks.push(check(
        "history_resolved_styles",
        rows.len() == 2 && rows[0]["style"] == "verbatim" && rows[1]["style"] == "light",
        serde_json::to_string(&rows).unwrap_or_default(),
    ));
    takes.push(verbatim);
    Ok(())
}

/// The held-override text studio-actions expects on the clipboard (from its check detail).
fn checks_board(checks: &[Check]) -> String {
    checks
        .iter()
        .find(|c| c.name == "held_override_version")
        .and_then(|c| c.detail.split_once(" ⟶ "))
        .map(|(_, t)| t.to_owned())
        .unwrap_or_default()
}

/// e2e `studio-actions` (02b §Studio IPC, 13 §3.3.2): two real takes, then Studio, opened
/// from the agent with a harness script that runs the key handlers, pins the fillers take,
/// applies its held `friday → 5` (Studio copies the result), re-runs it (a new version),
/// deletes the hello take (row gone, audio unlinked), takes a `Navigate` from a second
/// Open Studio, and closes its window. The reopened Studio restores the saved selection.
/// `studio-polly` (M6a, 13 §7.1): two takes (one with a held edit), then Studio types
/// `polly` + ⏎ through its harness script. The egg plays to the end by itself: the flight,
/// then the Squawk Report with numbers from the run's History, and History is unchanged
/// (no row, version or attempt written). Frames from run.mp4 show the flight and report.
fn studio_polly(
    s: &mut Session,
    dir: &Path,
    fillers: &Path,
    hello: &Path,
    checks: &mut Vec<Check>,
    takes: &mut Vec<Value>,
) -> Result<()> {
    let a = held_take(s, fillers, true, 0)?;
    let held = a["clean"]["held"].as_array().map_or(0, Vec::len);
    let b = held_take(s, hello, true, 0)?;
    let words_said: usize = [&a, &b]
        .iter()
        .map(|t| {
            t["text"]
                .as_str()
                .unwrap_or_default()
                .split_whitespace()
                .count()
        })
        .sum();
    takes.extend([a, b]);
    close_textedit();
    std::thread::sleep(Duration::from_secs(1));
    let db = run_db();
    let counts = |db: &Path| -> Result<(i64, i64, i64)> {
        let c =
            rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Ok(c.query_row(
            "SELECT (SELECT count(*) FROM takes), (SELECT count(*) FROM transcript_versions),
                    (SELECT count(*) FROM delivery_attempts)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?)
    };
    let before = counts(&db)?;

    let script = dir.join("studio-script.json");
    std::fs::write(
        &script,
        serde_json::to_string_pretty(&json!([
            "wait ms 2500",
            "polly",
            "wait squawk",
            "wait polly gone",
            "wait ms 1000",
            "close"
        ]))?,
    )?;
    let log_from = crate::studio::log_len();
    s.studio_open_with(&[
        "--harness-script".into(),
        script.to_string_lossy().into_owned(),
    ])?;
    let running = crate::studio::wait_running(Duration::from_secs(15));
    checks.push(check(
        "studio_launched",
        running.is_some(),
        format!("{running:?}"),
    ));
    let gone = crate::studio::wait_gone(Duration::from_secs(60));
    checks.push(check(
        "studio_closes_its_window_and_exits",
        gone.is_some(),
        format!("{gone:?}"),
    ));
    let log = crate::studio::log_since(log_from);
    std::fs::write(dir.join("studio.log"), &log)?;
    let steps: Vec<&str> = log.lines().filter(|l| l.contains("harness step")).collect();
    checks.push(check(
        "every_script_step_ok",
        steps.len() == 6 && steps.iter().all(|l| l.contains("ok=true")),
        steps.join(" | "),
    ));
    let report = log.lines().find(|l| l.contains("squawk report"));
    let field = |k: &str| {
        report.and_then(|l| {
            l.split(&format!("{k}="))
                .nth(1)?
                .split_whitespace()
                .next()?
                .parse::<usize>()
                .ok()
        })
    };
    checks.push(check(
        "squawk_counts_history",
        field("takes") == Some(2)
            && field("words") == Some(words_said)
            && field("kept_as_said") == Some(held),
        format!(
            "{} (want takes=2 words={words_said} kept_as_said={held})",
            report.unwrap_or("no squawk report line").trim()
        ),
    ));
    let after = counts(&db)?;
    checks.push(check(
        "history_unchanged_by_the_egg",
        before == after,
        format!("takes/versions/attempts {before:?} → {after:?}"),
    ));
    Ok(())
}

fn studio_actions(
    s: &mut Session,
    dir: &Path,
    fillers: &Path,
    hello: &Path,
    checks: &mut Vec<Check>,
    takes: &mut Vec<Value>,
) -> Result<()> {
    let a = held_take(s, fillers, true, 0)?;
    let held = a["clean"]["held"].as_array().map_or(0, Vec::len);
    checks.push(check(
        "fillers_take_held_edit",
        held == 1,
        a["clean"].to_string(),
    ));
    let b = held_take(s, hello, true, 0)?;
    checks.push(check(
        "hello_take",
        words(b["text"].as_str().unwrap_or_default()) == ["hello", "world"],
        b["text"].to_string(),
    ));
    takes.extend([a, b]);
    close_textedit();
    std::thread::sleep(Duration::from_secs(1));
    let db = run_db();
    let ids = take_ids(&db)?;
    let [a_id, b_id] = [ids[0].clone(), ids[1].clone()];

    let script = dir.join("studio-script.json");
    std::fs::write(
        &script,
        serde_json::to_string_pretty(&json!([
            "select 1",
            "pin",
            "wait pinned",
            "apply",
            "wait copied",
            "rerun",
            "wait versions 3",
            "select 0",
            "delete",
            "wait gone",
            "wait navigate",
            "wait ms 1500",
            "close"
        ]))?,
    )?;
    let log_from = crate::studio::log_len();
    let agent_from = agent_log().len();
    s.studio_open_with(&[
        "--harness-script".into(),
        script.to_string_lossy().into_owned(),
    ])?;
    let running = crate::studio::wait_running(Duration::from_secs(15));
    checks.push(check(
        "studio_launched",
        running.is_some(),
        format!("{running:?}"),
    ));
    // A second Open Studio while it runs: the agent sends `Navigate` (02b).
    std::thread::sleep(Duration::from_secs(4));
    s.studio_open()?;
    std::thread::sleep(Duration::from_secs(2));
    let _ = Command::new("screencapture")
        .args(["-x", "-C"])
        .arg(dir.join("studio.png"))
        .status();
    let gone = crate::studio::wait_gone(Duration::from_secs(120));
    checks.push(check(
        "studio_closes_its_window_and_exits",
        gone.is_some(),
        format!("{gone:?}"),
    ));
    let log = crate::studio::log_since(log_from);
    checks.push(check(
        "studio_connected_over_ipc",
        log.contains("connected to the agent"),
        "",
    ));
    let steps: Vec<&str> = log.lines().filter(|l| l.contains("harness step")).collect();
    checks.push(check(
        "every_script_step_ok",
        steps.len() == 13 && steps.iter().all(|l| l.contains("ok=true")),
        steps.join(" | "),
    ));
    std::fs::write(dir.join("studio.log"), &log)?;

    // What the agent stored, read from the run's History.
    let c = rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let pinned: bool = c.query_row(
        "SELECT pinned_at_ms IS NOT NULL FROM takes WHERE id = ?1",
        [&a_id],
        |r| r.get(0),
    )?;
    checks.push(check("pinned_over_ipc", pinned, a_id.clone()));
    let mut stmt = c.prepare(
        "SELECT purpose, clean_text, raw_text,
                json_array_length(json_extract(clean_record_json, '$.record.held_back'))
         FROM transcript_versions WHERE take_id = ?1 ORDER BY ordinal",
    )?;
    let versions: Vec<(String, String, String, Option<i64>)> = stmt
        .query_map([&a_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<_, _>>()?;
    let purposes: Vec<&str> = versions.iter().map(|v| v.0.as_str()).collect();
    checks.push(check(
        "versions_original_override_rerun",
        purposes == ["original", "held_override", "rerun"],
        format!("{purposes:?}"),
    ));
    let over = versions.iter().find(|v| v.0 == "held_override");
    checks.push(check(
        "held_override_version",
        over.is_some_and(|v| {
            let w = words(&v.1);
            w.iter().any(|x| x == "5") && !w.iter().any(|x| x == "friday") && v.3 == Some(0)
        }),
        format!(
            "{} ⟶ {}",
            over.map_or(-1, |v| v.3.unwrap_or(-1)),
            over.map(|v| v.1.clone()).unwrap_or_default()
        ),
    ));
    let overrides: i64 = c.query_row(
        "SELECT count(*) FROM held_overrides WHERE take_id = ?1 AND action = 'copy'
           AND result_version_id IS NOT NULL",
        [&a_id],
        |r| r.get(0),
    )?;
    checks.push(check(
        "held_override_logged",
        overrides == 1,
        overrides.to_string(),
    ));
    let rerun = versions.iter().find(|v| v.0 == "rerun");
    checks.push(check(
        "rerun_new_version",
        rerun.is_some_and(|v| words(&v.2).iter().any(|w| w == "friday" || w == "ship")),
        format!("{:?}", rerun.map(|v| (&v.1, &v.2))),
    ));
    let rerun_attempts: i64 = c.query_row(
        "SELECT count(*) FROM delivery_attempts WHERE take_id = ?1",
        [&a_id],
        |r| r.get(0),
    )?;
    checks.push(check(
        "rerun_never_delivered",
        rerun_attempts == 1,
        format!("{rerun_attempts} attempts (the original only)"),
    ));
    let b_row: i64 = c.query_row("SELECT count(*) FROM takes WHERE id = ?1", [&b_id], |r| {
        r.get(0)
    })?;
    let unlinked: i64 = c.query_row(
        "SELECT count(*) FROM purge_queue WHERE entity_id = ?1 AND kind = 'take'
           AND unlinked_at_ms IS NOT NULL",
        [&b_id],
        |r| r.get(0),
    )?;
    let spool = dir.join("history/takes").join(&b_id);
    checks.push(check(
        "deleted_take_and_audio_unlinked",
        b_row == 0 && unlinked == 1 && !spool.exists(),
        format!(
            "row={b_row} unlinked={unlinked} spool_exists={}",
            spool.exists()
        ),
    ));
    let alog = agent_log();
    let alog = &alog[agent_from.min(alog.len())..];
    checks.push(check(
        "agent_logged_actions",
        [
            "history: pin",
            "history: held edit resolved",
            "history: re-run stored",
            "history: deleted",
            "navigate sent",
            "studio state saved",
        ]
        .iter()
        .all(|l| alog.contains(l)),
        alog.lines()
            .filter(|l| {
                l.contains("history:") || l.contains("navigate") || l.contains("studio state")
            })
            .map(str::trim)
            .collect::<Vec<_>>()
            .join(" | "),
    ));

    // Reopened, Studio restores the selection the agent kept from the close (13 §3.3.1).
    let log_from = crate::studio::log_len();
    s.studio_open()?;
    let running = crate::studio::wait_running(Duration::from_secs(15));
    std::thread::sleep(Duration::from_secs(4));
    let log = crate::studio::log_since(log_from);
    let restored = log.lines().find(|l| l.contains("ui state restored"));
    checks.push(check(
        "reopened_restores_selection",
        running.is_some() && restored.is_some_and(|l| l.contains("selected=true")),
        restored.unwrap_or("no restore line").trim().to_owned(),
    ));
    let how = crate::studio::close();
    let gone = crate::studio::wait_gone(Duration::from_secs(5));
    checks.push(check(
        "reopened_studio_quits",
        gone.is_some(),
        format!("{how}: {gone:?}"),
    ));
    let agent_alive = Command::new("pgrep")
        .args(["-f", "Parliq Dev.app/Contents/MacOS/parliq"])
        .output()
        .is_ok_and(|o| o.status.success());
    checks.push(check("agent_keeps_running", agent_alive, ""));
    Ok(())
}

/// e2e `studio-vocabulary` (13 §2.12, §3.3.3; 01 AC-14.1; the M4 teach row): the S2c
/// clip t19 dictated untaught (the model writes "Ghosty") and its near-miss control; then
/// Studio, opened from the agent with a harness script, teaches the misheard word from the
/// t19 take (the preview must change that take only and show it fixed), saves it, and
/// adds, edits and deletes a second term in the Vocabulary tab, with the test field. The
/// same clip dictated after Studio closes pastes the taught term (no restart), the control
/// stays as said, and nothing already stored was rewritten.
fn studio_vocabulary(
    s: &mut Session,
    dir: &Path,
    checks: &mut Vec<Check>,
    takes: &mut Vec<Value>,
) -> Result<()> {
    let root = crate::root();
    let vocab = root.join("fixtures/e2e/vocabulary.wav");
    let control = root.join("fixtures/e2e/vocab-control.wav");
    let a = held_take(s, &vocab, true, 0)?;
    let raw = a["raw_text"].as_str().unwrap_or_default().to_owned();
    // The misheard spelling as the model wrote it, the word after "in" ("Open a new tab in
    // X and run the tests"): unbiased Core ML has written "Ghosty" and "Gusti".
    let raw_words: Vec<&str> = raw
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let heard = raw_words
        .iter()
        .position(|w| w.eq_ignore_ascii_case("in"))
        .and_then(|i| raw_words.get(i + 1))
        .copied()
        .unwrap_or("Ghosty")
        .to_owned();
    checks.push(check(
        "untaught_take_misheard",
        a["outcome"] == "inserted" && !raw.contains("Ghostty"),
        format!("{} {raw:?} → heard {heard:?}", a["outcome"]),
    ));
    let b = held_take(s, &control, true, 0)?;
    checks.push(check(
        "control_take",
        words(b["text"].as_str().unwrap_or_default())
            == ["our", "ghost", "story", "kept", "the", "kids", "awake"],
        b["text"].to_string(),
    ));
    takes.extend([a, b]);
    close_textedit();
    std::thread::sleep(Duration::from_secs(1));

    let script = dir.join("studio-script.json");
    let steps = json!([
        "select 1",
        format!("teach {heard} => Ghostty"),
        "wait preview",
        "wait ms 2500",
        "teach-save",
        "wait saves 1",
        "wait ms 1000",
        "tab vocabulary",
        "add-term Nemotron|nema tron",
        "wait saves 2",
        "wait terms 2",
        "edit-term Nemotron|nema tron|nemo tron",
        "wait saves 3",
        "wait ms 1000",
        format!("test I opened {} and nema tron", heard.to_lowercase()),
        "wait ms 2500",
        "delete-term Nemotron",
        "wait saves 4",
        "wait terms 1",
        "wait ms 1500",
        "close"
    ]);
    let n_steps = steps.as_array().map_or(0, Vec::len);
    std::fs::write(&script, serde_json::to_string_pretty(&steps)?)?;
    let log_from = crate::studio::log_len();
    let agent_from = agent_log().len();
    s.studio_open_with(&[
        "--harness-script".into(),
        script.to_string_lossy().into_owned(),
    ])?;
    let running = crate::studio::wait_running(Duration::from_secs(15));
    checks.push(check(
        "studio_launched",
        running.is_some(),
        format!("{running:?}"),
    ));
    std::thread::sleep(Duration::from_secs(6));
    let _ = Command::new("screencapture")
        .args(["-x", "-C"])
        .arg(dir.join("studio.png"))
        .status();
    let gone = crate::studio::wait_gone(Duration::from_secs(120));
    checks.push(check(
        "studio_closes_its_window_and_exits",
        gone.is_some(),
        format!("{gone:?}"),
    ));
    let log = crate::studio::log_since(log_from);
    std::fs::write(dir.join("studio.log"), &log)?;
    let steps: Vec<&str> = log.lines().filter(|l| l.contains("harness step")).collect();
    checks.push(check(
        "every_script_step_ok",
        steps.len() == n_steps && steps.iter().all(|l| l.contains("ok=true")),
        steps.join(" | "),
    ));
    // The preview: only the t19 take changes, and the taught take shows the term.
    let preview = steps
        .iter()
        .find(|l| l.contains("step=wait preview"))
        .copied()
        .unwrap_or("");
    checks.push(check(
        "teach_preview_changes_one_take",
        preview.contains("matches=1 ") && preview.contains("scanned=2"),
        preview.trim().to_owned(),
    ));
    checks.push(check(
        "teach_preview_fixes_taught_take",
        preview.contains("focus_after=") && preview.contains("Ghostty"),
        preview.trim().to_owned(),
    ));
    let test = steps
        .iter()
        .find(|l| l.contains("step=test "))
        .copied()
        .unwrap_or("");
    checks.push(check(
        "test_field_uses_library",
        test.contains("Ghostty") && test.contains("Nemotron"),
        test.trim().to_owned(),
    ));
    let alog = agent_log();
    let alog = &alog[agent_from.min(alog.len())..];
    checks.push(check(
        "agent_served_preview_and_saves",
        alog.contains("teach preview") && alog.matches("vocabulary saved over IPC").count() == 4,
        alog.lines()
            .filter(|l| l.contains("teach preview") || l.contains("vocabulary"))
            .map(str::trim)
            .collect::<Vec<_>>()
            .join(" | "),
    ));

    // The next take uses the taught term: no restart.
    open_textedit(dir)?;
    let c = held_take(s, &vocab, true, 0)?;
    let text = c["text"].as_str().unwrap_or_default().to_owned();
    checks.push(check(
        "pasted_taught_term",
        c["outcome"] == "inserted"
            && text.contains("Ghostty")
            && words(&text)
                == [
                    "open", "a", "new", "tab", "in", "ghostty", "and", "run", "the", "tests",
                ],
        format!("{text:?} raw {:?}", c["raw_text"]),
    ));
    let d = held_take(s, &control, true, 0)?;
    checks.push(check(
        "control_unchanged_after_teach",
        words(d["text"].as_str().unwrap_or_default())
            == ["our", "ghost", "story", "kept", "the", "kids", "awake"],
        format!("{:?} raw {:?}", d["text"], d["raw_text"]),
    ));
    takes.extend([c, d]);
    std::thread::sleep(Duration::from_millis(1000));

    // What the store holds: the current revision is the taught term alone (Nemotron was
    // added, edited and deleted), the new takes name it, and the old takes keep one
    // version each (a teach never rewrites History).
    let db = run_db();
    let conn =
        rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let (current, dict): (i64, String) = conn.query_row(
        "SELECT r.id, r.dictionary_json FROM store_state s
         JOIN rule_revisions r ON r.id = s.current_rules_id",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let dict: Value = serde_json::from_str(&dict)?;
    let terms = dict["terms"].as_array().cloned().unwrap_or_default();
    checks.push(check(
        "stored_revision_has_taught_term",
        current == 5
            && terms.len() == 1
            && terms[0]["canonical"] == "Ghostty"
            && terms[0]["sounds_like"]
                .as_array()
                .is_some_and(|s| s.iter().any(|x| x.as_str() == Some(heard.as_str()))),
        format!("r{current} {dict}"),
    ));
    let mut st = conn.prepare(
        "SELECT t.rule_revision_id, (SELECT count(*) FROM transcript_versions v
                                     WHERE v.take_id = t.id)
         FROM takes t ORDER BY t.accepted_at_ms",
    )?;
    let rows: Vec<(i64, i64)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    checks.push(check(
        "takes_frozen_and_untouched",
        rows == [(1, 1), (1, 1), (current, 1), (current, 1)],
        format!("{rows:?}"),
    ));
    drop(st);
    drop(conn);
    vocabulary_used_and_import(s, dir, &heard, checks)
}

/// The second Studio visit of `studio-vocabulary` (M4 leftovers, 13 §3.3.3): the USED
/// column counts the take that wrote Ghostty; a pasted CSV previews a new term, an
/// existing one already there, a common-word spelling with its warning, a duplicate row
/// merged and an empty name refused, then imports as one rule revision.
fn vocabulary_used_and_import(
    s: &mut Session,
    dir: &Path,
    heard: &str,
    checks: &mut Vec<Check>,
) -> Result<()> {
    let csv = dir.join("import.csv");
    std::fs::write(
        &csv,
        format!(
            "term,typed,sounds like\nOmarchy,omarchy,oh marky; o marchy\nghostty,,{heard}\nRune,,ruin\nomarchy,,omarky\n,orphan,\n"
        ),
    )?;
    let steps = json!([
        "tab vocabulary",
        "wait used Ghostty 1",
        "wait ms 2500",
        format!("import-csv {}", csv.display()),
        "wait import-plan 2",
        "wait ms 3000",
        "import-save",
        "wait imports 1",
        "wait terms 3",
        "wait ms 2500",
        "close"
    ]);
    let n_steps = steps.as_array().map_or(0, Vec::len);
    let script = dir.join("studio-script-import.json");
    std::fs::write(&script, serde_json::to_string_pretty(&steps)?)?;
    let log_from = crate::studio::log_len();
    s.studio_open_with(&[
        "--harness-script".into(),
        script.to_string_lossy().into_owned(),
    ])?;
    let shot = |name: &str| {
        let _ = Command::new("screencapture")
            .args(["-x", "-C"])
            .arg(dir.join(name))
            .status();
    };
    let wait = |name: &str| {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(40) {
            if crate::studio::log_since(log_from).contains(&format!("step={name} ok=")) {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    wait("wait used Ghostty 1");
    std::thread::sleep(Duration::from_millis(1000));
    shot("vocab-used.png");
    wait("wait import-plan 2");
    std::thread::sleep(Duration::from_millis(1200));
    shot("vocab-import-preview.png");
    wait("wait terms 3");
    std::thread::sleep(Duration::from_millis(1000));
    shot("vocab-imported.png");
    let gone = crate::studio::wait_gone(Duration::from_secs(60));
    checks.push(check(
        "import_studio_closes",
        gone.is_some(),
        format!("{gone:?}"),
    ));
    let log = crate::studio::log_since(log_from);
    std::fs::write(dir.join("studio-import.log"), &log)?;
    let lines: Vec<&str> = log.lines().filter(|l| l.contains("harness step")).collect();
    checks.push(check(
        "import_script_steps_ok",
        lines.len() == n_steps && lines.iter().all(|l| l.contains("ok=true")),
        lines.join(" | "),
    ));
    let find = |name: &str| {
        lines
            .iter()
            .find(|l| l.contains(&format!("step={name}")))
            .map(|l| l.trim().to_owned())
            .unwrap_or_default()
    };
    checks.push(check(
        "used_counts_the_taught_take",
        find("wait used").contains("ok=true"),
        find("wait used"),
    ));
    let plan = find("wait import-plan");
    checks.push(check(
        "import_preview_dedupes_and_validates",
        plan.contains("5 rows · 2 new · 0 add spellings · 2 already there · 1 error")
            && !plan.contains("1 errors"),
        plan,
    ));
    let conn = rusqlite::Connection::open_with_flags(
        run_db(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let (current, dict): (i64, String) = conn.query_row(
        "SELECT r.id, r.dictionary_json FROM store_state s
         JOIN rule_revisions r ON r.id = s.current_rules_id",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let dict: Value = serde_json::from_str(&dict)?;
    let names: Vec<String> = dict["terms"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|t| t["canonical"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    checks.push(check(
        "import_is_one_rule_revision",
        current == 6 && names == ["Ghostty", "Omarchy", "Rune"],
        format!("r{current} {names:?}"),
    ));
    let used_rows: i64 = conn.query_row(
        "SELECT count(*) FROM history_search_rows WHERE terms_text != ''",
        [],
        |r| r.get(0),
    )?;
    checks.push(check(
        "store_records_term_usage",
        used_rows >= 1,
        format!("{used_rows} takes with terms"),
    ));
    Ok(())
}

/// The run's take IDs, oldest first.
fn take_ids(db: &Path) -> Result<Vec<String>> {
    let c = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut stmt = c.prepare("SELECT id FROM takes ORDER BY accepted_at_ms, id")?;
    let ids: Vec<String> = stmt
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    ensure!(
        ids.len() >= 2,
        "expected two takes in the run's History, found {}",
        ids.len()
    );
    Ok(ids)
}

/// Scenarios, for usage and errors.
pub const SCENARIOS: &str = "hello, clipboard-during-hold, settings-live, long-take, cleanup-fillers, per-app-style, first-word-cold, first-word-warm, onset-cold, draft-secure-field, cancel, warming-model, recover-after-kill, quit-drain, cold-after-park, pressure-park, pressure-dispatch, retention, studio-history, studio-actions, studio-labs, vocabulary, studio-polly, studio-vocabulary, studio-settings, studio-models, studio-model-switch, studio-model-hf, stale-grant, onboarding, editor-draft, editor-recover, editor-picker, editor-preview, realtime-parity";

/// `rune_hud`: run the agent with the Rune overlay instead of the Core Animation HUD (the
/// Windows/Linux renderer, ADR-040), to see the shared HUD logic drawn by Rune.
pub fn e2e(scenario: &str, profile: Profile, rune_hud: bool) -> Result<()> {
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
    let suffix = if rune_hud { "-rune" } else { "" };
    let dir: PathBuf = root.join(format!("results/e2e/{ts}-{scenario}{suffix}"));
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
    let timing_before = timing_lines().len();
    let dwell = SHORT_DWELL_MS.to_string();
    use_run_history(&dir.join("history"));
    let mut extra: Vec<&str> = match scenario {
        "cold-after-park" => vec!["--warm-dwell-ms", &dwell],
        // Keep hot: only memory pressure may park.
        "pressure-park" | "pressure-dispatch" => vec!["--warm-dwell-ms", "0"],
        _ => Vec::new(),
    };
    if rune_hud {
        extra.push("--rune-hud");
    }
    // `warming-model`: every engine load is held back 6 s, so the take lands while it runs.
    let warming = scenario == "warming-model";
    if warming {
        extra.extend(["--harness-load-delay-ms", "6000"]);
    }
    // cleanup-fillers: a fixture user rule that G1 must hold ("would add a number");
    // studio-actions applies that held edit from Studio.
    if ["cleanup-fillers", "studio-actions"].contains(&scenario) {
        extra.extend(["--user-rule", "friday=5"]);
    }
    // vocabulary: one term, saved through the store at launch (rule revision 2), with no
    // sounds-like spelling, so only the engine's shadow trie can write it.
    if scenario == "vocabulary" {
        extra.extend(["--vocab-term", "Ghostty"]);
    }
    // onboarding: every grant reads "not asked" until Studio requests it, so the agent
    // opens Studio into onboarding, which runs this script.
    let onboarding_script;
    if scenario == "onboarding" {
        onboarding_script = setup::write_onboarding_script(&dir)?
            .to_string_lossy()
            .into_owned();
        extra.extend([
            "--harness-permissions-unasked",
            "--harness-onboarding-script",
            &onboarding_script,
        ]);
    }
    // studio-models: Settings › Model on a registry of the run's own (clones).
    let models_home;
    let models_arg;
    let prepared = match scenario {
        "studio-models" => Some(setup::prepare_models_home(&dir)?),
        // ADR-110, ADR-111: the daily-model switch and the Hugging Face add, each on its own
        // registry.
        "studio-model-switch" => Some(models::prepare_switch_home(&dir)?),
        "studio-model-hf" => Some(models::prepare_hf_home(&dir)?),
        _ => None,
    };
    if let Some(home) = prepared {
        models_home = home;
        models_arg = models_home.to_string_lossy().into_owned();
        extra.extend(["--harness-models-dir", &models_arg]);
    } else {
        models_home = PathBuf::new();
    }
    // stale-grant: Accessibility reads possibly stale until Studio repairs it (dry run).
    let stale_script;
    if scenario == "stale-grant" {
        stale_script = setup::write_stale_script(&dir)?
            .to_string_lossy()
            .into_owned();
        extra.extend([
            "--harness-stale-grant",
            "ax",
            "--harness-onboarding-script",
            &stale_script,
        ]);
    }
    let (studio_from, agent_from) = (crate::studio::log_len(), agent_log().len());
    launch_with(&app, &extra)?;
    let mut s = Session::connect(&dir.join("events.jsonl"))?;
    // Settings persist in the dev profile's store (02b): every scenario starts from the
    // typed defaults, so a run that changed one (settings-live) can't leak into the next.
    // Only `settings-live` needs IPC; the others go on without it (an agent without
    // History, e.g. on a store migrated by a newer build, serves no socket).
    let needs_ipc = [
        "settings-live",
        "per-app-style",
        "studio-actions",
        "studio-labs",
        "studio-vocabulary",
        "studio-settings",
        "studio-models",
        "studio-model-switch",
        "studio-model-hf",
    ]
    .contains(&scenario);
    let ipc_wait = Duration::from_secs(if needs_ipc { 30 } else { 5 });
    let mut ipc = match IpcClient::connect(&crate::ipc::socket_path(profile)?, ipc_wait) {
        Ok(mut c) => {
            reset_settings(&mut c)?;
            Some(c)
        }
        Err(e) if !needs_ipc => {
            println!("warning: settings not reset ({e:#})");
            None
        }
        Err(e) => return Err(e.context("agent IPC socket")),
    };
    // The agent launches Parked (04 §7.1); the first press loads the model while its audio
    // queues. The pause lets launch work settle before the first press.
    if !warming {
        std::thread::sleep(Duration::from_secs(3));
    }

    let mut checks = Vec::new();
    let mut takes = Vec::new();
    let sentinel = format!("parliq-e2e-sentinel-{ts}");
    // studio-actions: Studio copies the applied held edit (13 §2.6), so the board then
    // holds that text, not the sentinel.
    let mut expected_board: Option<String> = None;
    let result = (|| -> Result<()> {
        set_clipboard(&sentinel)?;
        if ![
            "draft-secure-field",
            "recover-after-kill",
            "quit-drain",
            "studio-labs",
            "onboarding",
            "stale-grant",
            "editor-draft",
            "editor-recover",
            "editor-preview",
        ]
        .contains(&scenario)
        {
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
            "clipboard-during-hold" => {
                clipboard_during_hold(&mut s, &hello, ts, &mut checks, &mut takes)?;
                expected_board = takes
                    .last()
                    .and_then(|t| t["copied_during_hold"].as_str())
                    .map(str::to_owned);
            }
            "vocabulary" => {
                // M3 vocabulary row: fixtures/e2e/vocabulary.wav is S2c clip t19 (`say -v
                // Moira "Open a new tab in Ghostty and run the tests."`); the model alone
                // writes "Ghosty". vocab-control.wav is S2c f06 ("Our ghost story kept the
                // kids awake."), a near miss that must stay as said.
                let vocab = root.join("fixtures/e2e/vocabulary.wav");
                let control = root.join("fixtures/e2e/vocab-control.wav");
                let t = held_take(&mut s, &vocab, true, 0)?;
                checks.push(check(
                    "inserted",
                    t["outcome"] == "inserted",
                    t["outcome"].to_string(),
                ));
                let raw = t["raw_text"].as_str().unwrap_or_default();
                checks.push(check(
                    "engine_spelled_term",
                    raw.contains("Ghostty"),
                    format!("{raw:?}"),
                ));
                let text = t["text"].as_str().unwrap_or_default();
                checks.push(check(
                    "pasted_term",
                    text.contains("Ghostty")
                        && words(text)
                            == [
                                "open", "a", "new", "tab", "in", "ghostty", "and", "run", "the",
                                "tests",
                            ],
                    format!("{text:?}"),
                ));
                takes.push(t);
                let t = held_take(&mut s, &control, true, 0)?;
                let text = t["text"].as_str().unwrap_or_default();
                checks.push(check(
                    "control_unchanged",
                    t["outcome"] == "inserted"
                        && words(text) == ["our", "ghost", "story", "kept", "the", "kids", "awake"],
                    format!("{} {text:?} raw {:?}", t["outcome"], t["raw_text"]),
                ));
                takes.push(t);
                let t = held_take(&mut s, &hello, true, 0)?;
                checks.push(check(
                    "hello_unchanged",
                    words(t["text"].as_str().unwrap_or_default()) == ["hello", "world"],
                    format!("{:?}", t["text"]),
                ));
                takes.push(t);
                // Every take names the stored revision that holds the term (02b).
                std::thread::sleep(Duration::from_millis(1000));
                let db = run_db().to_string_lossy().into_owned();
                let q = "SELECT t.rule_revision_id AS rev, \
                           json_extract(r.dictionary_json, '$.terms[0].canonical') AS term, \
                           s.current_rules_id AS current \
                         FROM takes t JOIN rule_revisions r ON r.id = t.rule_revision_id \
                         CROSS JOIN store_state s ORDER BY t.accepted_at_ms";
                let rows: Vec<Value> = Command::new("sqlite3")
                    .args(["-readonly", "-json", &db, q])
                    .output()
                    .ok()
                    .and_then(|o| serde_json::from_slice(&o.stdout).ok())
                    .unwrap_or_default();
                checks.push(check(
                    "takes_record_rule_revision",
                    rows.len() == 3
                        && rows
                            .iter()
                            .all(|r| r["rev"] == 2 && r["current"] == 2 && r["term"] == "Ghostty"),
                    serde_json::to_string(&rows).unwrap_or_default(),
                ));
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
                held_checks(&mut checks, &s.events, &t, "✓ 9 w  ◆ 1 kept as said");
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
                held_checks(&mut checks, &s.events, &t, "→ 9 w  ◆ 1 kept as said");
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
            "settings-live" => {
                let ipc = ipc.as_mut().context("agent IPC socket")?;
                settings_live(&mut s, ipc, &hello, &mut checks, &mut takes)?;
            }
            "per-app-style" => {
                let ipc = ipc.as_mut().context("agent IPC socket")?;
                per_app_style(&mut s, ipc, &fillers, &mut checks, &mut takes)?;
            }
            "studio-labs" => studio_labs::run(&mut s, &dir, &app, &hello, &mut checks, &mut takes)?,
            "studio-vocabulary" => {
                studio_vocabulary(&mut s, &dir, &mut checks, &mut takes)?;
            }
            "studio-settings" => {
                let ipc = ipc.as_mut().context("agent IPC socket")?;
                setup::studio_settings(
                    &mut s,
                    ipc,
                    &dir,
                    &fillers,
                    &hello,
                    &mut checks,
                    &mut takes,
                )?;
            }
            "stale-grant" => {
                setup::stale_grant(&dir, studio_from, agent_from, &mut checks)?;
            }
            "studio-model-switch" => {
                models::studio_model_switch(
                    &mut s,
                    &dir,
                    &models_home,
                    &hello,
                    agent_from,
                    &mut checks,
                    &mut takes,
                )?;
            }
            "studio-model-hf" => {
                models::studio_model_hf(
                    &mut s,
                    &dir,
                    &models_home,
                    &hello,
                    agent_from,
                    &mut checks,
                    &mut takes,
                )?;
            }
            "studio-models" => {
                setup::studio_models(
                    &mut s,
                    &dir,
                    &models_home,
                    &hello,
                    agent_from,
                    &mut checks,
                    &mut takes,
                )?;
            }
            "onboarding" => {
                setup::onboarding(
                    &mut s,
                    &dir,
                    &hello,
                    studio_from,
                    agent_from,
                    &mut checks,
                    &mut takes,
                )?;
            }
            "studio-actions" => {
                studio_actions(&mut s, &dir, &fillers, &hello, &mut checks, &mut takes)?;
                expected_board = Some(checks_board(&checks));
            }
            "studio-polly" => {
                studio_polly(&mut s, &dir, &fillers, &hello, &mut checks, &mut takes)?;
            }
            // M6b: the editor's Copy leaves the draft on the clipboard; Send restores it.
            "editor-draft" => {
                expected_board = Some(editor::editor_draft(
                    &mut s,
                    &root,
                    &dir,
                    &mut checks,
                    &mut takes,
                )?);
            }
            "editor-recover" => editor::editor_recover(&mut s, &app, &root, &dir, &mut checks)?,
            "realtime-parity" => editor::realtime_parity(&mut s, &root, &mut checks, &mut takes)?,
            "editor-picker" => editor::editor_picker(&mut s, &root, &dir, &mut checks, &mut takes)?,
            "editor-preview" => {
                editor::editor_preview(&mut s, &root, &dir, &mut checks, &mut takes)?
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
            "long-take" => {
                // M2: a ~2 minute take is pasted whole, and release-to-text stays short
                // because only the last chunk is left to decode at key-up.
                let (wav, script, sha) = say_fixture(&root, "120s")?;
                let t = held_take(&mut s, &wav, true, 0)?;
                checks.push(check(
                    "inserted",
                    t["outcome"] == "inserted",
                    t["outcome"].to_string(),
                ));
                let text = t["text"].as_str().unwrap_or_default();
                let e = wer(&script, text);
                checks.push(check(
                    "text_matches_script",
                    e <= 0.08,
                    format!("WER {e:.3} vs fixtures/e2e/long/120s.txt (wav sha256 {sha})"),
                ));
                let secs = t["audio_samples"].as_f64().unwrap_or(0.0) / 16_000.0;
                checks.push(check(
                    "take_is_long",
                    secs >= 60.0,
                    format!("{secs:.1} s of take audio"),
                ));
                checks.push(check(
                    "audio_ends_at_fence",
                    t["audio_samples"] == t["fence_sample"],
                    format!("{} vs {}", t["audio_samples"], t["fence_sample"]),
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
            "recover-after-kill" => {
                // M1: killing the agent mid-take recovers its valid checkpointed prefix;
                // the recovered take is offered (a draft, ⌃⌥V), never pasted on restart.
                let target = crate::perf::build_target_app(&root)?;
                let log = dir.join("target.jsonl");
                crate::perf::launch_target(&target, &log)?;
                std::thread::sleep(Duration::from_millis(800));
                s.edge("down")?;
                s.hud("listening")?;
                let player = play(&hello)?;
                ensure!(
                    player.wait_with_output()?.status.success(),
                    "fixture playback failed"
                );
                // Still holding: let at least one 1 s spool checkpoint cover the speech.
                std::thread::sleep(Duration::from_millis(1_500));
                let held: Vec<&str> = s.events.iter().filter_map(|e| e["hud"].as_str()).collect();
                checks.push(check(
                    "killed_mid_take",
                    held.last() == Some(&"listening")
                        && !s.events.iter().any(|e| e.get("take").is_some()),
                    held.join(" → "),
                ));
                kill_agent();
                let before = crate::perf::read_target(&log).0.len();
                launch(&app)?;
                s = Session::connect(&dir.join("events-after-restart.jsonl"))?;
                let rec = s.until("recovered drafts", |v| v.get("recovered").is_some())?;
                let texts: Vec<String> = rec["recovered"]["texts"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|t| t.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                checks.push(check(
                    "recovered_one_draft",
                    texts.len() == 1,
                    rec["recovered"].to_string(),
                ));
                let recovered = texts.first().cloned().unwrap_or_default();
                checks.push(check(
                    "recovered_text",
                    words(&recovered) == ["hello", "world"],
                    format!("{recovered:?}"),
                ));
                // Give a wrong auto-paste every chance to show up before checking.
                std::thread::sleep(Duration::from_secs(3));
                let after = crate::perf::read_target(&log).0.len();
                checks.push(check(
                    "nothing_pasted_on_restart",
                    after == before,
                    format!("target changes {before} before the restart, {after} after"),
                ));
                crate::perf::focus_target(&target);
                s.edge("paste_last")?;
                let p = s.until("paste last result", |v| v.get("paste_last").is_some())?;
                checks.push(check(
                    "paste_last_inserted",
                    p["paste_last"]["outcome"] == "inserted",
                    p["paste_last"].to_string(),
                ));
                std::thread::sleep(Duration::from_millis(800));
                let (changes, _) = crate::perf::read_target(&log);
                let pasted: Vec<&str> = changes[after..]
                    .iter()
                    .map(|c| c.inserted.as_str())
                    .collect();
                checks.push(check(
                    "paste_last_delivers_recovered_text",
                    pasted.iter().any(|t| t.trim() == recovered.trim()) && !recovered.is_empty(),
                    format!("{pasted:?}"),
                ));
                crate::perf::quit_target();
            }
            "quit-drain" => {
                // 06 Quit: a take still held at Quit is kept as a draft (never pasted), the
                // agent exits within the ~2 s bound, and the draft survives the restart.
                let target = crate::perf::build_target_app(&root)?;
                let log = dir.join("target.jsonl");
                crate::perf::launch_target(&target, &log)?;
                std::thread::sleep(Duration::from_millis(800));
                s.edge("down")?;
                s.hud("listening")?;
                let player = play(&hello)?;
                ensure!(
                    player.wait_with_output()?.status.success(),
                    "fixture playback failed"
                );
                std::thread::sleep(Duration::from_millis(300));
                let t0 = Instant::now();
                s.edge("quit")?;
                let t = s.take()?;
                let mut exited = None;
                while t0.elapsed() < Duration::from_secs(5) {
                    let alive = Command::new("pgrep")
                        .args(["-f", "Parliq Dev.app/Contents/MacOS/parliq"])
                        .output()
                        .is_ok_and(|o| o.status.success());
                    if !alive {
                        exited = Some(t0.elapsed());
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                checks.push(check(
                    "held_take_kept_as_draft",
                    t["outcome"] == "draft"
                        && words(t["text"].as_str().unwrap_or_default()) == ["hello", "world"],
                    format!("{} {:?}", t["outcome"], t["text"]),
                ));
                checks.push(check(
                    "exited_within_bound",
                    exited.is_some_and(|d| d < Duration::from_millis(2_500)),
                    format!("{exited:?} after quit"),
                ));
                let before = crate::perf::read_target(&log).0.len();
                checks.push(check(
                    "nothing_pasted_at_quit",
                    before == 0,
                    format!("{before} target changes"),
                ));
                launch(&app)?;
                s = Session::connect(&dir.join("events-after-restart.jsonl"))?;
                let rec = s.until("recovery result", |v| v.get("recovered").is_some())?;
                checks.push(check(
                    "nothing_left_to_recover",
                    rec["recovered"]["drafts"] == 0,
                    rec["recovered"].to_string(),
                ));
                crate::perf::focus_target(&target);
                s.edge("paste_last")?;
                let p = s.until("paste last result", |v| v.get("paste_last").is_some())?;
                std::thread::sleep(Duration::from_millis(800));
                let (changes, _) = crate::perf::read_target(&log);
                let pasted: Vec<&str> = changes.iter().map(|c| c.inserted.as_str()).collect();
                checks.push(check(
                    "draft_pasted_after_restart",
                    p["paste_last"]["outcome"] == "inserted"
                        && pasted.iter().any(|x| words(x) == ["hello", "world"]),
                    format!("{} {pasted:?}", p["paste_last"]),
                ));
                takes.push(t);
                crate::perf::quit_target();
            }
            "cancel" => {
                // 13 §2.5: Esc on an accepted take shows `cancelled` (2 s) and pastes nothing;
                // with ⌃⌥Z recovery available (M6b) the line reads `cancelled · ⌃⌥Z recover`.
                let done = cancelled_take(&mut s, &hello)?;
                checks.push(check(
                    "status_cancelled",
                    done["status"] == "cancelled" || done["status"] == "cancelled · ⌃⌥Z recover",
                    done["status"].to_string(),
                ));
                let shown_at = done["t_ns"].as_u64().unwrap_or(0);
                let hidden_at = s
                    .events
                    .iter()
                    .rev()
                    .find(|e| e["hud"] == "hidden")
                    .and_then(|e| e["t_ns"].as_u64())
                    .unwrap_or(0);
                let held_ms = hidden_at.saturating_sub(shown_at) as f64 / 1e6;
                checks.push(check(
                    "cancel_line_held_2s",
                    (1_900.0..=2_400.0).contains(&held_ms),
                    format!("{held_ms:.0} ms"),
                ));
                // Nothing was delivered: no take report reached the control socket.
                std::thread::sleep(Duration::from_millis(500));
                let took = s.events.iter().any(|e| e.get("take").is_some());
                checks.push(check(
                    "no_take_delivered",
                    !took,
                    format!("take event: {took}"),
                ));
            }
            "warming-model" => {
                // 13 edge states: a take while the model loads shows `processing` with
                // "warming model", and is transcribed once the load finishes.
                let t = held_take(&mut s, &hello, true, 0)?;
                let warm_status: Vec<&str> = s
                    .events
                    .iter()
                    .filter(|e| e["hud"] == "processing")
                    .filter_map(|e| e["status"].as_str())
                    .collect();
                checks.push(check(
                    "warming_model_shown",
                    warm_status.contains(&"warming model"),
                    format!("{warm_status:?}"),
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
            "retention" => {
                // M4 retention (02b rules 3–5): the startup pass after recovery unlinks aged
                // audio and keeps its text; a pinned take and a fresh one keep their audio.
                // Age is simulated: with the agent stopped, two takes' `accepted_at_ms` move
                // back 31 days in the run's own DB and one of them is pinned.
                let since = unix_ms();
                for _ in 0..3 {
                    takes.push(held_take(&mut s, &hello, true, 0)?);
                }
                // Seals and History writes land after delivery; then the drained Quit.
                std::thread::sleep(Duration::from_secs(2));
                s.edge("quit")?;
                wait_agent_exit(Duration::from_secs(5));
                let data = dir.join("history");
                let [aged, pinned, fresh] = retention_seed(&data.join("parliq.db"), since)?;
                let log_from = agent_log().len();
                launch(&app)?;
                s = Session::connect(&dir.join("events-after-restart.jsonl"))?;
                let f = retention_wait(&data, &[&aged, &pinned, &fresh], Duration::from_secs(60))?;
                let facts = |id: &str| f.iter().find(|t| t.id == id).cloned().unwrap_or_default();
                let (a, p, n) = (facts(&aged), facts(&pinned), facts(&fresh));
                checks.push(check(
                    "aged_audio_unlinked",
                    !a.dir && a.audio == "gone" && a.purge == ["audio:unlinked"],
                    format!("{a:?}"),
                ));
                checks.push(check(
                    "aged_text_kept",
                    a.versions >= 1 && words(&a.text) == ["hello", "world"],
                    format!("{a:?}"),
                ));
                checks.push(check(
                    "pinned_audio_kept",
                    p.dir && p.audio == "sealed" && p.pinned && p.purge.is_empty(),
                    format!("{p:?}"),
                ));
                checks.push(check(
                    "fresh_audio_kept",
                    n.dir && n.audio == "sealed" && n.purge.is_empty(),
                    format!("{n:?}"),
                ));
                let log = agent_log();
                let passes: Vec<&str> = log[log_from.min(log.len())..]
                    .lines()
                    .filter(|l| l.contains("retention pass"))
                    .collect();
                checks.push(check(
                    "startup_pass_logged",
                    passes.iter().any(|l| l.contains("audio_expired=1")),
                    passes.join(" | "),
                ));
                std::fs::write(
                    dir.join("retention.json"),
                    serde_json::to_string_pretty(&json!({
                        "aged": format!("{a:?}"), "pinned": format!("{p:?}"),
                        "fresh": format!("{n:?}"), "log": passes,
                    }))?,
                )?;
            }
            "studio-history" => {
                // M4: a real take, then Studio opened from the agent (the menu's action, via
                // the harness) shows it in History, and quits when its window closes while
                // the agent keeps running. Frames from run.mp4 show the list and detail.
                let t = held_take(&mut s, &hello, true, 0)?;
                checks.push(check(
                    "take_text",
                    words(t["text"].as_str().unwrap_or_default()) == ["hello", "world"],
                    format!("{:?}", t["text"]),
                ));
                takes.push(t);
                close_textedit();
                let log_from = crate::studio::log_len();
                s.studio_open()?;
                let running = crate::studio::wait_running(Duration::from_secs(15));
                checks.push(check(
                    "studio_launched",
                    running.is_some(),
                    format!("{running:?}"),
                ));
                // First frame and the History query, then hold still for the recording.
                std::thread::sleep(Duration::from_secs(5));
                let shot = dir.join("studio.png");
                let _ = Command::new("screencapture")
                    .args(["-x", "-C"])
                    .arg(&shot)
                    .status();
                let log = crate::studio::log_since(log_from);
                let rows = log
                    .lines()
                    .filter(|l| l.contains("history loaded"))
                    .filter_map(|l| {
                        l.split("rows=")
                            .nth(1)?
                            .split_whitespace()
                            .next()?
                            .parse::<u64>()
                            .ok()
                    })
                    .next_back();
                checks.push(check(
                    "history_lists_takes",
                    rows.is_some_and(|n| n >= 1),
                    format!("rows={rows:?}"),
                ));
                let detail = log.lines().find(|l| l.contains("take detail loaded"));
                checks.push(check(
                    "detail_shows_outcome",
                    detail.is_some_and(|l| l.contains("pasted ✓") && l.contains("words=2")),
                    detail.unwrap_or("no detail line").trim().to_owned(),
                ));
                let how = crate::studio::close();
                let gone = crate::studio::wait_gone(Duration::from_secs(5));
                checks.push(check(
                    "studio_exits_on_close",
                    gone.is_some(),
                    format!("{how}: {gone:?}"),
                ));
                let agent_alive = Command::new("pgrep")
                    .args(["-f", "Parliq Dev.app/Contents/MacOS/parliq"])
                    .output()
                    .is_ok_and(|o| o.status.success());
                checks.push(check("agent_keeps_running", agent_alive, ""));
            }
            other => bail!("unknown scenario {other:?} ({SCENARIOS})"),
        }
        std::thread::sleep(Duration::from_millis(800));
        let board = clipboard();
        match &expected_board {
            None => checks.push(check(
                "clipboard_unchanged",
                board == sentinel,
                format!("{board:?}"),
            )),
            Some(applied) => checks.push(check(
                "clipboard_holds_expected",
                !applied.is_empty() && board == *applied,
                format!("{board:?} vs {applied:?}"),
            )),
        }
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
    // recover-after-kill never finishes its take in one agent; it checks its own states.
    if result.is_ok()
        && ![
            "recover-after-kill",
            "quit-drain",
            "retention",
            "editor-recover",
            // Studio and the agent's permissions only: no take.
            "stale-grant",
        ]
        .contains(&scenario)
    {
        checks.push(check("hud_order", ordered, last.join(" → ")));
        // ADR-054: every finished take writes one timing line after delivery, marked not
        // physical (harness edges) and without the take's text.
        let lines = timing_lines();
        let new = lines.get(timing_before..).unwrap_or_default();
        let finished = takes.iter().filter(|t| t["key_up_ns"].is_u64()).count();
        let texts: Vec<&str> = takes.iter().filter_map(|t| t["text"].as_str()).collect();
        let clean = new.iter().all(|l| {
            let raw = l.to_string();
            l["edges"] == "not_physical" && texts.iter().all(|t| t.is_empty() || !raw.contains(t))
        });
        checks.push(check(
            "timing_lines",
            new.len() == finished && clean,
            format!(
                "{} new lines for {finished} takes, not physical and text-free: {clean}",
                new.len()
            ),
        ));
    }
    match stop_recording(rec, &mp4) {
        Ok(detail) => checks.push(check("recording_valid", true, detail)),
        Err(e) => checks.push(check("recording_valid", false, format!("{e:#}"))),
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    // review 2026-11-28 C9: stop_recording fails when the recorder exits non-zero or leaves
    // no valid MP4 (instead of ignoring exit status).
    #[test]
    fn stop_recording_fails_on_nonzero_exit_or_missing_mp4() {
        let dir = std::env::temp_dir().join(format!(
            "parliq-e2e-rec-test-{}",
            parliq_core::RequestId::new()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mp4 = dir.join("run.mp4");
        let child = Command::new("false").stdin(Stdio::piped()).spawn().unwrap();
        let err = stop_recording(child, &mp4).unwrap_err();
        assert!(
            format!("{err:#}").contains("exited with"),
            "unexpected error: {err:#}"
        );

        let ok_child = Command::new("true").stdin(Stdio::piped()).spawn().unwrap();
        let err = stop_recording(ok_child, &mp4).unwrap_err();
        assert!(
            format!("{err:#}").contains("recording missing"),
            "unexpected error: {err:#}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
