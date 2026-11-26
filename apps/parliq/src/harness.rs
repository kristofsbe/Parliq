//! The e2e control socket (08 · End-to-end harness), compiled only with `dev-harness`.
//!
//! A Unix socket that accepts JSON lines `{"edge":"down"}` / `{"edge":"up"}` /
//! `{"edge":"esc"}` / `{"edge":"chord"}` / `{"edge":"paste_last"}` and injects them as `EdgeSource::Harness` edges (never physical key
//! timing); `{"edge":"quit"}` runs the menu's Quit drain. It streams the coordinator's HUD phases and finished takes back to every
//! connected client as JSON lines.

use crate::coordinator::{Mailbox, Observer, Outcome, TakeReport};
use parliq_core::GestureId;
use parliq_platform::{Edge, EdgeMailbox, EdgeSource, HudPhase, KeyEdge};
use serde_json::json;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

type Clients = Arc<Mutex<Vec<UnixStream>>>;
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
                    "key_up_ns": r.key_up_ns,
                    "transcript_at_ns": r.transcript_at_ns,
                    "error": r.error,
                }
            }),
        );
    }
}

/// Listens on `path` and returns the observer to install on the coordinator.
/// `quit`: what the menu's Quit item does (`{"edge":"quit"}` runs the same drain).
pub fn serve(
    path: &Path,
    mailbox: Mailbox,
    clock: fn() -> u64,
    quit: Box<dyn Fn() + Send + Sync>,
) -> std::io::Result<HarnessObserver> {
    let quit: Arc<dyn Fn() + Send + Sync> = Arc::from(quit);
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
                std::thread::spawn(move || {
                    for line in BufReader::new(conn).lines().map_while(Result::ok) {
                        let v: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
                        let edge = match v.get("edge").and_then(|e| e.as_str()) {
                            Some("down") => Edge::TalkDown,
                            Some("up") => Edge::TalkUp,
                            Some("esc") => Edge::Esc,
                            Some("chord") => Edge::Chord,
                            Some("paste_last") => Edge::PasteLast,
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
