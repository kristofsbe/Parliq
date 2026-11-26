//! The physical-take timing log (10 §1.2, ADR-054): one JSON line per finished take in
//! `<data dir>/timings.jsonl`, so the speed budgets can be read from daily dictation on the
//! M1 Pro (`cargo xtask perf physical`).
//!
//! What a line holds: timings on the key-event clock (Mach host ns), the outcome, the paste
//! route, the target's bundle id, start coverage and whether both edges were physical. Never
//! transcript text, word counts or anything read from the target app.
//!
//! When: the coordinator records a take only once its outcome is settled, which is after the
//! paste (never on the release path). The line is built there (a few µs) and handed to a
//! writer thread over a bounded queue; a full queue drops the line instead of waiting. The
//! file is appended without syncs: a crash may lose the last lines, never a take.

use crate::coordinator::{Outcome, TakeReport};
use parliq_platform::EdgeSource;
use serde_json::{Value, json};
use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc::{self, SyncSender, TrySendError};

pub const SCHEMA: &str = "parliq.take-timing.v1";
const QUEUE: usize = 64;

/// Sends finished-take lines to the writer thread. Cheap to call; never blocks.
pub struct TimingLog {
    tx: SyncSender<String>,
}

impl TimingLog {
    /// Spawns the writer for `path`. `host` runs once on the writer thread, at the first
    /// line (it may spawn `sysctl`); its object is merged into every line, with `build`.
    pub fn open(
        path: PathBuf,
        build: &'static str,
        host: Box<dyn FnOnce() -> Value + Send>,
    ) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<String>(QUEUE);
        std::thread::Builder::new()
            .name("parliq-timings".into())
            .spawn(move || {
                let mut host = HostOnce::Pending(host);
                let mut file = None;
                for line in rx {
                    if file.is_none() {
                        if let Some(dir) = path.parent() {
                            let _ = std::fs::create_dir_all(dir);
                        }
                        file = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(&path)
                            .map_err(|e| tracing::warn!(error = %e, path = %path.display(), "timing log unavailable"))
                            .ok();
                    }
                    let Some(f) = file.as_mut() else { continue };
                    let mut v: Value = serde_json::from_str(&line).unwrap_or_default();
                    v["build"] = json!(build);
                    v["host"] = host.get().clone();
                    let mut text = v.to_string();
                    text.push('\n');
                    if let Err(e) = f.write_all(text.as_bytes()) {
                        tracing::warn!(error = %e, "timing log write failed");
                    }
                }
            })?;
        Ok(Self { tx })
    }

    /// Queues one finished take. Takes without a key-up (cancelled, abandoned) are skipped.
    pub fn record(&self, r: &TakeReport) {
        let Some(line) = line(r, unix_ms()) else {
            return;
        };
        match self.tx.try_send(line.to_string()) {
            Ok(()) | Err(TrySendError::Disconnected(_)) => {}
            Err(TrySendError::Full(_)) => tracing::warn!("timing log queue full; line dropped"),
        }
    }
}

/// The host stamp, computed at the first line rather than at launch.
enum HostOnce {
    Pending(Box<dyn FnOnce() -> Value + Send>),
    Done(Value),
}

impl HostOnce {
    fn get(&mut self) -> &Value {
        if let HostOnce::Pending(_) = self
            && let HostOnce::Pending(f) = std::mem::replace(self, HostOnce::Done(Value::Null))
        {
            *self = HostOnce::Done(f());
        }
        match self {
            HostOnce::Done(v) => v,
            HostOnce::Pending(_) => &Value::Null,
        }
    }
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// `b - a` in ms when both are known.
fn span_ms(a: Option<u64>, b: Option<u64>) -> Value {
    match (a, b) {
        (Some(a), Some(b)) => json!((b as f64 - a as f64) / 1e6),
        _ => Value::Null,
    }
}

fn source(s: Option<EdgeSource>) -> &'static str {
    match s {
        Some(EdgeSource::Physical) => "physical",
        Some(EdgeSource::Harness) => "harness",
        None => "unknown",
    }
}

/// The line for one take (no text, no app content), or `None` without a key-up.
pub fn line(r: &TakeReport, at_unix_ms: u64) -> Option<Value> {
    let key_up = r.key_up_ns?;
    let outcome = match &r.outcome {
        Some(Outcome::Inserted) => "inserted",
        Some(Outcome::Unconfirmed) => "unconfirmed",
        Some(Outcome::Draft) => "draft",
        Some(Outcome::Empty) => "empty",
        Some(Outcome::Failed(_)) => "failed",
        None => "none",
    };
    let d = r.delivery.as_ref();
    // "Text observed" only when the evidence proves the exact text landed (06).
    let verified = d.is_some_and(|d| {
        matches!(
            d.evidence.as_deref(),
            Some("exact_text" | "caret_and_selection")
        )
    });
    let physical = r.press_source == Some(EdgeSource::Physical)
        && r.release_source == Some(EdgeSource::Physical);
    Some(json!({
        "schema": SCHEMA,
        "at_unix_ms": at_unix_ms,
        "edges": if physical { "physical" } else { "not_physical" },
        "press_source": source(r.press_source),
        "release_source": source(r.release_source),
        "outcome": outcome,
        "evidence": d.and_then(|d| d.evidence.clone()),
        "route": d.and_then(|d| d.route.clone()),
        "target_bundle": d.and_then(|d| d.target_bundle.clone()),
        "capture_start": r.start.map(|s| format!("{:?}", s.start).to_lowercase()),
        "coverage": r.start.map(|s| serde_json::to_value(s.coverage).unwrap_or_default()),
        "start_uncovered_us": r.start.map(|s| s.start_uncovered_us),
        "onset_clip_suspected": r.onset.is_some(),
        "extended_for_speech": r.fence.map(|f| f.extended_for_speech),
        "audio_ms": r.audio_samples as f64 / f64::from(parliq_core::CANONICAL_RATE_HZ) * 1e3,
        "press_to_sample_ready_ms": r.start.map(|s| s.sample_ready_us as f64 / 1e3),
        "press_to_ready_cue_ms": r.ready_cue_us.map(|us| us as f64 / 1e3),
        "key_up_to_fence_ready_ms": span_ms(Some(key_up), r.fence_at_ns),
        "key_up_to_transcript_ms": span_ms(Some(key_up), r.transcript_at_ns),
        "key_up_to_paste_posted_ms": span_ms(Some(key_up), d.and_then(|d| d.posted_ns)),
        "key_up_to_text_observed_ms": if verified {
            span_ms(Some(key_up), d.and_then(|d| d.observed_ns))
        } else {
            Value::Null
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coordinator::DeliveryTiming;

    // Protects ADR-054's privacy rule and 10 §1.2's headline metric: a timing line never
    // carries the take's text or the target's content, "text observed" is reported only on
    // exact evidence, and harness edges are never marked physical.
    #[test]
    fn line_has_timings_but_no_text() {
        let report = |evidence: &str, source: EdgeSource| TakeReport {
            text: "secret words from the take".into(),
            outcome: Some(Outcome::Inserted),
            press_ns: 1_000_000_000,
            key_up_ns: Some(3_000_000_000),
            transcript_at_ns: Some(3_060_000_000),
            press_source: Some(source),
            release_source: Some(source),
            delivery: Some(DeliveryTiming {
                route: Some("to_pid".into()),
                evidence: Some(evidence.into()),
                target_bundle: Some("com.apple.TextEdit".into()),
                posted_ns: Some(3_070_000_000),
                observed_ns: Some(3_090_000_000),
            }),
            ..TakeReport::default()
        };
        let v = line(&report("exact_text", EdgeSource::Physical), 0).unwrap_or_default();
        assert!(!v.to_string().contains("secret"), "{v}");
        assert_eq!(v["edges"], "physical");
        assert_eq!(v["key_up_to_text_observed_ms"], 90.0);
        assert_eq!(v["key_up_to_paste_posted_ms"], 70.0);
        let v = line(&report("dispatch_only", EdgeSource::Harness), 0).unwrap_or_default();
        assert_eq!(v["edges"], "not_physical");
        assert!(v["key_up_to_text_observed_ms"].is_null());
        assert!(
            line(&TakeReport::default(), 0).is_none(),
            "no key-up, no line"
        );
    }
}
