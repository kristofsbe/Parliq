//! M6b e2e scenarios (14 M6b, 13 §2.5 and §2.7–2.9): the floating editor as the draft
//! surface, recovery into the editor, and realtime parity. A child of `e2e`, so it shares
//! its harness helpers.

use super::{
    Check, Session, check, clipboard, close_textedit, held_take, kill_agent, launch, play, run_db,
    say_fixture, words,
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

/// Waits for the editor's next event of `kind` (`visible`, `saved`, `snapshot`, …).
fn editor(s: &mut Session, kind: &str) -> Result<Value> {
    let v = s.until(&format!("editor {kind}"), |v| {
        v["editor"].get(kind).is_some()
    })?;
    Ok(v["editor"][kind].clone())
}

/// The editor's state as it reports it (`{"editor":"report"}`).
fn snapshot(s: &mut Session) -> Result<Value> {
    s.send(&json!({ "editor": "report" }))?;
    editor(s, "snapshot")
}

/// The outcome lines the HUD showed for a gesture.
fn status_lines(events: &[Value], gesture: &Value) -> Vec<String> {
    events
        .iter()
        .filter(|e| e["hud"] == "done" && &e["gesture"] == gesture)
        .filter_map(|e| e["status"].as_str().map(str::to_owned))
        .collect()
}

/// `editor-draft` (13 §2.7, §2.8; AC-7.1, AC-8.2, AC-8.3): a take into a secure field is kept
/// as a draft and lands in the floating editor without focus, nothing posted; `⌘⇧C` copies
/// it; editor mode then adds a take at the editor's caret (nothing posted), and `⌘↩` sends
/// the whole draft to its destination, where the target app records it.
pub(super) fn editor_draft(
    s: &mut Session,
    root: &Path,
    dir: &Path,
    checks: &mut Vec<Check>,
    takes: &mut Vec<Value>,
) -> Result<String> {
    let hello = root.join("fixtures/e2e/hello.wav");
    let target = crate::perf::build_target_app(root)?;
    let secure_log = dir.join("target-secure.jsonl");
    crate::perf::launch_target_with(&target, &secure_log, &["--secure"])?;
    std::thread::sleep(Duration::from_millis(800));
    let t = held_take(s, &hello, true, 0)?;
    checks.push(check(
        "kept_as_draft_secure_field",
        t["outcome"] == "draft" && t["reason"] == "secure_field",
        format!("{} {}", t["outcome"], t["reason"]),
    ));
    checks.push(check(
        "draft_went_to_editor",
        t["editor"] == "draft",
        t["editor"].to_string(),
    ));
    let lines = status_lines(&s.events, &t["gesture"]);
    checks.push(check(
        "hud_kept_as_draft_secure_field",
        lines.iter().any(|l| l == "secure field · kept as draft"),
        format!("{lines:?}"),
    ));
    let text = t["text"].as_str().unwrap_or_default().to_owned();
    let snap = snapshot(s)?;
    checks.push(check(
        "editor_shows_draft",
        snap["visible"] == true && snap["text"] == text.as_str() && !text.is_empty(),
        snap.to_string(),
    ));
    checks.push(check(
        "editor_destination_is_target",
        snap["destination"]["bundle_id"]
            .as_str()
            .is_some_and(|b| b.contains("parliq") && b.contains("target")),
        snap["destination"].to_string(),
    ));
    let (changes, _) = crate::perf::read_target(&secure_log);
    checks.push(check(
        "nothing_posted_to_secure_field",
        changes.is_empty(),
        format!("{} changes", changes.len()),
    ));
    // The editor's autosave holds the draft (02b drafts, reason `editor`).
    std::thread::sleep(Duration::from_millis(800));
    let rows = sqlite_json(
        "SELECT d.reason AS reason, r.text AS text FROM drafts d \
         JOIN draft_revisions r ON r.draft_id = d.id AND r.revision = d.head_revision \
         WHERE d.discarded_at_ms IS NULL ORDER BY d.updated_at_ms DESC",
    );
    checks.push(check(
        "editor_draft_autosaved",
        rows.iter()
            .any(|r| r["reason"] == "editor" && r["text"] == text.as_str()),
        serde_json::to_string(&rows).unwrap_or_default(),
    ));
    // ⌘⇧C: copy all (a user-directed clipboard write).
    s.send(&json!({ "editor": "copy" }))?;
    editor(s, "copied")?;
    std::thread::sleep(Duration::from_millis(300));
    let board = clipboard();
    checks.push(check(
        "copy_all_to_clipboard",
        board == text,
        format!("{board:?}"),
    ));
    takes.push(t);
    crate::perf::quit_target();

    // Editor mode, destination = the (non-secure) target in front.
    let log = dir.join("target.jsonl");
    crate::perf::launch_target(&target, &log)?;
    std::thread::sleep(Duration::from_millis(800));
    s.send(&json!({ "output": { "editor_mode": true } }))?;
    s.until("editor mode on", |v| v["output"]["editor_mode"] == true)?;
    let t = held_take(s, &hello, true, 0)?;
    checks.push(check(
        "editor_mode_take_in_editor",
        t["editor"] == "mode" && t["outcome"] == "draft",
        format!("{} {}", t["editor"], t["outcome"]),
    ));
    let lines = status_lines(&s.events, &t["gesture"]);
    checks.push(check(
        "hud_in_editor",
        lines.iter().any(|l| l.starts_with("✎ in editor")),
        format!("{lines:?}"),
    ));
    let snap = snapshot(s)?;
    let doc = snap["text"].as_str().unwrap_or_default().to_owned();
    let second = t["text"].as_str().unwrap_or_default().trim().to_owned();
    // 13 §2.8 step 3: joined at the caret with the editor's own text (one space, S9).
    checks.push(check(
        "editor_mode_joins_at_caret",
        doc == format!("{text} {second}") && !second.is_empty(),
        format!("{doc:?}"),
    ));
    let (changes, _) = crate::perf::read_target(&log);
    checks.push(check(
        "editor_mode_posts_nothing",
        changes.is_empty(),
        format!("{} changes", changes.len()),
    ));
    takes.push(t);
    // ⌘↩ Send: activate the destination (already in front), deliver, verify.
    crate::perf::focus_target(&target);
    s.send(&json!({ "editor": "send" }))?;
    let sent = s.until("editor send result", |v| v.get("sent").is_some())?;
    checks.push(check(
        "send_inserted",
        sent["sent"]["outcome"] == "inserted",
        sent["sent"].to_string(),
    ));
    std::thread::sleep(Duration::from_millis(800));
    let (changes, _) = crate::perf::read_target(&log);
    let pasted: Vec<&str> = changes.iter().map(|c| c.inserted.as_str()).collect();
    checks.push(check(
        "send_delivers_editor_text",
        pasted.len() == 1 && pasted[0] == doc,
        format!("{pasted:?}"),
    ));
    let snap = snapshot(s)?;
    checks.push(check(
        "editor_new_draft_after_send",
        snap["text"] == "" && snap["visible"] == false,
        snap.to_string(),
    ));
    s.send(&json!({ "output": { "editor_mode": false } }))?;
    crate::perf::quit_target();
    // The Send's clipboard lease restored what Copy put there.
    Ok(text)
}

/// `editor-recover` (13 §2.5, AC-21.2, AC-5.3): killed mid-take, the relaunched agent offers
/// the recovered take in the editor and pastes nothing; then a take cancelled with Esc is
/// recovered with ⌃⌥Z into the same editor draft.
pub(super) fn editor_recover(
    s: &mut Session,
    app: &Path,
    root: &Path,
    dir: &Path,
    checks: &mut Vec<Check>,
) -> Result<()> {
    let hello = root.join("fixtures/e2e/hello.wav");
    let target = crate::perf::build_target_app(root)?;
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
    kill_agent();
    let before = crate::perf::read_target(&log).0.len();
    launch(app)?;
    *s = Session::connect(&dir.join("events-after-restart.jsonl"))?;
    let rec = s.until("recovered drafts", |v| v.get("recovered").is_some())?;
    let recovered = rec["recovered"]["texts"][0]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    checks.push(check(
        "recovered_text",
        words(&recovered) == ["hello", "world"],
        rec["recovered"].to_string(),
    ));
    // The editor's own `visible` line may predate this connection; ask it instead.
    let snap = snapshot(s)?;
    checks.push(check(
        "recovered_offered_in_editor",
        snap["visible"] == true
            && snap["text"]
                .as_str()
                .is_some_and(|t| t.trim() == recovered.trim()),
        snap.to_string(),
    ));
    // Give a wrong auto-paste every chance to show up before checking.
    std::thread::sleep(Duration::from_secs(3));
    let after = crate::perf::read_target(&log).0.len();
    checks.push(check(
        "nothing_pasted_on_restart",
        after == before,
        format!("target changes {before} before the restart, {after} after"),
    ));

    // Esc on an accepted take, then ⌃⌥Z: transcribed into the editor, never pasted.
    crate::perf::focus_target(&target);
    std::thread::sleep(Duration::from_secs(2));
    s.edge("down")?;
    s.hud("listening")?;
    let player = play(&hello)?;
    ensure!(
        player.wait_with_output()?.status.success(),
        "fixture playback failed"
    );
    std::thread::sleep(Duration::from_millis(300));
    s.edge("esc")?;
    let done = s.until("cancelled outcome", |v| v["hud"] == "done")?;
    checks.push(check(
        "hud_cancelled_offers_recover",
        done["status"] == "cancelled · ⌃⌥Z recover",
        done["status"].to_string(),
    ));
    s.edge("recover")?;
    let saved = s.until("recovered cancel saved", |v| {
        v["editor"]["saved"]["text"]
            .as_str()
            .is_some_and(|t| words(t).len() >= 4)
    })?;
    let doc = saved["editor"]["saved"]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    checks.push(check(
        "cancelled_take_recovered_into_editor",
        words(&doc) == ["hello", "world", "hello", "world"],
        format!("{doc:?}"),
    ));
    std::thread::sleep(Duration::from_secs(1));
    let end = crate::perf::read_target(&log).0.len();
    checks.push(check(
        "nothing_pasted_on_recover",
        end == before,
        format!("target changes {before} at the start, {end} at the end"),
    ));
    crate::perf::quit_target();
    Ok(())
}

/// `realtime-parity` (13 §2.9, AC-9.2, 05 §1): the same fixture three times, realtime off,
/// on, off. With RT on the HUD shows live text (previews reach the HUD); the delivered text
/// and the engine's raw text are byte-identical across all three.
pub(super) fn realtime_parity(
    s: &mut Session,
    root: &Path,
    checks: &mut Vec<Check>,
    takes: &mut Vec<Value>,
) -> Result<()> {
    // A pause-segmented model (ADR-109) previews once per finished segment, and the 5 s
    // script has no pause long enough to cut; the 30 s one has several.
    let segmented = crate::e2e::agent_model()
        .and_then(|id| parliq_core::ModelId::new(id).ok())
        .and_then(|id| parliq_store::models::catalog::get(&id))
        .is_some_and(|m| m.adapter_id == "transcribe-cpp-gguf");
    let (wav, _, sha) = say_fixture(root, if segmented { "30s" } else { "5s" })?;
    let run = |s: &mut Session, rt: bool| -> Result<(Value, usize, Vec<Value>)> {
        s.send(&json!({ "output": { "realtime": rt } }))?;
        std::thread::sleep(Duration::from_millis(1_500));
        let from = s.events.len();
        let t = held_take(s, &wav, true, 0)?;
        let previews = s.events[from..]
            .iter()
            .filter(|e| e.get("preview").is_some())
            .count();
        Ok((t, previews, s.events[from..].to_vec()))
    };
    let (a, pa, ea) = run(s, false)?;
    let (b, pb, eb) = run(s, true)?;
    let (c, pc, ec) = run(s, false)?;
    // 13 §2.9 step 4: with RT on, the final text (cleaned: it differs from the live raw
    // text) holds the bubble for 600 ms before the outcome line; never with RT off.
    let beat = |events: &[Value], t: &Value| {
        events
            .iter()
            .find(|e| e["final_beat"]["gesture"] == t["gesture"])
            .cloned()
    };
    let done_at = |events: &[Value], t: &Value| {
        events
            .iter()
            .find(|e| e["hud"] == "done" && e["gesture"] == t["gesture"])
            .and_then(|e| e["t_ns"].as_u64())
    };
    let bb = beat(&eb, &b);
    let gap_ms = match (&bb, done_at(&eb, &b)) {
        (Some(x), Some(done)) => x["t_ns"]
            .as_u64()
            .map(|t| done.saturating_sub(t) as f64 / 1e6),
        _ => None,
    };
    checks.push(check(
        "final_text_beat_600ms",
        bb.as_ref()
            .is_some_and(|x| x["final_beat"]["text"] == b["text"].as_str().unwrap_or("").trim())
            && gap_ms.is_some_and(|g| (580.0..1_500.0).contains(&g)),
        format!(
            "beat {:?}, beat → outcome line {gap_ms:?} ms",
            bb.map(|x| x["final_beat"].clone())
        ),
    ));
    checks.push(check(
        "no_beat_without_rt",
        beat(&ea, &a).is_none() && beat(&ec, &c).is_none(),
        "",
    ));
    // The beat starts after the take settled (its report follows the delivery): the paste
    // never waits for the display.
    let take_at = eb.iter().position(|e| e["take"]["gesture"] == b["gesture"]);
    let beat_at = eb
        .iter()
        .position(|e| e["final_beat"]["gesture"] == b["gesture"]);
    checks.push(check(
        "beat_after_delivery",
        b["outcome"] == "inserted" && matches!((take_at, beat_at), (Some(t), Some(x)) if t < x),
        format!(
            "take event #{take_at:?}, beat #{beat_at:?}, {}",
            b["outcome"]
        ),
    ));
    checks.push(check(
        "previews_only_with_rt",
        pa == 0 && pc == 0 && pb >= 2 && b["previews"].as_u64().unwrap_or(0) >= 2,
        format!("off {pa}, on {pb} (take says {}), off {pc}", b["previews"]),
    ));
    let same = |x: &Value, y: &Value| x["text"] == y["text"] && x["raw_text"] == y["raw_text"];
    // Each play is captured afresh (take lengths differ by thousands of samples), and a
    // pause-segmented model's cuts follow the take's own samples, so its punctuation at a
    // cut can differ between plays whatever RT does. For those models the three plays must
    // agree word for word; byte identity for the same samples is `segmented.rs`'s
    // live/batch parity test and the worker's re-run path (ADR-109 "pause segmentation").
    let lengths = format!(
        "{} / {} / {} samples",
        a["audio_samples"], b["audio_samples"], c["audio_samples"]
    );
    let (name, ok) = if segmented {
        let w = |t: &Value| words(t["text"].as_str().unwrap_or_default());
        (
            "delivered_words_identical",
            w(&a) == w(&b) && w(&b) == w(&c),
        )
    } else {
        (
            "delivered_text_byte_identical",
            same(&a, &b) && same(&b, &c),
        )
    };
    checks.push(check(
        name,
        ok && a["text"].as_str().is_some_and(|t| !t.is_empty()),
        format!(
            "off {:?} | on {:?} | off {:?} ({lengths}; wav sha256 {sha})",
            a["text"], b["text"], c["text"]
        ),
    ));
    checks.push(check(
        "all_inserted",
        [&a, &b, &c].iter().all(|t| t["outcome"] == "inserted"),
        format!("{} {} {}", a["outcome"], b["outcome"], c["outcome"]),
    ));
    takes.extend([a, b, c]);
    Ok(())
}

/// The newest editor Send attempt's target app in the run's History.
fn last_send_target() -> Option<String> {
    sqlite_json(
        "SELECT target_bundle_id AS bundle FROM delivery_attempts \
         WHERE source = 'send' ORDER BY created_at_ms DESC LIMIT 1",
    )
    .first()
    .and_then(|r| r["bundle"].as_str().map(str::to_owned))
}

fn screenshot(dir: &Path, name: &str) {
    let _ = std::process::Command::new("screencapture")
        .args(["-x", "-C"])
        .arg(dir.join(name))
        .status();
}

/// `editor-picker` (13 §3.2 `→ app ▾`, §2.8 `⌘↩`; AC-8.3): editor mode freezes the target
/// as the destination; the title's picker lists the running apps (TextEdit and the target,
/// never Parliq); picking TextEdit makes Send activate and deliver there, not to the
/// target. Then, with TextEdit quit, a Send to it fails activation: the draft stays, the
/// picker opens by itself, and picking the target delivers the draft there exactly once.
pub(super) fn editor_picker(
    s: &mut Session,
    root: &Path,
    dir: &Path,
    checks: &mut Vec<Check>,
    takes: &mut Vec<Value>,
) -> Result<()> {
    let hello = root.join("fixtures/e2e/hello.wav");
    let target = crate::perf::build_target_app(root)?;
    let log = dir.join("target.jsonl");
    // TextEdit is open (the runner opened it); the target comes in front of it.
    crate::perf::launch_target(&target, &log)?;
    std::thread::sleep(Duration::from_millis(800));
    s.send(&json!({ "output": { "editor_mode": true } }))?;
    s.until("editor mode on", |v| v["output"]["editor_mode"] == true)?;
    let t = held_take(s, &hello, true, 0)?;
    let first = t["text"].as_str().unwrap_or_default().trim().to_owned();
    checks.push(check(
        "take_in_editor",
        t["editor"] == "mode" && !first.is_empty(),
        format!("{} {:?}", t["editor"], first),
    ));
    takes.push(t);
    let snap = snapshot(s)?;
    let target_bundle = snap["destination"]["bundle_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    checks.push(check(
        "destination_frozen_target",
        target_bundle.contains("parliq") && target_bundle.contains("target"),
        snap["destination"].to_string(),
    ));

    // The title's `→ app ▾` opens the running-apps list.
    s.send(&json!({ "editor": "picker" }))?;
    std::thread::sleep(Duration::from_millis(600));
    let snap = snapshot(s)?;
    let listed: Vec<String> = snap["picker"]
        .as_array()
        .map(|l| {
            l.iter()
                .filter_map(|b| b.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    checks.push(check(
        "picker_lists_running_apps",
        listed.iter().any(|b| b == "com.apple.TextEdit")
            && listed.contains(&target_bundle)
            && !listed.iter().any(|b| b.starts_with("app.parliq.agent")),
        format!("{listed:?}"),
    ));
    screenshot(dir, "editor-picker.png");
    std::thread::sleep(Duration::from_millis(1_500));
    s.send(&json!({ "editor": "pick", "bundle": "com.apple.TextEdit" }))?;
    let picked = editor(s, "destination")?;
    let snap = snapshot(s)?;
    checks.push(check(
        "picked_textedit",
        picked["bundle_id"] == "com.apple.TextEdit"
            && snap["destination"]["bundle_id"] == "com.apple.TextEdit"
            && snap["picker"].is_null(),
        format!("{picked} {}", snap["destination"]),
    ));
    std::thread::sleep(Duration::from_millis(1_000));
    screenshot(dir, "editor-picked.png");

    // ⌘↩: TextEdit is activated (the one activation Parliq performs) and receives the draft.
    s.send(&json!({ "editor": "send" }))?;
    let sent = s.until("editor send result", |v| v.get("sent").is_some())?;
    std::thread::sleep(Duration::from_millis(800));
    let (changes, _) = crate::perf::read_target(&log);
    checks.push(check(
        "send_went_to_picked_app",
        matches!(
            sent["sent"]["outcome"].as_str(),
            Some("inserted" | "unconfirmed")
        ) && last_send_target().as_deref() == Some("com.apple.TextEdit"),
        format!("{} → {:?}", sent["sent"], last_send_target()),
    ));
    checks.push(check(
        "target_not_sent_to",
        changes.is_empty(),
        format!("{} target changes", changes.len()),
    ));
    std::thread::sleep(Duration::from_millis(1_000));
    screenshot(dir, "editor-picker-sent.png");

    // A Send whose activation fails keeps the draft and opens the picker (13 §2.8).
    close_textedit();
    std::thread::sleep(Duration::from_millis(1_000));
    crate::perf::focus_target(&target);
    let t = held_take(s, &hello, true, 0)?;
    let second = t["text"].as_str().unwrap_or_default().trim().to_owned();
    takes.push(t);
    let snap = snapshot(s)?;
    checks.push(check(
        "pick_holds_for_later_takes",
        snap["destination"]["bundle_id"] == "com.apple.TextEdit",
        snap["destination"].to_string(),
    ));
    s.send(&json!({ "editor": "send" }))?;
    let sent = s.until("editor send result", |v| v.get("sent").is_some())?;
    std::thread::sleep(Duration::from_millis(1_000));
    let snap = snapshot(s)?;
    let listed: Vec<String> = snap["picker"]
        .as_array()
        .map(|l| {
            l.iter()
                .filter_map(|b| b.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    checks.push(check(
        "failed_send_keeps_draft_and_opens_picker",
        sent["sent"]["outcome"]
            .as_str()
            .is_some_and(|o| o.starts_with("failed"))
            && snap["visible"] == true
            && snap["text"].as_str().is_some_and(|x| x.trim() == second)
            && listed.contains(&target_bundle),
        format!("{} · {}", sent["sent"], snap),
    ));
    screenshot(dir, "editor-picker-after-failed-send.png");
    std::thread::sleep(Duration::from_millis(1_500));
    s.send(&json!({ "editor": "pick", "bundle": target_bundle }))?;
    editor(s, "destination")?;
    s.send(&json!({ "editor": "send" }))?;
    let sent = s.until("editor send result", |v| v.get("sent").is_some())?;
    std::thread::sleep(Duration::from_millis(800));
    let (changes, _) = crate::perf::read_target(&log);
    let pasted: Vec<&str> = changes.iter().map(|c| c.inserted.as_str()).collect();
    checks.push(check(
        "repicked_target_gets_draft_once",
        sent["sent"]["outcome"] == "inserted" && pasted.len() == 1 && pasted[0].trim() == second,
        format!("{} {pasted:?}", sent["sent"]),
    ));
    s.send(&json!({ "output": { "editor_mode": false } }))?;
    crate::perf::quit_target();
    Ok(())
}

/// `editor-preview` (13 §3.2, §2.8 step 2; AC-8.6, AC-9.2): with editor mode and realtime
/// on, the live preview is drawn at the editor's caret (after the text already there, not
/// on a line under it), it's never in the document or its autosave, and the take inserted
/// at the end is byte-identical to the same fixture dictated with realtime off.
pub(super) fn editor_preview(
    s: &mut Session,
    root: &Path,
    dir: &Path,
    checks: &mut Vec<Check>,
    takes: &mut Vec<Value>,
) -> Result<()> {
    let (wav, _, sha) = say_fixture(root, "5s")?;
    let target = crate::perf::build_target_app(root)?;
    let log = dir.join("target.jsonl");
    crate::perf::launch_target(&target, &log)?;
    std::thread::sleep(Duration::from_millis(800));
    s.send(&json!({ "output": { "editor_mode": true, "realtime": false } }))?;
    s.until("editor mode on", |v| v["output"]["editor_mode"] == true)?;
    std::thread::sleep(Duration::from_millis(1_000));
    // Take A, realtime off: the editor's first paragraph, so the caret moves past it.
    let a = held_take(s, &wav, true, 0)?;
    let doc_a = snapshot(s)?["text"].as_str().unwrap_or_default().to_owned();

    s.send(&json!({ "output": { "realtime": true } }))?;
    s.until("realtime on", |v| v["output"]["realtime"] == true)?;
    std::thread::sleep(Duration::from_millis(1_500));
    let from = s.events.len();
    s.edge("down")?;
    s.hud("listening")?;
    let player = play(&wav)?;
    std::thread::sleep(Duration::from_millis(3_200));
    let mid = snapshot(s)?;
    screenshot(dir, "editor-preview-caret.png");
    ensure!(
        player.wait_with_output()?.status.success(),
        "fixture playback failed"
    );
    std::thread::sleep(Duration::from_millis(300));
    s.edge("up")?;
    let b = s.take()?;
    s.hud("hidden")?;
    let at = mid["preview_at"].as_array().map(|p| {
        (
            p.first().and_then(Value::as_f64).unwrap_or(-1.0),
            p.get(1).and_then(Value::as_f64).unwrap_or(-1.0),
        )
    });
    checks.push(check(
        "preview_drawn_at_caret",
        mid["preview"].is_object()
            && at.is_some_and(|(x, y)| (24.0..500.0).contains(&x) && (24.0..300.0).contains(&y)),
        format!(
            "preview_at {:?} preview {}",
            mid["preview_at"], mid["preview"]
        ),
    ));
    // The caret sits after take A's text, so the preview isn't at the text's first glyph.
    checks.push(check(
        "preview_follows_the_caret",
        at.is_some_and(|(x, y)| x > 40.0 || y > 40.0),
        format!("{at:?}"),
    ));
    checks.push(check(
        "preview_not_in_document",
        mid["text"].as_str() == Some(doc_a.as_str()),
        format!("{:?} vs {doc_a:?}", mid["text"]),
    ));
    let saved_mid = s.events[from..]
        .iter()
        .take_while(|e| e.get("take").is_none())
        .filter(|e| e["editor"].get("saved").is_some())
        .count();
    checks.push(check(
        "preview_never_autosaved",
        saved_mid == 0,
        format!("{saved_mid} saves during the take"),
    ));
    let doc = snapshot(s)?["text"].as_str().unwrap_or_default().to_owned();
    // B is cleaned against the editor's text before the caret, so S9 gives it its joining
    // space; apart from that the words are the same bytes, and the engine's raw text too.
    let trim = |t: &Value| t["text"].as_str().unwrap_or_default().trim().to_owned();
    let same = trim(&a) == trim(&b) && a["raw_text"] == b["raw_text"];
    checks.push(check(
        "take_text_identical_rt_on_off",
        same && a["text"].as_str().is_some_and(|t| !t.is_empty()),
        format!(
            "off {:?} | on {:?} (wav sha256 {sha})",
            a["text"], b["text"]
        ),
    ));
    checks.push(check(
        "inserted_at_caret_after_preview",
        doc == format!(
            "{} {}",
            doc_a,
            b["text"].as_str().unwrap_or_default().trim()
        ),
        format!("{doc:?}"),
    ));
    // The preview showed the separator the insertion added between take A's text and B
    // (13 §3.2: the preview reads as the text will; it once read `Thanks.Please`).
    let inserted = doc.strip_prefix(doc_a.as_str()).unwrap_or_default();
    let inserted_lead = &inserted[..inserted.len() - inserted.trim_start().len()];
    checks.push(check(
        "preview_separator_matches_insert",
        mid["preview_lead"].as_str() == Some(inserted_lead) && !doc_a.is_empty(),
        format!(
            "preview lead {:?}, inserted lead {inserted_lead:?}",
            mid["preview_lead"]
        ),
    ));
    let (changes, _) = crate::perf::read_target(&log);
    checks.push(check(
        "nothing_posted",
        changes.is_empty(),
        format!("{} changes", changes.len()),
    ));
    takes.extend([a, b]);
    s.send(&json!({ "output": { "editor_mode": false, "realtime": false } }))?;
    crate::perf::quit_target();
    Ok(())
}

/// Rows of a read-only query on the run's History, as JSON objects.
fn sqlite_json(q: &str) -> Vec<Value> {
    let db = run_db().to_string_lossy().into_owned();
    std::process::Command::new("sqlite3")
        .args(["-readonly", "-json", &db, q])
        .output()
        .ok()
        .and_then(|o| serde_json::from_slice(&o.stdout).ok())
        .unwrap_or_default()
}
