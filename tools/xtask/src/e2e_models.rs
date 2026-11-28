//! e2e `studio-model-switch` and `studio-model-hf` (13 §2.11 `[use]`, ADR-110 "choose the
//! daily model" and ADR-111 "models from Hugging Face"). Both run Settings › Model on a registry of
//! the run's own (`--harness-models-dir`), drive Studio through its harness script and judge
//! by the agent's take reports, both processes' logs, the run's registry and its History.

use super::{Check, Session, check, held_take, words};
use anyhow::{Context, Result};
use parliq_store::models::manifest::{Artifact, root_sha256};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

const DAILY: &str = "nemotron-en-v2-1120ms";

/// The profile's catalogue registry the shared dev agent uses (read, never written).
fn profile_catalog() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join("Library/Application Support/Parliq Dev/models/catalog")
}

/// An APFS clone of the profile's installed default model into `dst` (no space used).
fn clone_daily(dst: &Path) -> Result<()> {
    let src = profile_catalog().join(DAILY);
    anyhow::ensure!(
        src.join("manifest.json").is_file(),
        "{DAILY} isn't installed in the dev profile ({}); `cargo xtask model fetch --dev`",
        src.display()
    );
    std::fs::create_dir_all(dst.parent().context("no parent")?)?;
    crate::sh::run(&mut crate::sh::cmd(
        "cp",
        &["-cR", &src.to_string_lossy(), &dst.to_string_lossy()],
    ))
}

/// The second Core ML model of `studio-model-switch`: the default's files under `custom/`
/// with their own id (`custom-<16 hex of the root digest>`, as an import gets).
fn second_id() -> Result<String> {
    let text = std::fs::read_to_string(profile_catalog().join(DAILY).join("manifest.json"))?;
    let m: Value = serde_json::from_str(&text)?;
    let root = m["root_sha256"].as_str().context("no root_sha256")?;
    Ok(format!("custom-{}", &root[..16]))
}

/// `studio-model-switch`: the run's registry holds the default model and a second Core ML
/// copy under its own id. Returns the models home to pass at launch.
pub(super) fn prepare_switch_home(dir: &Path) -> Result<PathBuf> {
    let home = dir.join("models-home");
    clone_daily(&home.join("models/catalog").join(DAILY))?;
    let id = second_id()?;
    let custom = home.join("models/custom").join(&id);
    clone_daily(&custom)?;
    let mpath = custom.join("manifest.json");
    let mut m: Value = serde_json::from_str(&std::fs::read_to_string(&mpath)?)?;
    m["id"] = json!(id);
    m["display_name"] = json!("Nemotron EN, second copy (e2e)");
    std::fs::write(&mpath, serde_json::to_string_pretty(&m)?)?;
    // The clone's stamps differ: the agent re-hashes it once and writes a new receipt.
    let _ = std::fs::remove_file(custom.join("receipt.verified.json"));
    Ok(home)
}

/// `studio-model-hf`: the run's registry holds only the default model.
pub(super) fn prepare_hf_home(dir: &Path) -> Result<PathBuf> {
    let home = dir.join("models-home");
    clone_daily(&home.join("models/catalog").join(DAILY))?;
    Ok(home)
}

fn script(dir: &Path, steps: &[String]) -> Result<PathBuf> {
    let p = dir.join("studio-script.json");
    std::fs::write(&p, serde_json::to_string_pretty(&json!(steps))?)?;
    Ok(p)
}

fn open_studio(s: &mut Session, script: &Path, checks: &mut Vec<Check>) -> Result<()> {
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
    Ok(())
}

/// The run History's takes, oldest first: (take id, model id).
fn take_models() -> Result<Vec<(String, Option<String>)>> {
    let c = rusqlite::Connection::open_with_flags(
        super::run_db(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let mut stmt = c.prepare("SELECT id, model_id FROM takes ORDER BY accepted_at_ms, id")?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(rows)
}

fn hello_ok(t: &Value) -> bool {
    t["outcome"] == "inserted"
        && words(t["text"].as_str().unwrap_or_default()) == ["hello", "world"]
}

/// `studio-model-switch`: a take on the default model (the engine stays Warm), then
/// Settings › Model `[use]` on the second Core ML model; the agent refuses to delete the
/// model in use; the next take loads and runs the new model, and History names it on each.
#[allow(clippy::too_many_arguments)]
pub(super) fn studio_model_switch(
    s: &mut Session,
    dir: &Path,
    home: &Path,
    hello: &Path,
    agent_from: usize,
    checks: &mut Vec<Check>,
    takes: &mut Vec<Value>,
) -> Result<()> {
    let second = second_id()?;
    let t1 = held_take(s, hello, true, 0)?;
    checks.push(check(
        "take_on_default",
        hello_ok(&t1),
        format!("{} {:?}", t1["outcome"], t1["text"]),
    ));
    takes.push(t1);
    let steps: Vec<String> = [
        "tab settings".to_owned(),
        "wait settings".into(),
        format!("wait daily {DAILY}"),
        "wait ms 2000".into(),
        format!("model use {second}"),
        format!("wait daily {second}"),
        format!("details {second}"),
        "wait ms 2500".into(),
        format!("model delete {second}"),
        "wait refused 1".into(),
        "wait ms 1500".into(),
        "close".into(),
    ]
    .into();
    let path = script(dir, &steps)?;
    let from = crate::studio::log_len();
    open_studio(s, &path, checks)?;
    // Each shot follows the step before a `wait ms` hold (a step logs when it ends, so the
    // hold's own line would shoot the step after it).
    let (before, in_use) = (format!("wait daily {DAILY}"), format!("details {second}"));
    for (step, shot) in [
        (before.as_str(), "switch-before.png"),
        (in_use.as_str(), "switch-in-use.png"),
        ("wait refused 1", "switch-delete-refused.png"),
    ] {
        if super::setup::wait_step(from, step, Duration::from_secs(60)) {
            std::thread::sleep(Duration::from_millis(300));
            super::setup::screenshot(dir, shot);
        }
    }
    let gone = crate::studio::wait_gone(Duration::from_secs(60));
    checks.push(check("studio_closes", gone.is_some(), format!("{gone:?}")));
    super::setup::all_ok(checks, from, steps.len());
    let log = crate::studio::log_since(from);
    std::fs::write(dir.join("studio.log"), &log)?;
    // The take after the switch loads the new model (the old one was dropped while Warm).
    let t2 = held_take(s, hello, true, 0)?;
    checks.push(check(
        "take_on_second_model",
        hello_ok(&t2),
        format!("{} {:?}", t2["outcome"], t2["text"]),
    ));
    takes.push(t2);
    std::thread::sleep(Duration::from_millis(1500));
    let alog = super::agent_log();
    let alog = &alog[agent_from.min(alog.len())..];
    std::fs::write(dir.join("agent-models.log"), alog)?;
    let at = |needle: &str| alog.find(needle);
    let custom_dir = format!("custom/{second}");
    checks.push(check(
        "engine_switched_then_loaded_new_dir",
        matches!(
            (at("daily model switched"), at("engine parked"), alog.rfind(&custom_dir)),
            (Some(a), Some(_), Some(c)) if a < c
        ) && alog
            .lines()
            .any(|l| l.contains("engine ready") && l.contains(&custom_dir)),
        alog.lines()
            .filter(|l| {
                l.contains("daily model") || l.contains("engine ready") || l.contains("parked")
            })
            .map(str::trim)
            .collect::<Vec<_>>()
            .join(" | "),
    ));
    let rows = take_models()?;
    let models: Vec<Option<&str>> = rows.iter().map(|(_, m)| m.as_deref()).collect();
    checks.push(check(
        "history_names_each_take_model",
        models == [Some(DAILY), Some(second.as_str())],
        format!("{models:?}"),
    ));
    checks.push(check(
        "in_use_refused_and_kept",
        log.contains("code=Precondition")
            && home
                .join("models/custom")
                .join(&second)
                .join("manifest.json")
                .is_file(),
        "",
    ));
    Ok(())
}

/// The small real GGUF `studio-model-hf` adds: handy-computer's whisper-tiny.en Q8_0
/// (45.9 MB, Apache-2.0), also in Hex's download list family.
const HF_REPO: &str = "handy-computer/whisper-tiny.en-gguf";
const HF_FILE: &str = "whisper-tiny.en-Q8_0.gguf";
const HF_SHA: &str = "e8c9b73c06344307d8b346e07fbe93dd88d894627854bcff31523f1ce44394fa";
const HF_BYTES: u64 = 45_904_544;

/// The registry id the add gives that file (`custom-<16 hex of its root digest>`).
fn hf_id() -> Result<String> {
    let root = root_sha256(&[Artifact {
        role: "gguf".into(),
        path: HF_FILE.into(),
        bytes: HF_BYTES,
        sha256: HF_SHA.parse().map_err(|e| anyhow::anyhow!("{e:?}"))?,
    }]);
    Ok(format!("custom-{}", &root.to_string()[..16]))
}

/// `studio-model-hf`: a non-Hugging Face link is refused with its reason; the Hugging Face
/// link resolves to a commit and its `.gguf` files; adding one pins it, downloads it and
/// verifies its SHA-256; `[use]` makes it the daily model and the next take runs it in the
/// daily worker (transcribe.cpp, ADR-108); delete is refused while it is in use; after
/// `[use]` goes back to the default, delete removes the files and the pins.
#[allow(clippy::too_many_arguments)]
pub(super) fn studio_model_hf(
    s: &mut Session,
    dir: &Path,
    home: &Path,
    hello: &Path,
    agent_from: usize,
    checks: &mut Vec<Check>,
    takes: &mut Vec<Value>,
) -> Result<()> {
    let id = hf_id()?;
    // Studio, first visit: refuse another host, add the file, choose it.
    let steps: Vec<String> = [
        "tab settings".to_owned(),
        "wait settings".into(),
        "wait ms 1500".into(),
        "hf-link https://github.com/openai/whisper".into(),
        "wait add-refused 1".into(),
        "wait ms 1600".into(),
        format!("hf-link https://huggingface.co/{HF_REPO}"),
        "wait listing".into(),
        "wait ms 2000".into(),
        format!("hf-add {HF_FILE}"),
        "wait added 1".into(),
        format!("wait model {id} ready"),
        format!("details {id}"),
        "wait ms 2500".into(),
        format!("model use {id}"),
        format!("wait daily {id}"),
        // An explicit language (not auto): the take freezes it, and the re-run below
        // must replay with it after the switch back resets the setting.
        "language en".into(),
        "wait language en".into(),
        "wait ms 2100".into(),
        "close".into(),
    ]
    .into();
    let path = script(dir, &steps)?;
    let from = crate::studio::log_len();
    open_studio(s, &path, checks)?;
    let mut installed_seen = false;
    let mut pinned_name = None;
    // Shots follow the step before each `wait ms` hold (see `studio_model_switch`).
    let details = format!("details {id}");
    for (step, shot) in [
        ("wait add-refused 1", "hf-refused-host.png"),
        ("wait listing", "hf-listing.png"),
        (details.as_str(), "hf-installed.png"),
        ("wait language en", "hf-in-use.png"),
    ] {
        if super::setup::wait_step(from, step, Duration::from_secs(300)) {
            std::thread::sleep(Duration::from_millis(400));
            super::setup::screenshot(dir, shot);
            if shot == "hf-installed.png" {
                // While installed: the pins and the verified file are in the run registry.
                let c = home.join("models/custom").join(&id);
                let pins = home.join("models/user-catalog").join(format!("{id}.json"));
                pinned_name = std::fs::read_to_string(&pins)
                    .ok()
                    .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                    .and_then(|m| m["display_name"].as_str().map(str::to_owned));
                installed_seen = pins.is_file()
                    && std::fs::metadata(c.join(HF_FILE)).is_ok_and(|m| m.len() == HF_BYTES)
                    && c.join("receipt.verified.json").is_file();
            }
        }
    }
    let gone = crate::studio::wait_gone(Duration::from_secs(300));
    checks.push(check("studio_closes", gone.is_some(), format!("{gone:?}")));
    super::setup::all_ok(checks, from, steps.len());
    let mut log = crate::studio::log_since(from);
    // The take after `[use]` loads the added GGUF in the daily worker.
    let t1 = held_take(s, hello, true, 0)?;
    checks.push(check(
        "take_on_added_gguf",
        hello_ok(&t1),
        format!("{} {:?}", t1["outcome"], t1["text"]),
    ));
    takes.push(t1);
    // Studio, second visit: delete is refused in use; back to the default, then delete.
    let steps: Vec<String> = [
        "tab settings".to_owned(),
        "wait settings".into(),
        format!("wait daily {id}"),
        format!("model delete {id}"),
        "wait refused 1".into(),
        "wait ms 1500".into(),
        format!("model use {DAILY}"),
        format!("wait daily {DAILY}"),
        // History › RE-RUN WITH the added GGUF (no longer daily: a fresh bench worker,
        // `transcribe_take`), on the take it dictated with `en`.
        "tab history".into(),
        "select 0".into(),
        format!("rerun-with {id}"),
        "wait ms 1400".into(),
        "rerun".into(),
        "wait versions 2".into(),
        "wait ms 1300".into(),
        "tab settings".into(),
        format!("model ask-delete {id}"),
        "wait ms 1700".into(),
        format!("model delete {id}"),
        "wait deleted 1".into(),
        format!("wait no-model {id}"),
        "wait ms 1800".into(),
        "close".into(),
    ]
    .into();
    let path = script(dir, &steps)?;
    let from = crate::studio::log_len();
    open_studio(s, &path, checks)?;
    let ask = format!("model ask-delete {id}");
    let no_model = format!("wait no-model {id}");
    let rerun_with = format!("rerun-with {id}");
    for (step, shot) in [
        ("wait refused 1", "hf-delete-refused.png"),
        (rerun_with.as_str(), "hf-rerun-with.png"),
        ("wait versions 2", "hf-rerun-done.png"),
        (ask.as_str(), "hf-confirm-delete.png"),
        (no_model.as_str(), "hf-deleted.png"),
    ] {
        if super::setup::wait_step(from, step, Duration::from_secs(120)) {
            std::thread::sleep(Duration::from_millis(400));
            super::setup::screenshot(dir, shot);
        }
    }
    let gone = crate::studio::wait_gone(Duration::from_secs(120));
    checks.push(check(
        "studio_closes_again",
        gone.is_some(),
        format!("{gone:?}"),
    ));
    super::setup::all_ok(checks, from, steps.len());
    log.push_str(&crate::studio::log_since(from));
    std::fs::write(dir.join("studio.log"), &log)?;
    let t2 = held_take(s, hello, true, 0)?;
    checks.push(check(
        "take_back_on_default",
        hello_ok(&t2),
        format!("{} {:?}", t2["outcome"], t2["text"]),
    ));
    takes.push(t2);
    std::thread::sleep(Duration::from_millis(1500));
    let alog = super::agent_log();
    let alog = &alog[agent_from.min(alog.len())..];
    std::fs::write(dir.join("agent-models.log"), alog)?;
    checks.push(check(
        "other_host_refused",
        log.contains("only Hugging Face links can be added"),
        "",
    ));
    checks.push(check(
        "resolved_to_a_commit",
        alog.lines()
            .any(|l| l.contains("hugging face link resolved") && l.contains(HF_REPO)),
        "",
    ));
    checks.push(check(
        "downloaded_and_verified",
        installed_seen
            && alog.contains("model pins added; downloading")
            && alog
                .lines()
                .any(|l| l.contains("model artifact verified") && l.contains(HF_FILE))
            && alog
                .lines()
                .any(|l| l.contains("model ready") && l.contains(&id)),
        "",
    ));
    let custom_dir = format!("custom/{id}");
    checks.push(check(
        "gguf_ran_in_daily_worker",
        alog.lines()
            .any(|l| l.contains("engine ready (daily worker)") && l.contains(&custom_dir)),
        alog.lines()
            .filter(|l| l.contains("daily model") || l.contains("engine ready"))
            .map(str::trim)
            .collect::<Vec<_>>()
            .join(" | "),
    ));
    let rows = take_models()?;
    let models: Vec<Option<&str>> = rows.iter().map(|(_, m)| m.as_deref()).collect();
    checks.push(check(
        "history_names_each_take_model",
        models == [Some(id.as_str()), Some(DAILY)],
        format!("{models:?}"),
    ));
    // The add got a readable name (the header's `general.name`), not its registry id.
    checks.push(check(
        "added_model_has_display_name",
        pinned_name
            .as_deref()
            .is_some_and(|n| !n.starts_with("custom-") && n != HF_FILE && !n.is_empty()),
        format!("{pinned_name:?}"),
    ));
    // History › RE-RUN WITH the GGUF (bench worker) replayed the take with its own `en`,
    // though the setting was reset by the switch back, and reproduced the live text.
    let versions: Vec<(String, String, String)> = {
        let c = rusqlite::Connection::open_with_flags(
            super::run_db(),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let mut stmt = c.prepare(
            "SELECT purpose, model_id, raw_text FROM transcript_versions
             WHERE take_id = ?1 ORDER BY ordinal",
        )?;
        let t1 = rows.first().map(|r| r.0.clone()).unwrap_or_default();
        stmt.query_map([t1], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?
    };
    let live = versions.iter().find(|v| v.0 == "original");
    let rerun = versions.iter().find(|v| v.0 == "rerun");
    checks.push(check(
        "rerun_with_gguf_reproduces_live_text",
        matches!((live, rerun), (Some(l), Some(r))
            if r.1 == id && words(&r.2) == words(&l.2) && words(&r.2) == ["hello", "world"]),
        format!("{versions:?}"),
    ));
    checks.push(check(
        "rerun_used_the_takes_language",
        alog.lines().any(|l| {
            l.contains("history: re-run with a chosen model")
                && l.contains(&id)
                && l.contains("language=en")
        }),
        alog.lines()
            .filter(|l| l.contains("history: re-run"))
            .map(str::trim)
            .collect::<Vec<_>>()
            .join(" | "),
    ));
    checks.push(check(
        "in_use_delete_refused",
        log.contains("code=Precondition"),
        "",
    ));
    checks.push(check(
        "delete_removed_files_and_pins",
        !home.join("models/custom").join(&id).exists()
            && !home
                .join("models/user-catalog")
                .join(format!("{id}.json"))
                .exists(),
        "",
    ));
    checks.push(check(
        "profile_registry_untouched",
        !profile_catalog()
            .join("..")
            .join("custom")
            .join(&id)
            .exists(),
        "",
    ));
    Ok(())
}
