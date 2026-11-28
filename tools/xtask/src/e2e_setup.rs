//! e2e `studio-settings` and `onboarding` (14 M4 "Settings, onboarding and permissions
//! checklist"; 13 §2.10, §3.3.4, §3.3.6). Both drive Studio through its harness script
//! (the same functions its controls call) and judge by the agent's take reports, both
//! processes' logs and the run's History.

use super::{Check, Session, check, held_take, open_textedit, words};
use crate::ipc::IpcClient;
use anyhow::Result;
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

/// The Studio log's `harness step` lines since `from`.
fn steps(from: u64) -> Vec<String> {
    crate::studio::log_since(from)
        .lines()
        .filter(|l| l.contains("harness step"))
        .map(|l| l.trim().to_owned())
        .collect()
}

/// Waits until Studio logged step `name` (done or timed out); true when it passed.
pub(super) fn wait_step(from: u64, name: &str, limit: Duration) -> bool {
    let needle = format!("step={name} ok=");
    let t0 = Instant::now();
    while t0.elapsed() < limit {
        if let Some(l) = steps(from).iter().find(|l| l.contains(&needle)) {
            return l.contains("ok=true");
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

pub(super) fn all_ok(checks: &mut Vec<Check>, from: u64, expected: usize) {
    let s = steps(from);
    checks.push(check(
        "every_script_step_ok",
        s.len() == expected && s.iter().all(|l| l.contains("ok=true")),
        s.join(" | "),
    ));
}

pub(super) fn screenshot(dir: &Path, name: &str) {
    let _ = std::process::Command::new("screencapture")
        .args(["-x", "-C"])
        .arg(dir.join(name))
        .status();
}

/// The agent's status over IPC: (residency, mic live).
fn status(ipc: &mut IpcClient) -> Result<(String, bool)> {
    match ipc.call(parliq_ipc::IpcRequest::GetStatus)? {
        parliq_ipc::IpcResponse::Status(s) => Ok((format!("{:?}", s.residency), s.mic_live)),
        other => anyhow::bail!("get_status: {other:?}"),
    }
}

/// The first part of `studio-settings` (M4 leftovers, 13 §3.3.4): with the warm window
/// off and the engine parked, the Settings pane's live meter opens the mic, shows the
/// fixture's level, and closes the mic with Studio, without starting the warm window,
/// the engine or a take; `[+ frontmost app]` adds TextEdit (the app behind Studio), then
/// the rule is removed again.
fn meter_and_frontmost(
    s: &mut Session,
    ipc: &mut IpcClient,
    dir: &Path,
    hello: &Path,
    checks: &mut Vec<Check>,
) -> Result<()> {
    ipc.set("audio.warm_window", Value::from("off"))?;
    std::thread::sleep(Duration::from_millis(800));
    let before = status(ipc)?;
    let steps = [
        "tab settings",
        "wait settings",
        "wait meter 800",
        "wait ms 1500",
        "add-frontmost",
        "wait app com.apple.TextEdit as_i_type",
        "wait ms 1500",
        "remove-app com.apple.TextEdit",
        "wait no-app com.apple.TextEdit",
        "wait ms 800",
        "close",
    ];
    let script = dir.join("studio-script-meter.json");
    std::fs::write(&script, serde_json::to_string_pretty(&json!(steps))?)?;
    let (from, agent_from) = (crate::studio::log_len(), super::agent_log().len());
    let takes_before = s.events.iter().filter(|e| e.get("take").is_some()).count();
    s.studio_open_with(&[
        "--tab".into(),
        "settings".into(),
        "--harness-script".into(),
        script.to_string_lossy().into_owned(),
    ])?;
    let running = crate::studio::wait_running(Duration::from_secs(15));
    checks.push(check(
        "meter_studio_launched",
        running.is_some(),
        format!("{running:?}"),
    ));
    // The fixture plays into BlackHole (the input) while the meter runs.
    let t0 = Instant::now();
    let mut during = None;
    while t0.elapsed() < Duration::from_secs(40) {
        let player = super::play(hello)?;
        std::thread::sleep(Duration::from_millis(700));
        if during.is_none() {
            during = Some(status(ipc)?);
        }
        let _ = player.wait_with_output();
        if steps_has(from, "wait meter 800") {
            break;
        }
    }
    let shown = wait_step(from, "wait meter 800", Duration::from_secs(5));
    checks.push(check("meter_shows_level", shown, ""));
    let player = super::play(hello)?;
    std::thread::sleep(Duration::from_millis(500));
    screenshot(dir, "studio-meter.png");
    let _ = player.wait_with_output();
    let added = wait_step(
        from,
        "wait app com.apple.TextEdit as_i_type",
        Duration::from_secs(30),
    );
    checks.push(check("frontmost_app_added", added, ""));
    screenshot(dir, "studio-frontmost.png");
    let gone = crate::studio::wait_gone(Duration::from_secs(30));
    checks.push(check(
        "meter_studio_closes",
        gone.is_some(),
        format!("{gone:?}"),
    ));
    std::thread::sleep(Duration::from_millis(1500));
    let after = status(ipc)?;
    let s_steps = steps_list(from);
    checks.push(check(
        "meter_script_steps_ok",
        s_steps.len() == steps.len() && s_steps.iter().all(|l| l.contains("ok=true")),
        s_steps.join(" | "),
    ));
    checks.push(check(
        "meter_opens_mic_only_while_shown",
        !before.1 && during.as_ref().is_some_and(|d| d.1) && !after.1,
        format!(
            "mic live before {} · during {:?} · after {}",
            before.1,
            during.map(|d| d.1),
            after.1
        ),
    ));
    checks.push(check(
        "meter_leaves_engine_alone",
        before.0 == after.0
            && s.events.iter().filter(|e| e.get("take").is_some()).count() == takes_before,
        format!("residency {} → {}", before.0, after.0),
    ));
    let alog = super::agent_log();
    let alog = &alog[agent_from.min(alog.len())..];
    std::fs::write(dir.join("agent-meter.log"), alog)?;
    let stopped = alog
        .lines()
        .find(|l| l.contains("mic test stopped"))
        .unwrap_or("");
    checks.push(check(
        "agent_meter_started_and_stopped",
        alog.contains("mic test started")
            && alog.contains("mic meter on")
            && alog.contains("mic meter off")
            && !stopped.contains("reports=0"),
        stopped.trim().to_owned(),
    ));
    checks.push(check(
        "frontmost_is_textedit",
        alog.contains("frontmost app for Studio bundle=com.apple.TextEdit"),
        "",
    ));
    let log = crate::studio::log_since(from);
    std::fs::write(dir.join("studio-meter.log"), &log)?;
    Ok(())
}

fn steps_list(from: u64) -> Vec<String> {
    steps(from)
}

fn steps_has(from: u64, name: &str) -> bool {
    let needle = format!("step={name} ok=");
    steps(from).iter().any(|l| l.contains(&needle))
}

/// `studio-settings`: first the live meter and `[+ frontmost app]` (above); then a take
/// into TextEdit is Light (fillers go); Studio's Settings tab then shows a validation
/// error for a bad bundle ID, a compare-and-set conflict for a stale write, saves
/// `com.apple.TextEdit → verbatim`, and follows a change made by another client (live
/// invalidation). The next take keeps the fillers: the agent applied Studio's write
/// without a restart.
#[allow(clippy::too_many_arguments)]
pub(super) fn studio_settings(
    s: &mut Session,
    ipc: &mut IpcClient,
    dir: &Path,
    fillers: &Path,
    hello: &Path,
    checks: &mut Vec<Check>,
    takes: &mut Vec<Value>,
) -> Result<()> {
    meter_and_frontmost(s, ipc, dir, hello, checks)?;
    let light = held_take(s, fillers, true, 0)?;
    let text = light["text"].as_str().unwrap_or_default().to_owned();
    checks.push(check(
        "light_before",
        light["clean"]["style"] == "light" && !words(&text).iter().any(|w| w == "um" || w == "uh"),
        format!("{text:?} {}", light["clean"]["style"]),
    ));
    takes.push(light);
    let (rev0, _) = ipc.settings()?;

    let script_steps = [
        "tab settings",
        "wait settings",
        "add-app bad!id",
        "wait refused",
        "wait ms 1200",
        "stale",
        "style com.apple.TextEdit verbatim",
        "wait conflict",
        "wait ms 1200",
        "style com.apple.TextEdit verbatim",
        "wait app com.apple.TextEdit verbatim",
        "wait ms 1200",
        // Settings › General "open at login" (ADR-106): the agent registers the dev bundle
        // with SMAppService and reads the state back; then it's switched off again.
        "wait login known",
        "login on",
        "wait login on",
        "wait ms 2500",
        "login off",
        "wait login off",
        "wait ms 1200",
        "wait warm 120s",
        "wait ms 2000",
        "close",
    ];
    let script = dir.join("studio-script.json");
    std::fs::write(&script, serde_json::to_string_pretty(&json!(script_steps))?)?;
    let from = crate::studio::log_len();
    s.studio_open_with(&[
        "--tab".into(),
        "settings".into(),
        "--harness-script".into(),
        script.to_string_lossy().into_owned(),
    ])?;
    let running = crate::studio::wait_running(Duration::from_secs(15));
    checks.push(check(
        "studio_launched",
        running.is_some(),
        format!("{running:?}"),
    ));
    let saved = wait_step(
        from,
        "wait app com.apple.TextEdit verbatim",
        Duration::from_secs(60),
    );
    checks.push(check("studio_saved_app_style", saved, ""));
    screenshot(dir, "studio-settings.png");
    // Another client changes a setting while Studio shows it: Studio must re-read.
    let rev_other = ipc.set("audio.warm_window", Value::from("120s"))?;
    let login_on = wait_step(from, "wait login on", Duration::from_secs(30));
    std::thread::sleep(Duration::from_millis(800));
    screenshot(dir, "studio-settings-login.png");
    let login_off = wait_step(from, "wait login off", Duration::from_secs(30));
    checks.push(check(
        "open_at_login_on_then_off",
        login_on && login_off,
        format!("on {login_on}, off {login_off}"),
    ));
    let followed = wait_step(from, "wait warm 120s", Duration::from_secs(30));
    checks.push(check(
        "studio_follows_other_writer",
        followed,
        format!("revision {rev_other}"),
    ));
    let gone = crate::studio::wait_gone(Duration::from_secs(30));
    checks.push(check("studio_closes", gone.is_some(), format!("{gone:?}")));
    all_ok(checks, from, script_steps.len());
    let log = crate::studio::log_since(from);
    std::fs::write(dir.join("studio.log"), &log)?;
    checks.push(check(
        "validation_error_shown",
        log.contains("code=InvalidArgument"),
        "",
    ));
    checks.push(check("conflict_shown", log.contains("code=Conflict"), ""));
    let (rev_now, settings) = ipc.settings()?;
    checks.push(check(
        "agent_stored_the_rule",
        settings["cleanup"]["per_app_style"]["com.apple.TextEdit"] == "verbatim" && rev_now > rev0,
        format!(
            "revision {rev0} → {rev_now}: {}",
            settings["cleanup"]["per_app_style"]["com.apple.TextEdit"]
        ),
    ));

    // The next take follows Studio's change.
    open_textedit(dir)?;
    let verbatim = held_take(s, fillers, true, 0)?;
    let text = verbatim["text"].as_str().unwrap_or_default().to_owned();
    let raw = verbatim["raw_text"].as_str().unwrap_or_default().to_owned();
    checks.push(check(
        "next_take_verbatim",
        verbatim["clean"]["style"] == "verbatim"
            && words(&text).iter().any(|w| w == "um" || w == "uh")
            && words(&text) == words(&raw),
        format!("{text:?} (raw {raw:?}) {}", verbatim["clean"]["style"]),
    ));
    checks.push(check(
        "inserted",
        verbatim["outcome"] == "inserted",
        verbatim["outcome"].to_string(),
    ));
    checks.push(check(
        "take_under_latest_revision",
        verbatim["settings_revision"] == rev_now,
        format!("{} vs {rev_now}", verbatim["settings_revision"]),
    ));
    takes.push(verbatim);
    Ok(())
}

/// The Studio script the agent hands its onboarding Studio (`onboarding` e2e).
pub(super) const ONBOARDING_STEPS: [&str; 29] = [
    "wait onboarding",
    "wait unasked mic",
    "wait unasked ax",
    "wait unasked listen",
    "wait ms 1500",
    "allow mic",
    "wait row mic",
    // 13 §2.10 step 1: the granted mic row meters (ADR-103) until "try it".
    "wait meter 0",
    "wait ms 2500",
    "allow ax",
    "wait row ax",
    "allow listen",
    "wait row listen",
    "keep talk",
    "choose warm 120s",
    "wait row model",
    "wait meter-off",
    "wait row try",
    "wait text",
    // Row 08 (ADR-106): yes registers the login item; it's switched off again after.
    "choose login yes",
    "wait row login",
    "wait login on",
    "wait ms 6000",
    "login off",
    "wait login off",
    "finish",
    "wait finished",
    "wait ms 1500",
    "close",
];

pub(super) fn write_onboarding_script(dir: &Path) -> Result<std::path::PathBuf> {
    let script = dir.join("onboarding-script.json");
    std::fs::write(
        &script,
        serde_json::to_string_pretty(&json!(ONBOARDING_STEPS))?,
    )?;
    Ok(script)
}

/// `onboarding`: the agent, launched with every grant reported "not asked" through the
/// probe seam, opens Studio straight into onboarding; the script asks for each grant
/// (through the agent) and each row turns green with the real, granted state; the model
/// row reads the installed model; a take while the checklist is up ticks "try it" and
/// shows raw and final text; done returns to the tabs.
pub(super) fn onboarding(
    s: &mut Session,
    dir: &Path,
    hello: &Path,
    log_from: u64,
    agent_from: usize,
    checks: &mut Vec<Check>,
    takes: &mut Vec<Value>,
) -> Result<()> {
    let running = crate::studio::wait_running(Duration::from_secs(20));
    checks.push(check(
        "agent_opened_onboarding",
        running.is_some(),
        format!("{running:?}"),
    ));
    let asked = wait_step(log_from, "wait unasked listen", Duration::from_secs(30));
    checks.push(check("rows_start_not_asked", asked, ""));
    screenshot(dir, "onboarding-start.png");
    // The mic row's meter shows the fixture's level, then stops before "try it".
    let metering = wait_step(log_from, "wait meter 0", Duration::from_secs(30));
    let player = super::play(hello)?;
    std::thread::sleep(Duration::from_millis(700));
    screenshot(dir, "onboarding-meter.png");
    let _ = player.wait_with_output();
    checks.push(check("mic_row_meters", metering, ""));
    let ready = wait_step(log_from, "choose warm 120s", Duration::from_secs(60));
    checks.push(check("grants_turn_green", ready, ""));
    std::thread::sleep(Duration::from_secs(2));
    screenshot(dir, "onboarding-granted.png");
    let t = held_take(s, hello, true, 0)?;
    checks.push(check(
        "try_it_take",
        words(t["text"].as_str().unwrap_or_default()) == ["hello", "world"],
        format!("{} {:?}", t["outcome"], t["text"]),
    ));
    takes.push(t);
    let shown = wait_step(log_from, "wait row try", Duration::from_secs(30));
    checks.push(check("try_it_ticks", shown, ""));
    let text = wait_step(log_from, "wait text", Duration::from_secs(30));
    checks.push(check("try_it_final_text", text, ""));
    let login = wait_step(log_from, "wait login on", Duration::from_secs(30));
    checks.push(check("login_row_registers", login, ""));
    std::thread::sleep(Duration::from_millis(1000));
    screenshot(dir, "onboarding-done.png");
    let login_off = wait_step(log_from, "wait login off", Duration::from_secs(30));
    checks.push(check("login_item_off_after", login_off, ""));
    let gone = crate::studio::wait_gone(Duration::from_secs(40));
    checks.push(check("studio_closes", gone.is_some(), format!("{gone:?}")));
    all_ok(checks, log_from, ONBOARDING_STEPS.len());
    let log = crate::studio::log_since(log_from);
    std::fs::write(dir.join("studio.log"), &log)?;
    checks.push(check(
        "studio_shows_onboarding",
        log.contains("onboarding shown"),
        "",
    ));
    let rows: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("onboarding row done"))
        .map(str::trim)
        .collect();
    checks.push(check(
        "eight_rows_done",
        [
            "mic", "ax", "listen", "talk", "warm", "model", "try", "login",
        ]
        .iter()
        .all(|r| rows.iter().any(|l| l.contains(&format!("row=\"{r}\"")))),
        rows.join(" | "),
    ));
    // The final text, not the pending first commit (words=2: "hello world").
    checks.push(check(
        "try_it_shows_text",
        log.lines()
            .any(|l| l.contains("try it shown") && l.contains("words=2")),
        log.lines()
            .rfind(|l| l.contains("try it shown"))
            .unwrap_or("")
            .trim()
            .to_owned(),
    ));
    checks.push(check(
        "finished_complete",
        log.contains("onboarding finished complete=true"),
        "",
    ));
    // The meter's lease ends before the try-it take starts (ADR-103).
    let at = |needle: &str| log.find(needle);
    checks.push(check(
        "mic_row_meter_stops_before_try_it",
        matches!(
            (at("mic meter started"), at("mic meter stopped"), at("onboarding: first take")),
            (Some(a), Some(b), Some(c)) if a < b && b < c
        ),
        log.lines()
            .filter(|l| l.contains("mic meter"))
            .map(str::trim)
            .collect::<Vec<_>>()
            .join(" | "),
    ));
    let alog = super::agent_log();
    let alog = &alog[agent_from.min(alog.len())..];
    let requests = alog
        .lines()
        .filter(|l| l.contains("permission request from Studio"))
        .count();
    checks.push(check(
        "agent_onboarding_check_and_requests",
        alog.contains("onboarding check grants=false") && requests == 3,
        format!("{requests} requests"),
    ));
    Ok(())
}

/// The profile's model registry the shared dev agent uses (never written by `studio-models`).
fn profile_models() -> std::path::PathBuf {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    home.join("Library/Application Support/Parliq Dev/models/catalog")
}

const DAILY: &str = "nemotron-en-v2-1120ms";
const INT8: &str = "nemotron-en-ort-1120ms-int8";
const FP32: &str = "nemotron-en-ort-1120ms-fp32";

/// `studio-models`: the run's own registry (`--harness-models-dir`) holds APFS clones of
/// the daily model and the ORT INT8 model. Settings › Model then downloads the FP32 model
/// from its pinned URL, pauses it, resumes it from the bytes on disk, pauses again and
/// deletes the prefix; deletes the installed INT8 model after its confirmation; and the
/// agent refuses to delete the daily model. Returns the models home to pass at launch.
pub(super) fn prepare_models_home(dir: &Path) -> Result<std::path::PathBuf> {
    let home = dir.join("models-home");
    let cat = home.join("models/catalog");
    std::fs::create_dir_all(&cat)?;
    for id in [DAILY, INT8] {
        let src = profile_models().join(id);
        anyhow::ensure!(
            src.join("manifest.json").is_file(),
            "{id} isn't installed in the dev profile ({}); `cargo xtask model fetch {id} --dev`",
            src.display()
        );
        // APFS clone: no space, and the profile's copy is never touched.
        crate::sh::run(&mut crate::sh::cmd(
            "cp",
            &["-cR", &src.to_string_lossy(), &cat.to_string_lossy()],
        ))?;
    }
    Ok(home)
}

pub(super) const MODELS_STEPS: [&str; 28] = [
    "tab settings",
    "wait settings",
    "wait ms 2000",
    // The daily model has no delete; the agent refuses one sent anyway.
    "model delete nemotron-en-v2-1120ms",
    "wait refused 1",
    "model get nemotron-en-ort-1120ms-fp32",
    "wait model nemotron-en-ort-1120ms-fp32 downloading 40",
    "wait ms 1200",
    "model pause nemotron-en-ort-1120ms-fp32",
    "wait model nemotron-en-ort-1120ms-fp32 paused",
    "wait ms 2000",
    "model resume nemotron-en-ort-1120ms-fp32",
    "wait model nemotron-en-ort-1120ms-fp32 downloading 80",
    "wait ms 1200",
    "model pause nemotron-en-ort-1120ms-fp32",
    "wait model nemotron-en-ort-1120ms-fp32 paused",
    "model ask-delete nemotron-en-ort-1120ms-fp32",
    "wait ms 2000",
    "model delete nemotron-en-ort-1120ms-fp32",
    "wait deleted 1",
    "wait model nemotron-en-ort-1120ms-fp32 missing",
    "model ask-delete nemotron-en-ort-1120ms-int8",
    "wait ms 2000",
    "model delete nemotron-en-ort-1120ms-int8",
    "wait deleted 2",
    "wait model nemotron-en-ort-1120ms-int8 missing",
    "wait ms 2500",
    "close",
];

pub(super) fn studio_models(
    s: &mut Session,
    dir: &Path,
    home: &Path,
    hello: &Path,
    agent_from: usize,
    checks: &mut Vec<Check>,
    takes: &mut Vec<Value>,
) -> Result<()> {
    let script = dir.join("studio-script.json");
    std::fs::write(&script, serde_json::to_string_pretty(&json!(MODELS_STEPS))?)?;
    let from = crate::studio::log_len();
    s.studio_open_with(&[
        "--tab".into(),
        "settings".into(),
        "--harness-script".into(),
        script.to_string_lossy().into_owned(),
    ])?;
    let running = crate::studio::wait_running(Duration::from_secs(15));
    checks.push(check(
        "studio_launched",
        running.is_some(),
        format!("{running:?}"),
    ));
    for (step, shot) in [
        ("wait ms 2000", "models-catalogue.png"),
        (
            "wait model nemotron-en-ort-1120ms-fp32 downloading 40",
            "models-downloading.png",
        ),
        (
            "wait model nemotron-en-ort-1120ms-fp32 paused",
            "models-paused.png",
        ),
        (
            "model ask-delete nemotron-en-ort-1120ms-fp32",
            "models-confirm.png",
        ),
        ("wait deleted 1", "models-deleted.png"),
        (
            "model ask-delete nemotron-en-ort-1120ms-int8",
            "models-confirm-installed.png",
        ),
    ] {
        if wait_step(from, step, Duration::from_secs(120)) {
            std::thread::sleep(Duration::from_millis(if step.starts_with("wait deleted") {
                150
            } else {
                500
            }));
            screenshot(dir, shot);
        }
    }
    let gone = crate::studio::wait_gone(Duration::from_secs(240));
    checks.push(check("studio_closes", gone.is_some(), format!("{gone:?}")));
    all_ok(checks, from, MODELS_STEPS.len());
    let log = crate::studio::log_since(from);
    std::fs::write(dir.join("studio.log"), &log)?;
    let alog = super::agent_log();
    let alog = &alog[agent_from.min(alog.len())..];
    std::fs::write(dir.join("agent-models.log"), alog)?;
    let cat = home.join("models/catalog");
    checks.push(check(
        "daily_refused_and_kept",
        log.contains("code=Precondition") && cat.join(DAILY).join("manifest.json").is_file(),
        "",
    ));
    // Resume continued from the paused prefix: the second run's start is the first pause's.
    let num = |l: &str, key: &str| -> Option<u64> {
        let at = l.find(key)? + key.len();
        l[at..]
            .trim_start_matches("Some(")
            .split(|c: char| !c.is_ascii_digit())
            .next()?
            .parse()
            .ok()
    };
    let paused: Vec<u64> = alog
        .lines()
        .filter(|l| l.contains("model download paused"))
        .filter_map(|l| num(l, "present="))
        .collect();
    let starts: Vec<u64> = alog
        .lines()
        .filter(|l| l.contains("model download from"))
        .filter_map(|l| num(l, "base="))
        .collect();
    checks.push(check(
        "resume_continues_from_prefix",
        paused.len() == 2
            && starts.len() == 2
            && starts[0] == 0
            && starts[1] == paused[0]
            && paused[1] > paused[0],
        format!("paused at {paused:?}, runs started at {starts:?}"),
    ));
    checks.push(check(
        "deleted_from_run_registry",
        !cat.join(FP32).exists()
            && !cat
                .join(format!("{FP32}.partial"))
                .join("encoder.data")
                .exists()
            && !cat.join(INT8).join("manifest.json").exists(),
        "",
    ));
    checks.push(check(
        "profile_registry_untouched",
        profile_models().join(INT8).join("manifest.json").is_file()
            && profile_models().join(DAILY).join("manifest.json").is_file(),
        profile_models().display().to_string(),
    ));
    // The row reads `not installed` in the same frame as the `deleted … freed` notice.
    checks.push(check(
        "freed_sizes_shown",
        log.matches("model deleted").count() == 2 && log.matches("row_updated=true").count() == 2,
        log.lines()
            .filter(|l| l.contains("model deleted"))
            .map(str::trim)
            .collect::<Vec<_>>()
            .join(" | "),
    ));
    // Dictation is unaffected.
    let t = held_take(s, hello, true, 0)?;
    checks.push(check(
        "take_after",
        t["outcome"] == "inserted"
            && words(t["text"].as_str().unwrap_or_default()) == ["hello", "world"],
        format!("{} {:?}", t["outcome"], t["text"]),
    ));
    takes.push(t);
    Ok(())
}

/// The Studio script for `stale-grant` (the agent hands it to the onboarding Studio).
pub(super) const STALE_STEPS: [&str; 13] = [
    "wait onboarding",
    "wait stale ax",
    "wait ms 7000",
    "ask-repair ax",
    "wait ms 4000",
    "repair ax",
    "wait repairs 1",
    "wait row ax",
    "wait ms 2000",
    "finish",
    "wait finished",
    "wait ms 1000",
    "close",
];

pub(super) fn write_stale_script(dir: &Path) -> Result<std::path::PathBuf> {
    let script = dir.join("stale-script.json");
    std::fs::write(&script, serde_json::to_string_pretty(&json!(STALE_STEPS))?)?;
    Ok(script)
}

/// `stale-grant` (13 §2.10, AC-17.3): the agent starts with Accessibility reported denied
/// and possibly stale (the `--harness-stale-grant` seam: an identity change), so its launch
/// check opens onboarding; the row says the grant may be from an older build and offers
/// `[repair…]`; the confirmation names the service and the bundle; the repair runs as a dry
/// run (the harness never resets the mini's real grants) and asks again, and the row turns
/// green with the real grant.
pub(super) fn stale_grant(
    dir: &Path,
    log_from: u64,
    agent_from: usize,
    checks: &mut Vec<Check>,
) -> Result<()> {
    let running = crate::studio::wait_running(Duration::from_secs(20));
    checks.push(check(
        "agent_opened_onboarding",
        running.is_some(),
        format!("{running:?}"),
    ));
    for (step, shot) in [
        ("wait stale ax", "stale-row.png"),
        ("ask-repair ax", "stale-confirm.png"),
        ("wait row ax", "stale-repaired.png"),
    ] {
        let ok = wait_step(log_from, step, Duration::from_secs(40));
        std::thread::sleep(Duration::from_millis(1000));
        screenshot(dir, shot);
        checks.push(check(
            match step {
                "wait stale ax" => "row_reads_possibly_stale",
                "ask-repair ax" => "confirmation_shown",
                _ => "row_turns_green",
            },
            ok,
            "",
        ));
    }
    let gone = crate::studio::wait_gone(Duration::from_secs(40));
    checks.push(check("studio_closes", gone.is_some(), format!("{gone:?}")));
    all_ok(checks, log_from, STALE_STEPS.len());
    let log = crate::studio::log_since(log_from);
    std::fs::write(dir.join("studio.log"), &log)?;
    let alog = super::agent_log();
    let alog = &alog[agent_from.min(alog.len())..];
    std::fs::write(dir.join("agent-stale.log"), alog)?;
    checks.push(check(
        "launch_check_saw_the_missing_grant",
        alog.contains("onboarding check grants=false"),
        "",
    ));
    let dry = alog
        .lines()
        .find(|l| l.contains("harness: repair dry run"))
        .unwrap_or("");
    checks.push(check(
        "repair_names_service_and_bundle",
        dry.contains("tccutil reset Accessibility app.parliq.agent.dev"),
        dry.trim().to_owned(),
    ));
    checks.push(check(
        "no_real_reset",
        !alog.contains("permission reset"),
        "the harness repair never runs tccutil",
    ));
    checks.push(check(
        "stale_flag_set_then_cleared",
        alog.contains("possibly stale grant stale=true")
            && alog.contains("possibly stale grant stale=false"),
        "",
    ));
    checks.push(check(
        "studio_confirmed_then_repaired",
        log.contains("permission repair confirmed") && log.contains("permission repair answered"),
        "",
    ));
    Ok(())
}
