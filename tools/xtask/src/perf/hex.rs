//! `perf compare-hex`: same-Mac comparison with Hex (M6a; method in 10 §5, ADR).
//!
//! Both apps run on the same Mac, one at a time, in alternating blocks (Parliq, Hex,
//! Parliq, Hex: 10 §3.2 paired-run discipline). Each block launches the app through
//! LaunchServices, lets it settle, samples it idle, runs one unmeasured warm-up take and
//! `--takes` measured takes of `fixtures/e2e/hello.wav` played into BlackHole (the default
//! input of both) with the instrumented target app frontmost, then samples it idle again.
//!
//! - **Release → text observed:** xtask stamps the Mach host clock just before it sends
//!   the release (Parliq: the harness `up` edge; Hex: `POST /control` `dictation stop`,
//!   what `hex dictation stop` sends), and the target app stamps the change that inserted
//!   the take's words on the same clock. The same command-to-pixel path for both apps;
//!   neither app's own timing is used.
//! - **Footprint:** `proc_pid_rusage` `phys_footprint` of each app's single process
//!   (Hex runs inference in-process, Parliq's agent likewise), CPU and wakeups per window.
//!
//! Hex is built from the pinned rev (AGENTS.md · References) as its test build (`Hex
//! Test.app`, ad-hoc signed, updates compiled out) in `~/Code/t/hex`, never installed, with
//! its data in `~/Code/t/hex/data`: settings as shipped except the hotkey (F19, so it can't
//! collide with Parliq's Right Option), sounds off and onboarding marked done, and its
//! default English model (Parakeet Unified 0.6B Q8_0) fetched from the pinned URL with its
//! SHA-256 checked. Hex needs Accessibility and Microphone granted to `Hex Test.app` before
//! it accepts a dictation (`--setup` opens its setup window for the owner to grant them).

use super::*;
use std::io::{Read as _, Write as _};

pub(crate) const HEX_REV: &str = "4c07a743dabbf999fad02ff882b428378067753e";
const HEX_REPO: &str = "https://github.com/anomalyco/hex.git";
const HEX_APP: &str = "target/app/Hex Test.app";
const HEX_PATTERN: &str = "Hex Test.app/Contents/MacOS/hex";

/// (file, Hugging Face repository, revision, bytes, SHA-256): Hex's own pins
/// (`src/transcription/artifacts.rs`, `models.rs` at [`HEX_REV`]).
const HEX_MODELS: [(&str, &str, &str, u64, &str); 2] = [
    (
        "parakeet-unified-en-0.6b-Q8_0.gguf",
        "handy-computer/parakeet-unified-en-0.6b-gguf",
        "7e948f21b7bdbac698d3318db9d350f1096f3b6c",
        731_357_568,
        "4b50b6dd862bf6e346929aaf4f5eaacec003bfa3f56462d6c874b41ef2f38795",
    ),
    (
        "silero-vad-v6.2-F32.gguf",
        "handy-computer/silero-vad-v6.2-gguf",
        "a9b2d61c20ae4ddf3644edb34969e8185a485448",
        1_241_056,
        "0d871a800c420fdd5d1b17a3aea4296d1c39608f0ff4a9295eb76457eb1c88e6",
    ),
];

/// A claim needs every block to agree and the medians to differ by at least this much.
const CLAIM_MARGIN: f64 = 0.05;

struct HexOpts {
    takes: usize,
    blocks: usize,
    idle_secs: u64,
    hex_dir: PathBuf,
    setup: bool,
}

fn hex_opts(o: &PerfOpts) -> HexOpts {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    HexOpts {
        takes: if o.takes_given { o.takes } else { 10 },
        blocks: o.blocks,
        idle_secs: o.idle_secs,
        hex_dir: o.hex_dir.clone().unwrap_or_else(|| home.join("Code/t/hex")),
        setup: o.setup,
    }
}

// ---------------------------------------------------------------------------------------
// Clock

#[cfg(target_os = "macos")]
fn mach_now_ns() -> u64 {
    #[repr(C)]
    #[derive(Default)]
    struct Timebase {
        numer: u32,
        denom: u32,
    }
    unsafe extern "C" {
        fn mach_absolute_time() -> u64;
        fn mach_timebase_info(info: *mut Timebase) -> i32;
    }
    let mut tb = Timebase::default();
    // SAFETY: a writable struct of the right layout; both calls have no other effects.
    let (t, rc) = unsafe { (mach_absolute_time(), mach_timebase_info(&raw mut tb)) };
    if rc != 0 || tb.denom == 0 {
        return 0;
    }
    (u128::from(t) * u128::from(tb.numer) / u128::from(tb.denom)) as u64
}

#[cfg(not(target_os = "macos"))]
fn mach_now_ns() -> u64 {
    0
}

// ---------------------------------------------------------------------------------------
// Hex: build, data, models, local API

fn sha256(path: &Path) -> Result<String> {
    let out = output(&mut cmd("shasum", &["-a", "256", &path.to_string_lossy()]))?;
    Ok(out.split_whitespace().next().unwrap_or_default().to_owned())
}

/// Builds `Hex Test.app` at [`HEX_REV`] unless it's already built from it.
fn ensure_hex(dir: &Path) -> Result<PathBuf> {
    let app = dir.join(HEX_APP);
    let rev =
        |d: &Path| output(cmd("git", &["rev-parse", "HEAD"]).current_dir(d)).unwrap_or_default();
    if !dir.join(".git").exists() {
        run(&mut cmd(
            "git",
            &["clone", "--quiet", HEX_REPO, &dir.to_string_lossy()],
        ))?;
    }
    if rev(dir) != HEX_REV {
        run(cmd("git", &["fetch", "--quiet", "origin"]).current_dir(dir))?;
        run(cmd("git", &["checkout", "--quiet", HEX_REV]).current_dir(dir))?;
        let _ = std::fs::remove_dir_all(&app);
    }
    if !app.exists() {
        // Hex's own build script; HEX_TEST_BUILD gives the ad-hoc signed test bundle.
        run(cmd("/bin/bash", &["scripts/build-app.sh"])
            .current_dir(dir)
            .env("HEX_TEST_BUILD", "1"))?;
    }
    ensure!(app.exists(), "Hex build produced no {}", app.display());
    Ok(app)
}

/// Settings as shipped, except what a harness run on this Mac needs (module docs).
fn seed_hex_data(data: &Path) -> Result<()> {
    std::fs::create_dir_all(data.join("models"))?;
    std::fs::write(data.join("onboarding-complete"), "")?;
    let settings = json!({
        "enable_on_launch": true,
        "migrations": ["scrawl-capture-settings", "scrawl-routing-settings", "anomaly-hex-identity"],
        "dictation_hotkey": { "keys": [{ "code": 80, "label": "F19" }] },
        "paste_last_hotkey": null,
        "sound_effects": false,
        "show_dock_icon": false,
        "transcription": { "model": "parakeet_unified_en", "language": "en" },
    });
    std::fs::write(
        data.join("settings.json"),
        serde_json::to_string_pretty(&settings)?,
    )?;
    for (file, repo, rev, bytes, sum) in HEX_MODELS {
        let path = data.join("models").join(file);
        if path.metadata().is_ok_and(|m| m.len() == bytes) && sha256(&path)? == sum {
            continue;
        }
        let url = format!("https://huggingface.co/{repo}/resolve/{rev}/{file}");
        let part = path.with_extension("part");
        println!(
            "fetching Hex's {file} ({} MB) from its pinned URL",
            bytes / 1_000_000
        );
        run(&mut cmd(
            "curl",
            &["-fL", "--retry", "3", "-o", &part.to_string_lossy(), &url],
        ))?;
        let got = sha256(&part)?;
        if got != sum {
            let _ = std::fs::remove_file(&part);
            bail!("{file}: SHA-256 {got}, Hex pins {sum}");
        }
        std::fs::rename(&part, &path)?;
    }
    Ok(())
}

fn quit_hex() {
    let _ = cmd("pkill", &["-f", HEX_PATTERN]).status();
    std::thread::sleep(Duration::from_millis(800));
}

struct HexApi {
    port: u16,
    token: String,
    pid: i32,
}

/// Launches `Hex Test.app` through LaunchServices with its data in `data` and waits for its
/// local API (`<data>/local-api.json`).
fn launch_hex(app: &Path, data: &Path, hidden: bool) -> Result<HexApi> {
    quit_hex();
    let discovery = data.join("local-api.json");
    let _ = std::fs::remove_file(&discovery);
    let env = format!("HEX_APPLICATION_SUPPORT_DIR={}", data.display());
    let app_s = app.to_string_lossy();
    let mut args = vec![
        "-n",
        "--env",
        &env,
        "--env",
        "HEX_DISABLE_UPDATES=1",
        &*app_s,
        "--args",
        "app",
    ];
    if hidden {
        args.push("--hidden");
    }
    run(&mut cmd("open", &args))?;
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if let Ok(v) = std::fs::read_to_string(&discovery)
            .map_err(anyhow::Error::from)
            .and_then(|s| Ok(serde_json::from_str::<Value>(&s)?))
            && let (Some(port), Some(token), Some(pid)) =
                (v["port"].as_u64(), v["token"].as_str(), v["pid"].as_i64())
        {
            return Ok(HexApi {
                port: port as u16,
                token: token.to_owned(),
                pid: pid as i32,
            });
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    bail!("Hex wrote no {} within 30 s", discovery.display())
}

/// Splits an HTTP/1.1 response into its JSON body (plain or chunked).
fn http_body(raw: &[u8]) -> Result<Value> {
    let text = String::from_utf8_lossy(raw);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .context("HTTP response without headers")?;
    let status = head.split_whitespace().nth(1).unwrap_or("?");
    let body = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        let mut out = String::new();
        let mut rest = body;
        while let Some((size, after)) = rest.split_once("\r\n") {
            let n = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
            if n == 0 || after.len() < n {
                break;
            }
            out.push_str(&after[..n]);
            rest = after[n..].trim_start_matches("\r\n");
        }
        out
    } else {
        body.to_owned()
    };
    serde_json::from_str(&body).with_context(|| format!("HTTP {status}: {body}"))
}

impl HexApi {
    /// `POST /control`, as the `hex` CLI sends it (Hex docs/cli.md).
    fn control(&self, command: Value) -> Result<Value> {
        let mut body = command;
        body["version"] = json!(4);
        let body = body.to_string();
        let mut s = std::net::TcpStream::connect(("127.0.0.1", self.port))?;
        s.set_read_timeout(Some(Duration::from_secs(30)))?;
        write!(
            s,
            "POST /control HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.token,
            body.len()
        )?;
        let mut raw = Vec::new();
        s.read_to_end(&mut raw)?;
        http_body(&raw)
    }

    fn status(&self) -> Result<Value> {
        self.control(json!({ "command": "status" }))
    }
}

/// Waits until Hex reports its model loaded and its permissions ready.
/// A model file placed by hand is installed but not verified: Hex checks it against its
/// pin and writes its receipt on `model use` (its "Enable" path), once.
fn hex_ready(api: &HexApi, bound: Duration) -> Result<Value> {
    let deadline = Instant::now() + bound;
    let mut asked = false;
    loop {
        let st = api.status().unwrap_or(Value::Null);
        if !asked
            && st["model"]["installed"] == true
            && st["permissions"]["transcription_model"] == false
            && st["model"]["preparing"].is_null()
        {
            asked = true;
            let reply =
                api.control(json!({ "command": "model-use", "model": "parakeet_unified_en" }))?;
            println!("Hex verifies its model: {reply}");
        }
        let ready = st["permissions"]["ready"] == true && st["model"]["preparing"].is_null();
        if ready || Instant::now() >= deadline {
            return Ok(st);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

// ---------------------------------------------------------------------------------------
// Blocks

#[derive(Clone, Copy, PartialEq, Debug)]
enum App {
    Parliq,
    Hex,
}

impl App {
    fn name(self) -> &'static str {
        match self {
            App::Parliq => "parliq",
            App::Hex => "hex",
        }
    }
}

/// The first change at or after `t_ns` whose inserted words are "hello world", waiting up
/// to 5 s for it.
fn wait_observed(target: &Path, t_ns: u64) -> Option<(u64, String)> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let (changes, _) = read_target(target);
        if let Some(c) = changes
            .iter()
            .find(|c| c.t_ns >= t_ns && crate::e2e::words(&c.inserted) == ["hello", "world"])
        {
            return Some((c.t_ns, c.inserted.clone()));
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Appended lines of Hex's `live.ndjson` since `from` bytes.
fn log_since(path: &Path, from: u64) -> String {
    let mut s = String::new();
    if let Ok(mut f) = std::fs::File::open(path) {
        use std::io::Seek as _;
        let _ = f.seek(std::io::SeekFrom::Start(from));
        let _ = f.read_to_string(&mut s);
    }
    s
}

struct Driver<'a> {
    app: App,
    parliq: Option<Session>,
    hex: Option<HexApi>,
    hex_log: PathBuf,
    target: &'a Path,
    wav: &'a Path,
}

impl Driver<'_> {
    /// One take: start, wait until the app records, play the fixture, 300 ms of silence,
    /// stamp, release, then wait for the text in the target.
    fn take(&mut self) -> Result<Value> {
        let mut listening = "listening";
        match self.app {
            App::Parliq => {
                let s = self.parliq.as_mut().context("no Parliq session")?;
                s.edge("down")?;
                s.hud("listening")?;
            }
            App::Hex => {
                let api = self.hex.as_ref().context("no Hex API")?;
                let from = std::fs::metadata(&self.hex_log).map_or(0, |m| m.len());
                let reply = api.control(json!({ "command": "dictation", "action": "start" }))?;
                ensure!(reply["status"] != "error", "Hex refused to start: {reply}");
                // Hex logs the `Started` phase once it records (its mic is open while idle).
                let deadline = Instant::now() + Duration::from_secs(2);
                loop {
                    if log_since(&self.hex_log, from)
                        .to_ascii_lowercase()
                        .contains("started")
                    {
                        break;
                    }
                    if Instant::now() >= deadline {
                        listening = "no Started line within 2 s";
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
        let status = crate::e2e::play(self.wav)?.wait_with_output()?.status;
        ensure!(status.success(), "fixture playback failed");
        std::thread::sleep(Duration::from_millis(300));
        let t_release = mach_now_ns();
        let mut outcome = Value::Null;
        match self.app {
            App::Parliq => {
                let s = self.parliq.as_mut().context("no Parliq session")?;
                s.edge("up")?;
                let seen = wait_observed(self.target, t_release);
                let t = s.take()?;
                s.hud("hidden")?;
                outcome = t["outcome"].clone();
                return Ok(take_row(t_release, seen, outcome, listening));
            }
            App::Hex => {
                let api = self.hex.as_ref().context("no Hex API")?;
                let reply = api.control(json!({ "command": "dictation", "action": "stop" }))?;
                if reply["status"] == "error" {
                    outcome = reply;
                }
            }
        }
        let seen = wait_observed(self.target, t_release);
        // Hex restores the clipboard and settles after the paste.
        std::thread::sleep(Duration::from_millis(1000));
        Ok(take_row(t_release, seen, outcome, listening))
    }
}

fn take_row(t_release: u64, seen: Option<(u64, String)>, outcome: Value, listening: &str) -> Value {
    json!({
        "release_to_text_observed_ms": seen.as_ref().map(|(t, _)| round3((*t as f64 - t_release as f64) / 1e6)),
        "inserted": seen.map(|(_, s)| s),
        "outcome": outcome,
        "recording_signal": listening,
    })
}

struct BlockCtx<'a> {
    parliq_app: &'a Path,
    hex_app: &'a Path,
    hex_data: &'a Path,
    target_app: &'a Path,
    target_log: &'a Path,
    wav: &'a Path,
    dir: &'a Path,
}

fn block(app: App, index: usize, o: &HexOpts, c: &BlockCtx) -> Result<Value> {
    println!("\n--- compare-hex block {index}: {} ---", app.name());
    quit_agent();
    quit_hex();
    let idle = Duration::from_secs(o.idle_secs);
    let mut d = Driver {
        app,
        parliq: None,
        hex: None,
        hex_log: c.hex_data.join("logs/live.ndjson"),
        target: c.target_log,
        wav: c.wav,
    };
    let pid = match app {
        App::Parliq => {
            crate::e2e::use_run_history(&c.dir.join(format!("history-{index}")));
            launch_with(c.parliq_app, &[])?;
            d.parliq = Some(Session::connect(
                &c.dir.join(format!("events-{index}.jsonl")),
            )?);
            agent_pid()?
        }
        App::Hex => {
            let api = launch_hex(c.hex_app, c.hex_data, true)?;
            let st = hex_ready(&api, Duration::from_secs(60))?;
            ensure!(
                st["permissions"]["ready"] == true,
                "Hex isn't ready to dictate: permissions {}",
                st["permissions"]
            );
            let pid = api.pid;
            d.hex = Some(api);
            pid
        }
    };
    launch_target(c.target_app, c.target_log)?;
    // Launch work settles before anything is measured.
    std::thread::sleep(Duration::from_secs(10));
    let a = sample(pid);
    std::thread::sleep(idle);
    let idle_launch = window(
        "idle_at_launch",
        &a,
        &sample_end(pid),
        "launched, settled 10 s, no take yet",
    );
    focus_target(c.target_app);
    let warmup = d.take()?;
    let a = sample(pid);
    let mut takes = Vec::new();
    for _ in 0..o.takes {
        takes.push(d.take()?);
        std::thread::sleep(Duration::from_millis(1500));
    }
    let active = window(
        "takes",
        &a,
        &sample_end(pid),
        "measured takes incl. playback and gaps",
    );
    // Past Parliq's ANE-share eviction (5–10 s, ADR-047), like the Warm row.
    std::thread::sleep(Duration::from_secs(12));
    let a = sample(pid);
    std::thread::sleep(idle);
    let idle_after = window(
        "idle_after_takes",
        &a,
        &sample_end(pid),
        "12 s after the last take",
    );
    let hex_status = d.hex.as_ref().and_then(|api| api.status().ok());
    if let Some(api) = &d.hex {
        let _ = api.control(json!({ "command": "quit", "force": true }));
    }
    quit_agent();
    quit_hex();
    quit_target();
    Ok(json!({
        "app": app.name(),
        "block": index,
        "windows": [idle_launch, active, idle_after],
        "warmup": warmup,
        "takes": takes,
        "hex_model": hex_status.as_ref().map(|s| s["model"].clone()),
        "hex_memory_footprint_bytes_self_reported": hex_status.as_ref().map(|s| s["memory_footprint_bytes"].clone()),
    }))
}

// ---------------------------------------------------------------------------------------
// Analysis

fn block_values(blocks: &[Value], app: &str, f: impl Fn(&Value) -> Option<f64>) -> Vec<f64> {
    blocks
        .iter()
        .filter(|b| b["app"] == app)
        .filter_map(f)
        .collect()
}

fn win_field(b: &Value, window: &str, field: &str) -> Option<f64> {
    b["windows"]
        .as_array()?
        .iter()
        .find(|w| w["window"] == window)?[field]
        .as_f64()
}

fn median(v: &[f64]) -> Option<f64> {
    let mut v = v.to_vec();
    v.sort_by(f64::total_cmp);
    (!v.is_empty()).then(|| nearest_rank(&v, 0.5))
}

/// "lighter"/"faster" (lower is better) only when every Parliq block beats every Hex block
/// and the medians differ by [`CLAIM_MARGIN`]; the same the other way round; else none.
pub(crate) fn claim(parliq: &[f64], hex: &[f64], word: &str) -> String {
    let (Some(pm), Some(hm)) = (median(parliq), median(hex)) else {
        return "not measured".into();
    };
    let p_max = parliq.iter().copied().fold(f64::MIN, f64::max);
    let p_min = parliq.iter().copied().fold(f64::MAX, f64::min);
    let h_max = hex.iter().copied().fold(f64::MIN, f64::max);
    let h_min = hex.iter().copied().fold(f64::MAX, f64::min);
    if p_max < h_min && pm <= hm * (1.0 - CLAIM_MARGIN) {
        format!("Parliq {word}")
    } else if h_max < p_min && hm <= pm * (1.0 - CLAIM_MARGIN) {
        format!("Hex {word}")
    } else {
        "no clear difference".into()
    }
}

fn analyze(blocks: &[Value]) -> Vec<Value> {
    let mut rows = Vec::new();
    // Latency: every measured take, plus each block's p50 for the claim.
    let lat = |app: &str| -> (Vec<f64>, Vec<f64>) {
        let mut all = Vec::new();
        let mut per_block = Vec::new();
        for b in blocks.iter().filter(|b| b["app"] == app) {
            let v: Vec<f64> = b["takes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t["release_to_text_observed_ms"].as_f64())
                .collect();
            per_block.extend(median(&v));
            all.extend(v);
        }
        (all, per_block)
    };
    let (pa, pb) = lat("parliq");
    let (ha, hb) = lat("hex");
    rows.push(json!({
        "metric": "release_to_text_observed_ms",
        "what": "Release → text observed in the target",
        "unit": "ms",
        "parliq": stats(&pa),
        "hex": stats(&ha),
        "parliq_block_p50": pb,
        "hex_block_p50": hb,
        "claim": claim(&pb, &hb, "faster"),
    }));
    for (window, field, what, unit, word) in [
        (
            "idle_at_launch",
            "phys_footprint_mib",
            "Idle after launch: phys_footprint",
            "MiB",
            "lighter",
        ),
        (
            "idle_at_launch",
            "cpu_pct_one_core",
            "Idle after launch: CPU",
            "% of one core",
            "lighter",
        ),
        (
            "idle_at_launch",
            "wakeups_per_s",
            "Idle after launch: wakeups",
            "/s",
            "lighter",
        ),
        (
            "takes",
            "lifetime_max_phys_footprint_mib",
            "Dictating: peak phys_footprint",
            "MiB",
            "lighter",
        ),
        (
            "takes",
            "cpu_pct_one_core",
            "Dictating: CPU (takes and gaps)",
            "% of one core",
            "lighter",
        ),
        (
            "idle_after_takes",
            "phys_footprint_mib",
            "Idle after takes: phys_footprint",
            "MiB",
            "lighter",
        ),
        (
            "idle_after_takes",
            "cpu_pct_one_core",
            "Idle after takes: CPU",
            "% of one core",
            "lighter",
        ),
        (
            "idle_after_takes",
            "wakeups_per_s",
            "Idle after takes: wakeups",
            "/s",
            "lighter",
        ),
    ] {
        let p = block_values(blocks, "parliq", |b| win_field(b, window, field));
        let h = block_values(blocks, "hex", |b| win_field(b, window, field));
        rows.push(json!({
            "metric": format!("{window}.{field}"),
            "what": what,
            "unit": unit,
            "parliq_blocks": p,
            "hex_blocks": h,
            "claim": claim(&p, &h, word),
        }));
    }
    rows
}

// ---------------------------------------------------------------------------------------
// Entry, Markdown, README

pub(super) fn compare(o: &PerfOpts) -> Result<()> {
    ensure!(
        cfg!(target_os = "macos"),
        "run on mini-m4 (or the MBP): `cargo xtask mini perf compare-hex`"
    );
    let h = hex_opts(o);
    let root = crate::root();
    ensure!(
        !(o.parliq_only && o.record),
        "--parliq-only checks the harness; it never records a comparison"
    );
    let hex_app = ensure_hex(&h.hex_dir)?;
    let hex_data = h.hex_dir.join("data");
    seed_hex_data(&hex_data)?;
    if h.setup {
        launch_hex(&hex_app, &hex_data, false)?;
        println!(
            "\nACTION NEEDED on {}: Hex's setup window is open. Grant Microphone with its \
             Allow button (then Allow in the macOS dialog) and \"Device Control and Data Access\" \
             (Accessibility: its Allow button, or System \
             Settings → Privacy & Security → Accessibility → + → {}). Don't use its reset or \
             login-item steps. Confirm with `cargo xtask mini perf compare-hex --check-hex`.",
            output(&mut cmd("hostname", &["-s"])).unwrap_or_default(),
            hex_app.display()
        );
        return Ok(());
    }
    if o.check_hex {
        let api = launch_hex(&hex_app, &hex_data, true)?;
        let st = hex_ready(&api, Duration::from_secs(60))?;
        let _ = api.control(json!({ "command": "quit", "force": true }));
        quit_hex();
        println!(
            "Hex permissions: {}; model: {}",
            st["permissions"], st["model"]
        );
        ensure!(
            st["permissions"]["ready"] == true,
            "Hex isn't ready to dictate"
        );
        return Ok(());
    }
    crate::e2e::route_input_to_blackhole()?;
    if !o.no_bundle {
        bundle(&BundleOpts {
            profile: Profile::Dev,
            install: true,
            harness: true,
            s8: false,
            release: true,
        })?;
    }
    let target_app = build_target_app(&root)?;
    let parliq_app = installed_path(Profile::Dev)?;
    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let dir = root.join(format!("results/perf/{ts}-compare-hex"));
    std::fs::create_dir_all(&dir)?;
    let host = host_stamp();
    let wav = root.join("fixtures/e2e/hello.wav");
    let ctx = BlockCtx {
        parliq_app: &parliq_app,
        hex_app: &hex_app,
        hex_data: &hex_data,
        target_app: &target_app,
        target_log: &dir.join("target.jsonl"),
        wav: &wav,
        dir: &dir,
    };
    let mut blocks = Vec::new();
    for i in 0..h.blocks {
        let apps: &[App] = if o.parliq_only {
            &[App::Parliq]
        } else {
            &[App::Parliq, App::Hex]
        };
        for &app in apps {
            let n = blocks.len();
            blocks.push(
                block(app, n, &h, &ctx).with_context(|| format!("block {i} {}", app.name()))?,
            );
            crate::sh::refresh_mini_lock();
        }
    }
    let rows = analyze(&blocks);
    let unobserved = blocks
        .iter()
        .flat_map(|b| b["takes"].as_array().cloned().unwrap_or_default())
        .filter(|t| t["release_to_text_observed_ms"].is_null())
        .count();
    let eligible = host["budget_baseline_host"] == true;
    let report = json!({
        "schema": "parliq.perf.compare-hex.v1",
        "scenario": "compare-hex",
        "label": format!(
            "{}: {}; both apps driven by their control channels (harness edges, not physical keys)",
            suite::machine(&host),
            if eligible { "the baseline Mac" } else { "preliminary, not the M1 Pro" }
        ),
        "commit": git_rev(),
        "started_unix": ts,
        "host": host,
        "hex": {
            "repo": HEX_REPO, "rev": HEX_REV, "app": hex_app,
            "build": "HEX_TEST_BUILD=1 scripts/build-app.sh (Hex Test.app, ad-hoc signed, updates compiled out)",
            "binary_sha256": sha256(&hex_app.join("Contents/MacOS/hex")).ok(),
            "model": HEX_MODELS[0].0,
            "settings": "as shipped, except hotkey F19, sounds off, onboarding done",
            "release": "POST /control {command: dictation, action: stop} (pastes)",
        },
        "parliq": {
            "app": parliq_app, "build": "dev bundle with dev-harness (xtask bundle --dev --harness)",
            "release": "harness socket edge `up`",
        },
        "method": "alternating blocks, one app at a time; release stamped by xtask on the Mach clock before the release command; text observed by the target app on the same clock; phys_footprint from proc_pid_rusage of each app's process",
        "config": { "takes_per_block": h.takes, "blocks_per_app": h.blocks, "idle_secs": h.idle_secs, "fixture": "fixtures/e2e/hello.wav", "input": "BlackHole 2ch (default input)" },
        "rows": rows,
        "blocks": blocks,
        "checks": [check("every_take_observed", unobserved == 0, format!("{unobserved} takes whose text never reached the target"))],
        "pass": unobserved == 0,
    });
    let md = markdown(&report);
    std::fs::write(
        dir.join("report.json"),
        serde_json::to_string_pretty(&report)?,
    )?;
    std::fs::write(dir.join("report.md"), &md)?;
    println!("{md}");
    println!("wrote {}", dir.join("report.json").display());
    if o.record {
        record(&report, &md, "compare-hex")?;
    }
    ensure!(
        report["pass"] == true,
        "compare-hex: {unobserved} takes not observed"
    );
    Ok(())
}

fn fmt(v: &Value) -> String {
    v.as_f64().map_or_else(|| "–".into(), |x| format!("{x:.1}"))
}

fn blocks_text(v: &Value) -> String {
    let vals: Vec<String> = v.as_array().into_iter().flatten().map(fmt).collect();
    if vals.is_empty() {
        "–".into()
    } else {
        vals.join(" · ")
    }
}

/// One row's two cells: `p50 / p95 (n)` for latency, per-block values for the rest.
fn cells(r: &Value) -> (String, String) {
    if r["parliq"].is_object() {
        let c = |s: &Value| {
            if s["n"].as_u64().unwrap_or(0) == 0 {
                "–".into()
            } else {
                format!(
                    "p50 {} / p95 {} (n {})",
                    fmt(&s["p50"]),
                    fmt(&s["p95"]),
                    s["n"]
                )
            }
        };
        (c(&r["parliq"]), c(&r["hex"]))
    } else {
        (
            blocks_text(&r["parliq_blocks"]),
            blocks_text(&r["hex_blocks"]),
        )
    }
}

fn markdown(r: &Value) -> String {
    let mut s = format!(
        "### `xtask perf compare-hex` · {} · Hex {}\n\n{}\n\n| Metric | Unit | Parliq | Hex | Claim |\n|---|---|---|---|---|\n",
        r["commit"].as_str().unwrap_or(""),
        &HEX_REV[..7],
        r["label"].as_str().unwrap_or("")
    );
    for row in r["rows"].as_array().into_iter().flatten() {
        let (p, h) = cells(row);
        s.push_str(&format!(
            "| {} | {} | {p} | {h} | {} |\n",
            row["what"].as_str().unwrap_or(""),
            row["unit"].as_str().unwrap_or(""),
            row["claim"].as_str().unwrap_or("")
        ));
    }
    s.push_str(&format!(
        "\nFootprint cells list each block's value in run order. A claim needs every block to agree and the medians to differ by at least {:.0}%.\n",
        CLAIM_MARGIN * 100.0
    ));
    s
}

/// The README's Hex section, from a committed `compare-hex` report (its own source).
pub(crate) fn readme_block(source: &str, r: &Value) -> String {
    if r["schema"] != "parliq.perf.compare-hex.v1" {
        return String::new();
    }
    let mut s = format!(
        "#### Same Mac, Hex at [`{}`](https://github.com/anomalyco/hex/tree/{}) · {} · commit `{}` · [report]({source})\n\n{}\n\n\
         | Metric | Parliq | Hex | Claim |\n|---|---|---|---|\n",
        &HEX_REV[..7],
        HEX_REV,
        suite::machine(&r["host"]),
        r["commit"].as_str().unwrap_or("?"),
        r["label"].as_str().unwrap_or(""),
    );
    for row in r["rows"].as_array().into_iter().flatten() {
        let (p, h) = cells(row);
        s.push_str(&format!(
            "| {} ({}) | {p} | {h} | {} |\n",
            row["what"].as_str().unwrap_or(""),
            row["unit"].as_str().unwrap_or(""),
            row["claim"].as_str().unwrap_or("")
        ));
    }
    s.push_str(&format!(
        "\nFootprint cells list each block's value. A claim needs every block to agree and the medians to differ by at least {:.0}%; otherwise the row says so.\n\n",
        CLAIM_MARGIN * 100.0
    ));
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects the M6a exit "'light' is claimed only where the numbers show it": one block
    // that disagrees, or a gap under the margin, means no claim.
    #[test]
    fn claims_need_every_block() {
        assert_eq!(
            claim(&[60.0, 62.0], &[800.0, 790.0], "lighter"),
            "Parliq lighter"
        );
        assert_eq!(
            claim(&[900.0, 880.0], &[800.0, 790.0], "lighter"),
            "Hex lighter"
        );
        assert_eq!(
            claim(&[60.0, 820.0], &[800.0, 790.0], "lighter"),
            "no clear difference"
        );
        assert_eq!(
            claim(&[98.0, 98.5], &[100.0, 101.0], "faster"),
            "no clear difference"
        );
        assert_eq!(claim(&[], &[1.0], "faster"), "not measured");
    }

    // Protects talking to Hex's local API: its replies may come chunked.
    #[test]
    fn http_bodies() {
        let plain =
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"status\":\"done\"}";
        assert_eq!(http_body(plain).unwrap()["status"], "done");
        let chunked =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n7\r\n{\"a\":1}\r\n0\r\n\r\n";
        assert_eq!(http_body(chunked).unwrap()["a"], 1);
    }
}
