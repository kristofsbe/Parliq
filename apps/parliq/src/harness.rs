//! The e2e control socket (08 · End-to-end harness), compiled only with `dev-harness`.
//!
//! A Unix socket that accepts JSON lines `{"edge":"down"}` / `{"edge":"up"}` /
//! `{"edge":"esc"}` / `{"edge":"chord"}` / `{"edge":"paste_last"}` and injects them as `EdgeSource::Harness` edges (never physical key
//! timing); `{"edge":"quit"}` runs the menu's Quit drain and `{"studio":"open"}` the menu's Open Studio
//! (`"args"` go to a fresh Studio, e.g. `--harness-script`). It streams the coordinator's HUD phases and finished takes back to every
//! connected client as JSON lines. `{"pressure":"warn"|"critical"|"normal"}` injects a
//! memory-pressure event (08 acceptance 4) the way the dispatch source would; engine
//! residency changes stream back as `{"engine":"parked",…}`, the input unit as
//! `{"mic":true|false}`, and each applied settings revision as `{"settings":N}`.
//! `{"hud":"stats"}` answers `{"hud_stats":{"renderer":…,"presents":N}}`: the HUD's
//! committed changes since launch (`perf idle-ui` gates idle windows on none).
//! `{"menu":"open"|"close"|"line"}` opens or closes the status item's menu, or answers
//! `{"menu":"line","reply":{"line":…}}` with its bench status line (13 §3.4).
//!
//! M6b: `{"output":{"editor_mode":true,"realtime":false}}` sets editor mode and realtime
//! (either key may be left out), `{"edge":"toggle_editor"|"toggle_realtime"|"recover"}` are
//! the ⌃⌥E/⌃⌥R/⌃⌥Z edges, and `{"editor":"send"|"copy"|"discard"|"undo_discard"|"hide"|
//! "new"|"report"|"picker"}` runs the editor's own actions, and `{"editor":"pick","bundle":
//! "<id>"}` picks a row of the open destination picker. The final-text beat streams as
//! `{"final_beat":{"gesture":…,"text":…}}`. The editor's answers stream back as
//! `{"editor":{…}}`, mode changes as `{"output":{…}}`, realtime previews as
//! `{"preview":{…}}` and Send results as `{"sent":{…}}`.

use crate::coordinator::{Event, Mailbox, Observer, Outcome, TakeReport};
use parliq_core::{GestureId, PressureLevel, ResidencyState, SettingsRevision};
use parliq_platform::{
    Edge, EdgeMailbox, EdgeSource, EditorCommand, EditorEvent, HudPhase, KeyEdge, Preview,
};
use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

type Clients = Arc<Mutex<Vec<UnixStream>>>;

type HudStats = Box<dyn Fn() -> serde_json::Value + Send + Sync>;
/// Set once by the agent after the HUD exists ([`install_hud_stats`]).
static HUD_STATS: std::sync::OnceLock<HudStats> = std::sync::OnceLock::new();

/// What the menu's Open Studio item does, with a fresh Studio's extra arguments.
type OpenStudio = dyn Fn(&[String]) + Send + Sync;

type MenuHook = Box<dyn Fn(&str) -> serde_json::Value + Send + Sync>;
/// Set once by the agent where it has a status item ([`install_menu`]).
static MENU: std::sync::OnceLock<MenuHook> = std::sync::OnceLock::new();

/// What `{"menu":"open"|"close"|"line"}` does: opens or closes the status item's menu (so
/// a recording shows its bench line), or answers the line it would show.
pub fn install_menu(f: impl Fn(&str) -> serde_json::Value + Send + Sync + 'static) {
    let _ = MENU.set(Box::new(f));
}

/// What `{"hud":"stats"}` answers: the HUD renderer and its presents since launch.
pub fn install_hud_stats(f: impl Fn() -> serde_json::Value + Send + Sync + 'static) {
    let _ = HUD_STATS.set(Box::new(f));
}
/// Lines every client gets on connect, even if it connected after they happened (startup
/// recovery can finish before the e2e driver reconnects to a relaunched agent).
type Sticky = Arc<Mutex<Vec<String>>>;

pub struct HarnessObserver {
    clients: Clients,
    sticky: Sticky,
    clock: fn() -> u64,
}

fn broadcast(clients: &Clients, line: &serde_json::Value) {
    let Ok(mut cs) = clients.lock() else { return };
    let mut text = line.to_string();
    text.push('\n');
    cs.retain_mut(|c| c.write_all(text.as_bytes()).is_ok());
}

fn phase_name(p: HudPhase) -> &'static str {
    match p {
        HudPhase::Hidden => "hidden",
        HudPhase::Arming => "arming",
        HudPhase::Listening => "listening",
        HudPhase::Processing | HudPhase::Warming => "processing",
        HudPhase::Outcome { .. } => "done",
    }
}

fn outcome_name(o: &Outcome) -> String {
    match o {
        Outcome::Inserted => "inserted".into(),
        Outcome::Unconfirmed => "unconfirmed".into(),
        Outcome::Draft => "draft".into(),
        Outcome::Empty => "empty".into(),
        Outcome::Failed(e) => format!("failed: {e}"),
    }
}

impl Observer for HarnessObserver {
    fn editor(&mut self, e: &EditorEvent) {
        let line = match e {
            EditorEvent::Send {
                text,
                destination,
                revision,
            } => json!({ "send": { "text": text, "revision": revision,
                "destination": destination.as_ref().map(|d| &d.bundle_id) } }),
            EditorEvent::Saved { text, revision } => {
                json!({ "saved": { "text": text, "revision": revision } })
            }
            EditorEvent::Discarded => json!({ "discarded": true }),
            EditorEvent::Visible(v) => json!({ "visible": v }),
            EditorEvent::Copied { chars } => json!({ "copied": chars }),
            EditorEvent::Destination(d) => {
                json!({ "destination": { "bundle_id": d.bundle_id, "name": d.name } })
            }
            EditorEvent::Style(s) => json!({ "style": s }),
            EditorEvent::Snapshot {
                text,
                visible,
                preview,
                destination,
                picker,
                preview_at,
                preview_lead,
            } => json!({ "snapshot": {
                "text": text, "visible": visible,
                "preview": preview.as_ref().map(|p| json!({ "stable": p.stable, "tentative": p.tentative })),
                "destination": destination.as_ref().map(|d| json!({ "bundle_id": d.bundle_id, "name": d.name })),
                "picker": picker.as_ref().map(|l| l.iter().map(|d| d.bundle_id.clone()).collect::<Vec<_>>()),
                "preview_at": preview_at,
                "preview_lead": preview_lead,
            } }),
        };
        broadcast(
            &self.clients,
            &json!({ "editor": line, "t_ns": (self.clock)() }),
        );
    }
    fn output(&mut self, editor_mode: bool, realtime: bool) {
        broadcast(
            &self.clients,
            &json!({ "output": { "editor_mode": editor_mode, "realtime": realtime }, "t_ns": (self.clock)() }),
        );
    }
    fn final_beat(&mut self, gesture: GestureId, text: &str) {
        broadcast(
            &self.clients,
            &json!({ "final_beat": { "gesture": gesture.0, "text": text }, "t_ns": (self.clock)() }),
        );
    }
    fn preview(&mut self, p: &Preview) {
        broadcast(
            &self.clients,
            &json!({ "preview": { "gesture": p.generation, "stable": p.stable, "tentative": p.tentative }, "t_ns": (self.clock)() }),
        );
    }
    fn sent(&mut self, outcome: &Outcome, chars: usize) {
        broadcast(
            &self.clients,
            &json!({ "sent": { "outcome": outcome_name(outcome), "chars": chars } }),
        );
    }
    fn recovered(&mut self, texts: &[String]) {
        let line = json!({ "recovered": { "drafts": texts.len(), "texts": texts } });
        // Lock order sticky → clients (as in `serve`), so a connecting client gets the
        // line exactly once.
        let mut sticky = self.sticky.lock().ok();
        if let Some(s) = sticky.as_mut() {
            s.push(format!("{line}\n"));
        }
        broadcast(&self.clients, &line);
        drop(sticky);
    }
    fn engine(&mut self, state: ResidencyState, t_ns: u64) {
        broadcast(
            &self.clients,
            &json!({ "engine": state.name(), "t_ns": t_ns }),
        );
    }
    fn mic(&mut self, live: bool) {
        broadcast(
            &self.clients,
            &json!({ "mic": live, "t_ns": (self.clock)() }),
        );
    }
    fn settings(&mut self, revision: SettingsRevision) {
        broadcast(
            &self.clients,
            &json!({ "settings": revision.get(), "t_ns": (self.clock)() }),
        );
    }
    fn pressure(&mut self, level: PressureLevel) {
        broadcast(
            &self.clients,
            &json!({ "pressure": level.name(), "t_ns": (self.clock)() }),
        );
    }
    fn paste_last(&mut self, outcome: &Outcome, chars: usize) {
        broadcast(
            &self.clients,
            &json!({ "paste_last": { "outcome": outcome_name(outcome), "chars": chars } }),
        );
    }
    fn hud(&mut self, gesture: GestureId, phase: HudPhase) {
        let status = parliq_platform::hud::status_text(phase, false);
        broadcast(
            &self.clients,
            &json!({ "hud": phase_name(phase), "status": status, "gesture": gesture.0, "t_ns": (self.clock)() }),
        );
    }

    fn take(&mut self, gesture: GestureId, r: &TakeReport) {
        let outcome = match &r.outcome {
            Some(Outcome::Inserted) => "inserted".to_owned(),
            Some(Outcome::Unconfirmed) => "unconfirmed".to_owned(),
            Some(Outcome::Draft) => "draft".to_owned(),
            Some(Outcome::Empty) => "empty".to_owned(),
            Some(Outcome::Failed(e)) => format!("failed: {e}"),
            None => "none".to_owned(),
        };
        let start = r.start.map(|s| {
            json!({
                "capture_start": format!("{:?}", s.start).to_lowercase(),
                "coverage": serde_json::to_value(s.coverage).unwrap_or_default(),
                "start_uncovered_us": s.start_uncovered_us,
                "sample_ready_us": s.sample_ready_us,
            })
        });
        let clean = r.clean.as_ref().map(|c| {
            json!({
                "style": c.style,
                "path": serde_json::to_value(c.path).unwrap_or_default(),
                "applied": c.applied,
                "verified": c.verified,
                "micros": c.micros,
                "held": c.held.iter().map(|h| json!({
                    "rule": h.rule, "by": h.by, "detail": h.detail,
                    "kept": h.kept, "proposed": h.proposed,
                })).collect::<Vec<_>>(),
            })
        });
        broadcast(
            &self.clients,
            &json!({
                "take": {
                    "gesture": gesture.0,
                    "text": r.text,
                    "raw_text": r.raw_text,
                    "clean": clean,
                    "outcome": outcome,
                    "start": start,
                    "fence_sample": r.fence.map(|f| f.fence_sample.0),
                    "key_up_sample": r.fence.map(|f| f.key_up_sample.0),
                                        "audio_samples": r.audio_samples,
                                        "onset": r.onset.map(|e| serde_json::to_value(e).unwrap_or_default()),
                    "reason": r.reason,
                    "press_ns": r.press_ns,
                    "engine_at_press": r.engine_at_press.map(ResidencyState::name),
                    "key_up_ns": r.key_up_ns,
                    "transcript_at_ns": r.transcript_at_ns,
                    "settings_revision": r.settings_revision,
                    "editor": r.editor,
                    "previews": r.previews,
                    "error": r.error,
                }
            }),
        );
    }
}

/// Listens on `path` and returns the observer to install on the coordinator.
/// `quit`: what the menu's Quit item does (`{"edge":"quit"}` runs the same drain).
/// `open_studio`: what the menu's Open Studio item does (`{"studio":"open"}`), with any
/// `"args"` passed on to a fresh Studio (e.g. its `--harness-script`).
pub fn serve(
    path: &Path,
    mailbox: Mailbox,
    clock: fn() -> u64,
    quit: Box<dyn Fn() + Send + Sync>,
    open_studio: Box<OpenStudio>,
    bench: Box<dyn Fn(&serde_json::Value) -> serde_json::Value + Send + Sync>,
) -> std::io::Result<HarnessObserver> {
    let quit: Arc<dyn Fn() + Send + Sync> = Arc::from(quit);
    let bench: Arc<dyn Fn(&serde_json::Value) -> serde_json::Value + Send + Sync> =
        Arc::from(bench);
    let open_studio: Arc<OpenStudio> = Arc::from(open_studio);
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    let clients: Clients = Arc::default();
    let sticky: Sticky = Arc::default();
    let c = clients.clone();
    let st = sticky.clone();
    let ordinal = Arc::new(AtomicU64::new(0));
    std::thread::Builder::new()
        .name("parliq-harness".into())
        .spawn(move || {
            for conn in listener.incoming().flatten() {
                let Ok(mut writer) = conn.try_clone() else {
                    continue;
                };
                let lines = st.lock().ok();
                for l in lines.iter().flat_map(|g| g.iter()) {
                    let _ = writer.write_all(l.as_bytes());
                }
                if let Ok(mut cs) = c.lock() {
                    cs.push(writer);
                }
                drop(lines);
                let (mailbox, ordinal, quit) = (mailbox.clone(), ordinal.clone(), quit.clone());
                let open_studio = open_studio.clone();
                let (bench, clients) = (bench.clone(), c.clone());
                std::thread::spawn(move || {
                    for line in BufReader::new(conn).lines().map_while(Result::ok) {
                        let v: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
                        if v.get("studio").and_then(|s| s.as_str()) == Some("open") {
                            let args: Vec<String> = v
                                .get("args")
                                .and_then(|a| a.as_array())
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|x| x.as_str().map(str::to_owned))
                                        .collect()
                                })
                                .unwrap_or_default();
                            open_studio(&args);
                            continue;
                        }
                        // `{"bench": "start", …LoopSpec}` | `{"bench": "stop"}` |
                        // `{"bench": "status"}`: the Labs bench thread (perf
                        // dictation-during-bench). The reply is broadcast as one line.
                        if v.get("bench").is_some() {
                            broadcast(&clients, &bench(&v));
                            continue;
                        }
                        if let Some(m) = v.get("menu").and_then(|m| m.as_str()) {
                            let r = MENU.get().map(|f| f(m)).unwrap_or_default();
                            broadcast(&clients, &json!({ "menu": m, "reply": r }));
                            continue;
                        }
                        if v.get("hud").and_then(|h| h.as_str()) == Some("stats") {
                            let stats = HUD_STATS.get().map(|f| f()).unwrap_or_default();
                            broadcast(&clients, &json!({ "hud_stats": stats }));
                            continue;
                        }
                        if let Some(o) = v.get("output") {
                            mailbox.post(Event::Output {
                                editor_mode: o.get("editor_mode").and_then(|b| b.as_bool()),
                                realtime: o.get("realtime").and_then(|b| b.as_bool()),
                            });
                            continue;
                        }
                        if let Some(c) = v.get("editor").and_then(|c| c.as_str()) {
                            let command = match c {
                                "send" => EditorCommand::Send,
                                "copy" => EditorCommand::CopyAll,
                                "discard" => EditorCommand::Discard,
                                "undo_discard" => EditorCommand::UndoDiscard,
                                "hide" => EditorCommand::Hide,
                                "new" => EditorCommand::NewDraft,
                                "report" => EditorCommand::Report,
                                "picker" => EditorCommand::OpenPicker,
                                "pick" => match v.get("bundle").and_then(|b| b.as_str()) {
                                    Some(b) => EditorCommand::Pick(b.to_owned()),
                                    None => continue,
                                },
                                _ => continue,
                            };
                            mailbox.post(Event::EditorCommand(command));
                            continue;
                        }
                        if let Some(p) = v.get("pressure").and_then(|p| p.as_str()) {
                            let level = match p {
                                "normal" => PressureLevel::Normal,
                                "warn" => PressureLevel::Warn,
                                "critical" => PressureLevel::Critical,
                                _ => continue,
                            };
                            mailbox.post(Event::Pressure(level));
                            continue;
                        }
                        let edge = match v.get("edge").and_then(|e| e.as_str()) {
                            Some("down") => Edge::TalkDown,
                            Some("up") => Edge::TalkUp,
                            Some("esc") => Edge::Esc,
                            Some("chord") => Edge::Chord,
                            Some("paste_last") => Edge::PasteLast,
                            Some("toggle_editor") => Edge::ToggleEditor,
                            Some("toggle_realtime") => Edge::ToggleRealtime,
                            Some("recover") => Edge::RecoverCancelled,
                            Some("quit") => {
                                quit();
                                continue;
                            }
                            _ => continue,
                        };
                        mailbox.offer(KeyEdge {
                            edge,
                            source: EdgeSource::Harness,
                            host_ns: clock(),
                            ordinal: ordinal.fetch_add(1, Ordering::Relaxed),
                        });
                    }
                });
            }
        })?;
    Ok(HarnessObserver {
        clients,
        sticky,
        clock,
    })
}
