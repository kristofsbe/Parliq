//! e2e `studio-labs` (14 M5 exit: one click → scorecard → Markdown/CSV export; Cleanup A/B
//! per rule; 13 §2.13, §3.3.5): Studio, opened from the agent with a harness script, runs
//! two short benches over the fixture corpus (`fixtures:reference-clips`, every installed
//! model, cleanup light then off) inside the agent, waits for each scorecard, opens the
//! per-take drill-down, exports the first run, compares the two runs, runs Cleanup A/B over
//! the selected run, and closes. A hello take lands while the first bench runs, which the
//! agent reports as `paused · dictating`; the status item's menu is opened before and after
//! that take and must show the bench line (`bench N/M · …`; `· paused · dictating` while held), and
//! none once the runs are done. The checks read the run's History: both runs and every
//! attempt completed, and the exported CSV's rows and numbers are the stored ones.

use super::{Check, agent_log, check, held_take, kill_agent, launch, run_db, words};
use crate::e2e::Session;
use anyhow::Result;
use serde_json::json;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

/// `(attempt_id, ordinal, pass, wer, ner_score)` of one stored unit.
type StoredUnit = (String, i64, i64, Option<f64>, Option<f64>);

pub(super) fn run(
    s: &mut Session,
    dir: &Path,
    app: &Path,
    hello: &Path,
    checks: &mut Vec<Check>,
    takes: &mut Vec<serde_json::Value>,
) -> Result<()> {
    let exports = dir.join("exports");
    let script = dir.join("studio-script.json");
    let steps = json!([
        "tab labs",
        "labs corpus fixtures:reference-clips",
        "labs models all",
        "labs cleanup light",
        "labs run",
        "wait labs-done 1",
        "labs drill",
        "wait ms 2500",
        format!("labs export {}", exports.display()),
        "labs cleanup off",
        "labs run",
        "wait labs-done 2",
        "labs compare 1",
        "wait ms 2500",
        "labs card ab",
        "labs ab",
        "labs ab-rule first",
        "wait ms 3000",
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
    // The menu's status line while the first bench runs (13 §3.4): open the status item's
    // menu for the recording, then read the line it shows.
    std::thread::sleep(Duration::from_secs(4));
    let running_line = menu(s, "open")?;
    std::thread::sleep(Duration::from_millis(2000));
    menu(s, "close")?;
    checks.push(check(
        "menu_shows_bench_line",
        running_line.as_deref().is_some_and(bench_line),
        format!("{running_line:?}"),
    ));
    std::thread::sleep(Duration::from_millis(500));
    // A take while the first bench runs (09 §1 rule 3): the guard pauses or hard-stops the
    // worker, Studio's progress row reads `paused · dictating`, and the take still lands.
    let t = held_take(s, hello, true, 0)?;
    checks.push(check(
        "take_during_bench",
        words(t["text"].as_str().unwrap_or_default()) == ["hello", "world"],
        format!("{} {}", t["outcome"], t["text"]),
    ));
    takes.push(t);
    // Right after the take the bench is held for the 5 s quiet interval, so the line
    // normally ends in `· paused · dictating`; the HUD's outcome hold can use most of that
    // interval, so either form of the line passes and the detail says which it was.
    let after_line = menu(s, "open")?;
    std::thread::sleep(Duration::from_millis(2000));
    menu(s, "close")?;
    checks.push(check(
        "menu_line_after_take",
        after_line.as_deref().is_some_and(bench_line),
        format!("{after_line:?}"),
    ));
    let gone = crate::studio::wait_gone(Duration::from_secs(1500));
    checks.push(check(
        "studio_closes_its_window_and_exits",
        gone.is_some(),
        format!("{gone:?}"),
    ));
    let log = crate::studio::log_since(log_from);
    std::fs::write(dir.join("studio.log"), &log)?;
    checks.push(check(
        "studio_connected_over_ipc",
        log.contains("connected to the agent"),
        "",
    ));
    let steps: Vec<&str> = log.lines().filter(|l| l.contains("harness step")).collect();
    checks.push(check(
        "every_script_step_ok",
        steps.len() == n_steps && steps.iter().all(|l| l.contains("ok=true")),
        steps.join(" | "),
    ));
    for (name, line) in [
        ("studio_scorecard_loaded", "labs: run finished"),
        ("studio_drill_down_loaded", "labs: drill-down loaded"),
        ("studio_export_written", "labs: export written"),
        ("studio_cleanup_ab_loaded", "labs: cleanup a/b loaded"),
    ] {
        let found: Vec<&str> = log
            .lines()
            .filter(|l| l.contains(line))
            .map(str::trim)
            .collect();
        checks.push(check(name, !found.is_empty(), found.join(" | ")));
    }
    let alog = agent_log();
    let alog = &alog[agent_from.min(alog.len())..];
    let lines: Vec<&str> = alog
        .lines()
        .filter(|l| l.contains("labs:"))
        .map(str::trim)
        .collect();
    let paused: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| l.contains("stage=PausedForDictation"))
        .collect();
    checks.push(check(
        "bench_paused_for_dictation",
        !paused.is_empty(),
        paused.join(" | "),
    ));
    checks.push(check(
        "agent_ran_the_benches",
        alog.matches("labs: bench started").count() == 2
            && alog.matches("labs: bench finished").count() == 2,
        lines.join(" | "),
    ));

    // What the agent stored, read from the run's History.
    let c = rusqlite::Connection::open_with_flags(
        run_db(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let runs: Vec<(String, String, i64)> = c
        .prepare(
            "SELECT r.run_id, r.status, s.item_count FROM bench_runs r
             JOIN bench_corpus_snapshots s ON s.snapshot_id = r.snapshot_id
             WHERE s.corpus_id = 'fixtures:reference-clips' ORDER BY r.created_at_ms",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    checks.push(check(
        "two_runs_completed",
        runs.len() == 2 && runs.iter().all(|r| r.1 == "completed" && r.2 >= 2),
        format!("{runs:?}"),
    ));
    let attempts: Vec<(String, String, String, String, i64)> = c
        .prepare(
            "SELECT a.run_id, a.model_id, a.cleanup_style, a.status,
                    (SELECT count(*) FROM bench_take_results t WHERE t.attempt_id = a.attempt_id)
             FROM bench_attempts a JOIN bench_runs r ON r.run_id = a.run_id
             ORDER BY r.created_at_ms, a.candidate_ordinal",
        )?
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<Result<_, _>>()?;
    let items = runs.first().map_or(0, |r| r.2);
    checks.push(check(
        "every_attempt_completed_with_all_units",
        attempts.len() >= 2
            && attempts.iter().all(|a| a.3 == "completed" && a.4 == items)
            && attempts.iter().any(|a| a.2 == "light")
            && attempts.iter().any(|a| a.2 == "off"),
        format!("{attempts:?}"),
    ));

    // The export: three files for the first run, the CSV holding exactly its stored rows.
    let files: Vec<String> = std::fs::read_dir(&exports)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    let has = |suffix: &str| files.iter().find(|f| f.ends_with(suffix)).cloned();
    let (md, csv, sc) = (has(".md"), has("-takes.csv"), has("-scorecard.csv"));
    checks.push(check(
        "export_files_exist",
        md.is_some() && csv.is_some() && sc.is_some() && files.len() == 3,
        format!("{files:?}"),
    ));
    let first = runs.first().map(|r| r.0.clone()).unwrap_or_default();
    let csv_text = csv
        .map(|f| std::fs::read_to_string(exports.join(f)).unwrap_or_default())
        .unwrap_or_default();
    let mut rdr = csv_text.lines();
    let header: Vec<&str> = rdr.next().unwrap_or("").split(',').collect();
    let col = |name: &str| header.iter().position(|h| *h == name);
    let stored: Vec<StoredUnit> = c
        .prepare(
            "SELECT t.attempt_id, t.snapshot_ordinal, t.pass_index, t.wer, t.ner_score
             FROM bench_take_results t JOIN bench_attempts a ON a.attempt_id = t.attempt_id
             WHERE a.run_id = ?1 ORDER BY a.candidate_ordinal, t.snapshot_ordinal, t.pass_index",
        )?
        .query_map([&first], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<Result<_, _>>()?;
    // Dictated text can hold commas; the leading numeric columns never do.
    let rows: Vec<Vec<&str>> = csv_text
        .lines()
        .skip(1)
        .map(|l| l.split(',').collect())
        .collect();
    let num = |v: &str| (!v.is_empty()).then(|| v.parse::<f64>().ok()).flatten();
    let matches = rows.len() == stored.len()
        && rows.iter().zip(&stored).all(|(r, s)| {
            let get = |n: &str| col(n).and_then(|i| r.get(i).copied()).unwrap_or("");
            get("run_id") == first
                && get("attempt_id") == s.0
                && get("snapshot_ordinal") == s.1.to_string()
                && get("pass_index") == s.2.to_string()
                && num(get("wer")) == s.3
                && num(get("ner_score")) == s.4
        });
    checks.push(check(
        "export_csv_matches_store",
        matches && !stored.is_empty(),
        format!(
            "{} csv rows, {} stored rows for run {first}",
            rows.len(),
            stored.len()
        ),
    ));
    let md_text = md
        .map(|f| std::fs::read_to_string(exports.join(f)).unwrap_or_default())
        .unwrap_or_default();
    let models: Vec<&str> = attempts
        .iter()
        .filter(|a| a.0 == first)
        .map(|a| a.1.as_str())
        .collect();
    checks.push(check(
        "export_markdown_names_run_and_models",
        md_text.contains(&first) && models.iter().all(|m| md_text.contains(m)),
        format!("{} bytes, models {models:?}", md_text.len()),
    ));
    resume_after_kill(s, dir, app, checks)?;
    let idle_line = menu(s, "line")?;
    checks.push(check(
        "menu_line_gone_after_runs",
        idle_line.is_none(),
        format!("{idle_line:?}"),
    ));
    let _ = Command::new("screencapture")
        .args(["-x", "-C"])
        .arg(dir.join("after.png"))
        .status();
    Ok(())
}

/// `{"menu": action}` through the harness; returns the bench status line it reports.
fn menu(s: &mut Session, action: &str) -> Result<Option<String>> {
    s.send(&json!({ "menu": action }))?;
    let r = s.until("menu reply", |v| v["menu"] == action)?;
    Ok(r["reply"]["line"].as_str().map(str::to_owned))
}

/// `bench N/M`, then optional ` · …` parts (13 §3.4).
fn bench_line(l: &str) -> bool {
    let Some(rest) = l.strip_prefix("bench ") else {
        return false;
    };
    let head = rest.split(" · ").next().unwrap_or("");
    head.split_once('/')
        .is_some_and(|(a, b)| a.parse::<u32>().is_ok() && b.parse::<u32>().is_ok())
}

/// One stored unit's key and commit time.
type UnitKey = (String, i64, i64, i64);

fn units_of(run: &str) -> Result<Vec<UnitKey>> {
    let c = rusqlite::Connection::open_with_flags(
        run_db(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    c.busy_timeout(Duration::from_secs(5))?;
    let rows = c
        .prepare(
            "SELECT t.attempt_id, t.snapshot_ordinal, t.pass_index, t.completed_at_ms
             FROM bench_take_results t JOIN bench_attempts a ON a.attempt_id = t.attempt_id
             WHERE a.run_id = ?1 ORDER BY a.candidate_ordinal, t.snapshot_ordinal, t.pass_index",
        )?
        .query_map([run], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    Ok(rows)
}

fn run_status(run: &str) -> Result<String> {
    let c = rusqlite::Connection::open_with_flags(
        run_db(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    c.busy_timeout(Duration::from_secs(5))?;
    Ok(c.query_row(
        "SELECT status FROM bench_runs WHERE run_id = ?1",
        [run],
        |r| r.get(0),
    )?)
}

/// 09 resume (ADR-0XX bench resume): a run started over IPC, the agent killed (`-9`) after
/// a few units, relaunched: the run resumes on its own, the units from before the kill stay
/// exactly as stored, it completes with every unit once, and nothing is pasted.
fn resume_after_kill(
    s: &mut Session,
    dir: &Path,
    app: &Path,
    checks: &mut Vec<Check>,
) -> Result<()> {
    use parliq_ipc::bench::{BenchCandidate, BenchSpec, REFERENCE_CLIPS};
    use parliq_ipc::{IpcRequest, IpcResponse, Page};
    let sock = crate::ipc::socket_path(parliq_core::Profile::Dev)?;
    let mut ipc = crate::ipc::IpcClient::connect(&sock, Duration::from_secs(15))?;
    let models = match ipc.call(IpcRequest::ListBenchCorpora {
        page: Page {
            cursor: None,
            limit: 50,
        },
    })? {
        IpcResponse::Corpora(c) => c.models,
        other => anyhow::bail!("ListBenchCorpora: {other:?}"),
    };
    let passes = 3u16;
    let spec = BenchSpec {
        corpus: REFERENCE_CLIPS.into(),
        filter: Default::default(),
        candidates: models
            .iter()
            .map(|m| BenchCandidate {
                model: m.id.clone(),
                cleanup: None,
                lists: None,
            })
            .collect(),
        passes,
        timing: parliq_ipc::worker::TimingMode::Background,
    };
    let run = match ipc.call(IpcRequest::StartBench { spec })? {
        IpcResponse::BenchAccepted { run } => run,
        other => anyhow::bail!("StartBench: {other:?}"),
    };
    drop(ipc);
    let t0 = std::time::Instant::now();
    while units_of(&run)?.len() < 2 && t0.elapsed() < Duration::from_secs(180) {
        std::thread::sleep(Duration::from_millis(100));
    }
    kill_agent();
    let before = units_of(&run)?;
    let killed_status = run_status(&run)?;
    checks.push(check(
        "resume_killed_mid_run",
        before.len() >= 2 && killed_status == "running",
        format!("{} units stored, run {killed_status}", before.len()),
    ));
    let alog_from = agent_log().len();
    launch(app)?;
    // The earlier take's events stay for the scenario's HUD-order check.
    let earlier = std::mem::take(&mut s.events);
    *s = Session::connect(&dir.join("events-after-resume.jsonl"))?;
    // The agent waits 5 s after launch, then resumes; the menu shows the line again.
    std::thread::sleep(Duration::from_secs(9));
    let line = menu(s, "open")?;
    std::thread::sleep(Duration::from_millis(2500));
    menu(s, "close")?;
    let resumed_from = line
        .as_deref()
        .and_then(|l| l.strip_prefix("bench "))
        .and_then(|l| l.split('/').next())
        .and_then(|n| n.parse::<usize>().ok());
    checks.push(check(
        "menu_shows_resumed_bench_line",
        line.as_deref().is_some_and(bench_line) && resumed_from >= Some(before.len()),
        format!("{line:?} after {} stored units", before.len()),
    ));
    let t0 = std::time::Instant::now();
    let mut status = run_status(&run)?;
    while matches!(status.as_str(), "queued" | "running" | "paused")
        && t0.elapsed() < Duration::from_secs(900)
    {
        std::thread::sleep(Duration::from_millis(500));
        status = run_status(&run)?;
    }
    let after = units_of(&run)?;
    let items: i64 = rusqlite::Connection::open_with_flags(
        run_db(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?
    .query_row(
        "SELECT s.item_count FROM bench_runs r
         JOIN bench_corpus_snapshots s ON s.snapshot_id = r.snapshot_id WHERE r.run_id = ?1",
        [&run],
        |r| r.get(0),
    )?;
    let expected = models.len() * passes as usize * items as usize;
    checks.push(check(
        "resumed_run_completed_every_unit_once",
        status == "completed" && after.len() == expected,
        format!("run {status}, {} units of {expected}", after.len()),
    ));
    let kept = before.iter().all(|b| after.contains(b));
    checks.push(check(
        "resume_kept_units_from_before_the_kill",
        kept && !before.is_empty(),
        format!(
            "{} units from before the kill, all unchanged: {kept}",
            before.len()
        ),
    ));
    let alog = agent_log();
    let alog = &alog[alog_from.min(alog.len())..];
    let resumed: Vec<&str> = alog
        .lines()
        .filter(|l| l.contains("labs: bench resumed"))
        .map(str::trim)
        .collect();
    checks.push(check(
        "agent_resumed_the_run",
        resumed.iter().any(|l| l.contains(&run)),
        resumed.join(" | "),
    ));
    // A bench never delivers: no take, nothing pasted after the relaunch.
    let takes: Vec<&serde_json::Value> = s
        .events
        .iter()
        .filter(|e| e.get("take").is_some())
        .collect();
    checks.push(check(
        "nothing_pasted_after_resume",
        takes.is_empty(),
        format!("{} takes after the relaunch", takes.len()),
    ));
    let later = std::mem::replace(&mut s.events, earlier);
    s.events.extend(later);
    Ok(())
}
