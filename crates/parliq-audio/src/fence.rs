//! Release fence policy (03 · Clocks, release and resampling, step 4).
//!
//! The physical key-up projects to the signed take coordinate `K`. Every decision reads
//! 20 ms windows at exact release-relative boundaries from the gate's retained filtered
//! energy, against the threshold frozen from the noise estimate before the evaluated span:
//!
//! - **Quiet shortcut:** the six windows covering `[K − 120 ms, K)` are all inactive, the
//!   estimate rests on ≥ 10 valid frames and the clock is trustworthy → fence `K`, zero tail.
//! - **Base tail:** otherwise fence `K + 120 ms` (1,920 samples), clamped at zero.
//! - **Extension:** earned only when an active window overlaps `[K − 80 ms, K)` and its run
//!   stays open (gaps ≤ 40 ms, i.e. at most two non-active windows) through the base-tail
//!   edge. Then the fence moves one 20 ms step at a time while the run stays open, stopping
//!   at the window that confirms the break or at 200 ms (3,200 samples).
//!
//! Unknown windows (missing, before the take, before a gap) bridge but never earn overlap or
//! prove quiet. A run starting after release can't qualify because the overlap is checked
//! on pre-release windows alone.

use crate::gate::{self, Activity, SpeechGate};
use parliq_core::{ReleaseFence, SampleIndex};

/// Fence policy constants in canonical samples (03 initial values).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FencePolicy {
    pub base_tail: i64,
    pub max_tail: i64,
    /// The quiet-shortcut span before release.
    pub quiet_span: i64,
    /// Pre-release span an active window must overlap to earn an extension.
    pub overlap_span: i64,
    /// Non-active windows a run may bridge (40 ms).
    pub max_bridge: u32,
}

impl Default for FencePolicy {
    fn default() -> Self {
        Self {
            base_tail: 1_920,
            max_tail: 3_200,
            quiet_span: 1_920,
            overlap_span: 1_280,
            max_bridge: 2,
        }
    }
}

impl FencePolicy {
    /// Base tail from `base_tail_ms`, other values at their 03 defaults.
    pub fn with_base_tail_ms(ms: u32) -> Self {
        Self {
            base_tail: i64::from(ms) * 16,
            ..Self::default()
        }
    }
}

const W: i64 = gate::FRAME as i64;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Stage {
    /// Waiting for audio through `K` to evaluate the quiet shortcut.
    Quiet,
    /// Base tail chosen; `q` post-release windows evaluated, `trailing` non-active windows at
    /// the end of the run so far.
    Base {
        q: i64,
        trailing: u32,
    },
    /// Extended: the fence is at `K + edge · 20 ms`, windows through `edge − 1` evaluated.
    Extend {
        edge: i64,
        trailing: u32,
    },
    Done(ReleaseFence),
}

/// What the capture owner should do next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FenceStep {
    /// Audio up to (exclusive) `emit_to` is inside every possible fence; hold the rest.
    Wait {
        emit_to: u64,
    },
    Done(ReleaseFence),
}

/// Incremental fence decision for one release.
#[derive(Clone, Debug)]
pub struct FenceTracker {
    policy: FencePolicy,
    /// Signed key-up coordinate.
    k: i64,
    key_up_host_ns: u64,
    clock_reliable: bool,
    threshold: f32,
    stage: Stage,
}

impl FenceTracker {
    /// `key_up` is the signed projection `ceil((t_up − origin) · 16 kHz)`.
    pub fn new(
        policy: FencePolicy,
        key_up: i64,
        key_up_host_ns: u64,
        clock_reliable: bool,
    ) -> Self {
        Self {
            policy,
            k: key_up,
            key_up_host_ns,
            clock_reliable,
            threshold: gate::ABS_FLOOR,
            stage: Stage::Quiet,
        }
    }

    pub fn key_up(&self) -> i64 {
        self.k
    }

    fn fence(&self, end: i64, extended: bool, emitted: u64) -> ReleaseFence {
        let end = end.max(0) as u64;
        if end < emitted {
            // The fence stays where the release puts it: audio already sent past it is the
            // engine's FenceOvershoot (it replays exactly [0, fence) from its own copy) and the
            // spool trims to the fence (03 step 5, review 2026-11-28 A8).
            tracing::warn!(
                end,
                emitted,
                "release arrived after audio past the fence was emitted; engine replays"
            );
        }
        ReleaseFence {
            key_up_sample: SampleIndex(self.k.max(0) as u64),
            fence_sample: SampleIndex(end),
            key_up_host_ns: self.key_up_host_ns,
            extended_for_speech: extended,
        }
    }

    fn done(&mut self, f: ReleaseFence) -> FenceStep {
        self.stage = Stage::Done(f);
        FenceStep::Done(f)
    }

    /// Advances as far as the gate's audio allows. `emitted` is how much canonical audio has
    /// already left the capture owner (a late `Release` can make the shortcut unusable).
    pub fn advance(&mut self, gate: &mut SpeechGate, emitted: u64) -> FenceStep {
        let p = self.policy;
        let k = self.k;
        let have = gate.next() as i64;
        loop {
            match self.stage {
                Stage::Done(f) => return FenceStep::Done(f),
                Stage::Quiet => {
                    if have < k {
                        return FenceStep::Wait {
                            emit_to: k.max(0) as u64,
                        };
                    }
                    let prior_end = k - p.quiet_span;
                    let noise = if prior_end > 0 {
                        gate.noise_before(prior_end as u64)
                    } else {
                        None
                    };
                    self.threshold = gate::threshold(noise.map(|n| n.n10));
                    let thr = self.threshold;
                    let win = |i: i64| gate.window(k - W * i, k - W * (i - 1), thr);
                    let n_quiet = p.quiet_span / W;
                    let quiet = self.clock_reliable
                        && noise.is_some_and(|n| n.reliable())
                        && (emitted as i64) <= k
                        && (1..=n_quiet).all(|i| win(i) == Activity::Inactive);
                    if quiet {
                        let f = self.fence(k, false, emitted);
                        return self.done(f);
                    }
                    // Pre-release overlap evidence, evaluated on its own.
                    let latest = (1..=p.overlap_span / W).find(|&i| win(i) == Activity::Active);
                    match latest {
                        Some(i) => {
                            self.stage = Stage::Base {
                                q: 0,
                                trailing: (i - 1) as u32,
                            }
                        }
                        None => {
                            let f = self.fence(k + p.base_tail, false, emitted);
                            return self.done(f);
                        }
                    }
                }
                Stage::Base { q, trailing } => {
                    let n_base = p.base_tail / W;
                    if q == n_base {
                        if trailing <= p.max_bridge && p.max_tail > p.base_tail {
                            self.stage = Stage::Extend {
                                edge: n_base + 1,
                                trailing,
                            };
                            continue;
                        }
                        let f = self.fence(k + p.base_tail, false, emitted);
                        return self.done(f);
                    }
                    let nq = q + 1;
                    if have < k + W * nq {
                        return FenceStep::Wait {
                            emit_to: (k + p.base_tail).max(0) as u64,
                        };
                    }
                    let a = gate.window(k + W * (nq - 1), k + W * nq, self.threshold);
                    let trailing = if a == Activity::Active {
                        0
                    } else {
                        trailing + 1
                    };
                    if trailing > p.max_bridge {
                        // The run broke before the base-tail edge: no extension.
                        let f = self.fence(k + p.base_tail, false, emitted);
                        return self.done(f);
                    }
                    self.stage = Stage::Base { q: nq, trailing };
                }
                Stage::Extend { edge, trailing } => {
                    let end = k + W * edge;
                    if have < end {
                        return FenceStep::Wait {
                            emit_to: end.max(0) as u64,
                        };
                    }
                    let a = gate.window(end - W, end, self.threshold);
                    let trailing = if a == Activity::Active {
                        0
                    } else {
                        trailing + 1
                    };
                    if trailing > p.max_bridge || end >= k + p.max_tail {
                        let f = self.fence(end.min(k + p.max_tail), true, emitted);
                        return self.done(f);
                    }
                    self.stage = Stage::Extend {
                        edge: edge + 1,
                        trailing,
                    };
                }
            }
        }
    }

    /// A fresh press at sample `bound` caps this release (03 step 5): the fence is what the
    /// policy already guarantees without further evidence, capped at `bound`, and never
    /// below audio already emitted.
    pub fn bound(&mut self, bound: u64, emitted: u64) -> ReleaseFence {
        let (end, extended) = match self.stage {
            Stage::Quiet | Stage::Base { .. } => (self.k + self.policy.base_tail, false),
            Stage::Extend { edge, .. } => (self.k + W * edge, true),
            Stage::Done(f) => (f.fence_sample.0 as i64, f.extended_for_speech),
        };
        let f = self.fence(end.min(bound as i64), extended, emitted);
        self.stage = Stage::Done(f);
        f
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy)]
    enum Seg {
        /// Background noise at -66 dBFS-ish.
        Quiet(u32),
        /// Speech-level tone (700 Hz, -26 dBFS) over the noise.
        Speech(u32),
    }

    /// Builds the signal (ms segments), feeds it through the gate and runs the tracker with
    /// key-up at `key_up_ms`.
    fn run(segs: &[Seg], key_up_ms: u32, clock_reliable: bool) -> ReleaseFence {
        let mut s = Vec::new();
        let mut seed = 0x9e37_79b9u32;
        let mut n = 0usize;
        for seg in segs {
            let (ms, amp) = match *seg {
                Seg::Quiet(ms) => (ms, 0.0),
                Seg::Speech(ms) => (ms, 0.05),
            };
            for _ in 0..ms * 16 {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let noise = 0.000_3 * ((seed as f32 / u32::MAX as f32) * 2.0 - 1.0);
                let t = n as f32 / 16_000.0;
                s.push(noise + amp * (2.0 * std::f32::consts::PI * 700.0 * t).sin());
                n += 1;
            }
        }
        let mut gate = SpeechGate::new();
        let k = i64::from(key_up_ms) * 16;
        let mut t = FenceTracker::new(FencePolicy::default(), k, 0, clock_reliable);
        // Feed in 10 ms chunks, as ingress does, advancing after each.
        for chunk in s.chunks(160) {
            gate.push(chunk, |_| {});
            if gate.next() as i64 >= k
                && let FenceStep::Done(f) = t.advance(&mut gate, 0)
            {
                return f;
            }
        }
        panic!("signal too short for a decision");
    }

    fn tail(f: ReleaseFence) -> (i64, bool) {
        (
            f.fence_sample.0 as i64 - f.key_up_sample.0 as i64,
            f.extended_for_speech,
        )
    }

    use Seg::{Quiet, Speech};

    /// Name, signal, key-up ms, clock reliable, expected (tail samples, extended).
    type Row = (&'static str, Vec<Seg>, u32, bool, (i64, bool));

    // Protects 03 step 4 fence policy (fixtures F1–F10), one row per rule.
    #[test]
    fn fence_policy_table() {
        let rows: [Row; 10] = [
            (
                "F1 quiet 120 ms before release with a settled estimate: zero tail",
                vec![Quiet(600), Speech(800), Quiet(1_000)],
                1_600,
                true,
                (0, false),
            ),
            (
                "F2 speech ends 60 ms before release: base tail",
                vec![Quiet(600), Speech(940), Quiet(1_000)],
                1_600,
                true,
                (1_920, false),
            ),
            (
                "F3 speech through release, ends 50 ms after: base tail, run breaks early",
                vec![Quiet(600), Speech(1_050), Quiet(1_000)],
                1_600,
                true,
                (1_920, false),
            ),
            (
                "F4 speech ends 110 ms after release: extended until the break is confirmed",
                vec![Quiet(600), Speech(1_110), Quiet(1_000)],
                1_600,
                true,
                // Windows 7, 8 inactive bridge; window 9 confirms: K + 180 ms.
                (2_880, true),
            ),
            (
                "F5 speech never stops: extension capped at 200 ms",
                vec![Quiet(600), Speech(2_000)],
                1_600,
                true,
                (3_200, true),
            ),
            (
                "F6 a run starting after release never earns an extension",
                vec![Quiet(600), Speech(900), Quiet(120), Speech(1_000)],
                1_600,
                true,
                (1_920, false),
            ),
            (
                "F7 too little audio for a reliable estimate: no quiet shortcut",
                vec![Quiet(1_000)],
                250,
                true,
                (1_920, false),
            ),
            (
                "F8 unreliable clock disables the shortcut",
                vec![Quiet(600), Speech(800), Quiet(1_000)],
                1_600,
                false,
                (1_920, false),
            ),
            (
                "F9 active only 100 ms before release (outside the 80 ms overlap): base tail",
                vec![Quiet(600), Speech(920), Quiet(1_000)],
                1_600,
                true,
                (1_920, false),
            ),
            (
                "F10 speech for the whole take (N10 speech-level): extended, never zero",
                vec![Speech(2_000)],
                1_600,
                true,
                (3_200, true),
            ),
        ];
        for (name, segs, key_up, clock, want) in rows {
            assert_eq!(tail(run(&segs, key_up, clock)), want, "{name}");
        }
    }

    // Protects 03 step 5: a fresh press during the tail caps the fence at the press edge and
    // never above what the policy guaranteed. Audio already emitted past the cap doesn't move
    // the fence (review 2026-11-28 A8: the engine replays exactly [0, fence) instead).
    #[test]
    fn fresh_press_bounds_pending_fence() {
        let mut t = FenceTracker::new(FencePolicy::default(), 16_000, 0, true);
        let f = t.bound(16_500, 16_100);
        assert_eq!(f.fence_sample, SampleIndex(16_500));
        let mut t = FenceTracker::new(FencePolicy::default(), 16_000, 0, true);
        assert_eq!(t.bound(40_000, 0).fence_sample, SampleIndex(17_920));
        let mut t = FenceTracker::new(FencePolicy::default(), 16_000, 0, true);
        assert_eq!(t.bound(16_100, 16_200).fence_sample, SampleIndex(16_100));
    }

    // Protects 03 step 4 clamping: a key-up before the origin adds the tail to the signed
    // coordinate before clamping at zero.
    #[test]
    fn negative_key_up_clamps_after_tail() {
        let mut gate = SpeechGate::new();
        gate.push(&[0.0; 4_000], |_| {});
        let mut t = FenceTracker::new(FencePolicy::default(), -400, 0, true);
        match t.advance(&mut gate, 0) {
            FenceStep::Done(f) => {
                assert_eq!(f.key_up_sample, SampleIndex(0));
                assert_eq!(f.fence_sample, SampleIndex(1_520));
            }
            s => panic!("{s:?}"),
        }
    }
}
