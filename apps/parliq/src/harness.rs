//! The e2e control socket (08 · End-to-end harness), compiled only with `dev-harness`.
//!
//! A Unix socket that accepts JSON lines `{"edge":"down"}` / `{"edge":"up"}` /
//! `{"edge":"esc"}` / `{"edge":"chord"}` / `{"edge":"paste_last"}` and injects them as `EdgeSource::Harness` edges (never physical key
//! timing), and streams the coordinator's HUD phases and finished takes back to every
//! connected client as JSON lines. `{"pressure":"warn"|"critical"|"normal"}` injects a
//! memory-pressure event (08 acceptance 4) the way the dispatch source would; engine
//! residency changes stream back as `{"engine":"parked",…}`.

use crate::coordinator::{Event, Mailbox, Observer, Outcome, TakeReport};
use parliq_core::{GestureId, PressureLevel, ResidencyState};
use parliq_platform::{Edge, EdgeMailbox, EdgeSource, HudPhase, KeyEdge};
use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

type Clients = Arc<Mutex<Vec<UnixStream>>>;

pub struct HarnessObserver {
    clients: Clients,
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
        HudPhase::Processing => "processing",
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
    fn engine(&mut self, state: ResidencyState, t_ns: u64) {
        broadcast(
            &self.clients,
            &json!({ "engine": state.name(), "t_ns": t_ns }),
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
        let status = match phase {
            HudPhase::Outcome { .. } => parliq_platform::hud::status_text(phase, false),
            _ => String::new(),
        };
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
        broadcast(
            &self.clients,
            &json!({
                "take": {
                    "gesture": gesture.0,
                    "text": r.text,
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
                    "error": r.error,
                }
            }),
        );
    }
}

/// Listens on `path` and returns the observer to install on the coordinator.
pub fn serve(
    path: &Path,
    mailbox: Mailbox,
    clock: fn() -> u64,
) -> std::io::Result<HarnessObserver> {
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    let clients: Clients = Arc::default();
    let c = clients.clone();
    let ordinal = Arc::new(AtomicU64::new(0));
    std::thread::Builder::new()
        .name("parliq-harness".into())
        .spawn(move || {
            for conn in listener.incoming().flatten() {
                let Ok(writer) = conn.try_clone() else {
                    continue;
                };
                if let Ok(mut cs) = c.lock() {
                    cs.push(writer);
                }
                let (mailbox, ordinal) = (mailbox.clone(), ordinal.clone());
                std::thread::spawn(move || {
                    for line in BufReader::new(conn).lines().map_while(Result::ok) {
                        let v: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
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
    Ok(HarnessObserver { clients, clock })
}
