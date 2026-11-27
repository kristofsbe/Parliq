//! The menu bar's bench status line (13 §3.4: `bench 33/50` while a bench runs) with a
//! rough time left, estimated from this session's committed units over the time the bench
//! was actually admitted (pauses for dictation don't count).

use parliq_ipc::bench::{BenchProgressView, BenchStage};
use std::time::{Duration, Instant};

/// Time-left estimate for one run in this agent session. A resumed run starts counting
/// at the units it already had, so the estimate only uses units this session computed.
#[derive(Clone, Debug)]
pub struct Eta {
    started: Instant,
    base_done: u32,
    paused: Duration,
}

impl Eta {
    pub fn start(now: Instant, done: u32) -> Self {
        Self {
            started: now,
            base_done: done,
            paused: Duration::ZERO,
        }
    }

    /// Time the bench spent paused for dictation (the agent's ticker adds it).
    pub fn add_paused(&mut self, d: Duration) {
        self.paused += d;
    }

    /// Time left at `now`: the mean admitted time per unit so far × units left. `None`
    /// until this session has committed a unit.
    pub fn left(&self, now: Instant, done: u32, total: u32) -> Option<Duration> {
        let n = done.checked_sub(self.base_done).filter(|n| *n > 0)?;
        let active = now
            .saturating_duration_since(self.started)
            .saturating_sub(self.paused);
        Some(active / n * total.saturating_sub(done))
    }
}

/// `~40 s left`, `~3 min left`, `~1 h 05 min left`: rounded up, never false precision.
pub fn left_text(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("~{} s left", (s.div_ceil(10) * 10).max(10))
    } else if s < 3600 {
        format!("~{} min left", s.div_ceil(60))
    } else {
        let m = s.div_ceil(60);
        format!("~{} h {:02} min left", m / 60, m % 60)
    }
}

/// The status line for a running bench; `None` once it has finished.
pub fn status_line(p: &BenchProgressView, left: Option<Duration>) -> Option<String> {
    let head = format!("bench {}/{}", p.done, p.total);
    match p.stage {
        BenchStage::PausedForDictation => Some(format!("{head} · paused · dictating")),
        BenchStage::Running => Some(match left {
            Some(d) if p.done < p.total => format!("{head} · {}", left_text(d)),
            _ => head,
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(stage: BenchStage, done: u32, total: u32) -> BenchProgressView {
        BenchProgressView {
            stage,
            candidate: 0,
            candidates: 1,
            model: "m".into(),
            done,
            total,
        }
    }

    // 13 §3.4 menu status line: `bench N/M` with a time left only once a unit of this
    // session is in; pauses for dictation don't count as bench time; a resumed run's
    // earlier units don't make it look fast; a finished run shows nothing.
    #[test]
    fn status_line_and_time_left() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut eta = Eta::start(t0, 0);
        assert_eq!(eta.left(t0 + s(5), 0, 10), None);
        assert_eq!(
            status_line(&view(BenchStage::Running, 0, 10), None).as_deref(),
            Some("bench 0/10")
        );
        // 2 units in 20 s, 10 s of it paused: 5 s per unit, 8 left.
        eta.add_paused(s(10));
        assert_eq!(eta.left(t0 + s(20), 2, 10), Some(s(40)));
        let resumed = Eta::start(t0, 30);
        assert_eq!(resumed.left(t0 + s(20), 32, 50), Some(s(180)));
        for (d, text) in [
            (s(0), "~10 s left"),
            (s(41), "~50 s left"),
            (s(60), "~1 min left"),
            (s(61), "~2 min left"),
            (s(3_900), "~1 h 05 min left"),
        ] {
            assert_eq!(left_text(d), text);
        }
        assert_eq!(
            status_line(&view(BenchStage::Running, 33, 50), Some(s(150))).as_deref(),
            Some("bench 33/50 · ~3 min left")
        );
        assert_eq!(
            status_line(&view(BenchStage::PausedForDictation, 33, 50), Some(s(150))).as_deref(),
            Some("bench 33/50 · paused · dictating")
        );
        assert_eq!(
            status_line(&view(BenchStage::Running, 50, 50), Some(s(0))).as_deref(),
            Some("bench 50/50")
        );
        assert_eq!(
            status_line(&view(BenchStage::Completed, 50, 50), None),
            None
        );
    }
}
