//! The speech gate (03 · Speech gate and sounds): a cheap release and onset gate, independent
//! of any engine DTX detector.
//!
//! It runs on the take's canonical 16 kHz audio (the quantized samples the engine and spool
//! get). Each sample goes through a DC blocker and a 300–3,400 Hz band-pass; the filtered
//! square is kept in a short ring so the release fence can read windows at exact
//! release-relative boundaries (03 step 4). Causal 20 ms (320-sample) frames aligned to the
//! take's `SampleIndex(0)` feed a rolling 10th percentile `N10` of valid band RMS over the
//! previous 2 s. A frame is active above `max(0.00050, 4 · N10)`, with `N10` capped at
//! [`NOISE_CAP`] so uninterrupted speech can't raise the bar above itself.
//!
//! The gate only runs while a take's canonical stream exists, so the take is its epoch: the
//! filter, the estimator and every run reset at its start and at any gap inside it. A take
//! starts at most 300 ms before the press, so quiet evidence near an early release has
//! fewer than [`MIN_PRIOR_FRAMES`] behind it and isn't relied on (ADR-043).

use parliq_core::CANONICAL_RATE_HZ;

/// 20 ms at 16 kHz.
pub const FRAME: u64 = 320;
/// Absolute activity floor, normalized amplitude (03: initial 0.00050).
pub const ABS_FLOOR: f32 = 0.000_50;
/// Multiple of `N10` that opens the gate (03: initial 4).
pub const NOISE_FACTOR: f32 = 4.0;
/// Frames in the 2 s noise span.
const NOISE_SPAN_FRAMES: usize = 100;
/// Valid prior frames needed before quiet evidence counts (03).
pub const MIN_PRIOR_FRAMES: usize = 10;
/// Filtered squares retained: 1,920 samples before key-up, 3,200 after, one frame of slack.
const ENERGY_RING: usize = 8192;
/// Frame stats retained (noise span plus the release look-back).
const FRAME_RING: usize = 128;

/// One completed epoch-aligned frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameStat {
    /// Take-local index of the frame's first sample (a multiple of [`FRAME`]).
    pub start: u64,
    /// Band RMS, normalized amplitude.
    pub rms: f32,
    /// False when any sample is before the last reset (gap, epoch start not yet settled).
    pub valid: bool,
}

/// What a window says about speech. Unknown can bridge a run but never earns overlap or
/// proves quiet (03).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Active,
    Inactive,
    Unknown,
}

/// The noise estimate at some point: `N10` and how many valid frames it came from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Noise {
    pub n10: f32,
    pub frames: usize,
}

impl Noise {
    /// Enough prior frames to rely on quiet evidence.
    pub fn reliable(&self) -> bool {
        self.frames >= MIN_PRIOR_FRAMES
    }

    /// `max(0.00050, 4 · N10)`, with `N10` capped at [`NOISE_CAP`].
    pub fn threshold(&self) -> f32 {
        threshold(Some(self.n10))
    }
}

/// Largest `N10` a threshold uses (band RMS, about -50 dBFS). Without quiet frames in the
/// span (someone talking without pause) `N10` climbs to speech level and `4 · N10` would
/// call speech inactive, which could take the quiet shortcut mid-word. A real room floor is
/// far below this, so the cap only bites when speech dominates the estimate (ADR-043).
pub const NOISE_CAP: f32 = 0.003;

/// `max(0.00050, 4 · min(n, NOISE_CAP))`, or the floor alone without an estimate.
pub fn threshold(n10: Option<f32>) -> f32 {
    n10.map_or(ABS_FLOOR, |n| {
        (NOISE_FACTOR * n.min(NOISE_CAP)).max(ABS_FLOOR)
    })
}

/// Transposed direct form II biquad, f64 state.
#[derive(Clone, Copy, Debug, Default)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Biquad {
    /// RBJ cookbook high- or low-pass section with quality `q`.
    fn section(fc: f64, fs: f64, q: f64, high: bool) -> Self {
        let w0 = 2.0 * std::f64::consts::PI * fc / fs;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        let a0 = 1.0 + alpha;
        let (b0, b1, b2) = if high {
            ((1.0 + cos) / 2.0, -(1.0 + cos), (1.0 + cos) / 2.0)
        } else {
            ((1.0 - cos) / 2.0, 1.0 - cos, (1.0 - cos) / 2.0)
        };
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: -2.0 * cos / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn run(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
}

/// Speech gate state for one take. Allocates once, in [`SpeechGate::new`].
pub struct SpeechGate {
    /// DC blocker: previous input and output; primed with the first sample so a DC offset
    /// never produces a start transient.
    dc_x: f64,
    dc_y: f64,
    dc_primed: bool,
    /// 4th-order Butterworth high-pass at 300 Hz (two sections): mains hum and handling
    /// rumble stay out of the band.
    hp: [Biquad; 2],
    /// 2nd-order Butterworth low-pass at 3,400 Hz.
    lp: Biquad,
    /// Take-local index of the next sample.
    next: u64,
    /// First sample whose filtered energy is trustworthy (moves on every reset).
    valid_from: u64,
    /// Filtered squares; sample `i` at `energy[i % ENERGY_RING]`.
    energy: Box<[f32]>,
    frame_acc: f64,
    frames: Box<[FrameStat]>,
    /// Frames completed since the take began.
    frames_done: u64,
    /// Frames completed before the last reset (the estimator ignores them).
    frames_reset_at: u64,
    scratch: Box<[f32]>,
}

impl Default for SpeechGate {
    fn default() -> Self {
        Self::new()
    }
}

impl SpeechGate {
    pub fn new() -> Self {
        let fs = f64::from(CANONICAL_RATE_HZ);
        Self {
            dc_x: 0.0,
            dc_y: 0.0,
            dc_primed: false,
            hp: [
                Biquad::section(300.0, fs, 0.541_196_1, true),
                Biquad::section(300.0, fs, 1.306_563, true),
            ],
            lp: Biquad::section(3_400.0, fs, std::f64::consts::FRAC_1_SQRT_2, false),
            next: 0,
            valid_from: 0,
            energy: vec![0.0; ENERGY_RING].into_boxed_slice(),
            frame_acc: 0.0,
            frames: vec![FrameStat::default(); FRAME_RING].into_boxed_slice(),
            frames_done: 0,
            frames_reset_at: 0,
            scratch: vec![0.0; NOISE_SPAN_FRAMES].into_boxed_slice(),
        }
    }

    /// Starts a new take, keeping the allocations (stale ring contents are unreachable:
    /// every read is bounded by `next`).
    pub fn restart(&mut self) {
        self.dc_primed = false;
        self.hp.iter_mut().for_each(Biquad::reset);
        self.lp.reset();
        self.next = 0;
        self.valid_from = 0;
        self.frame_acc = 0.0;
        self.frames_done = 0;
        self.frames_reset_at = 0;
    }

    /// Take-local index of the next sample to be pushed (everything before it has energy).
    pub fn next(&self) -> u64 {
        self.next
    }

    /// First sample after the last reset.
    pub fn valid_from(&self) -> u64 {
        self.valid_from
    }

    /// Resets filter, estimator and runs: samples before `until` are untrusted (a gap was
    /// filled with silence up to there). Call before pushing the affected samples.
    pub fn reset_until(&mut self, until: u64) {
        self.dc_primed = false;
        self.hp.iter_mut().for_each(Biquad::reset);
        self.lp.reset();
        self.valid_from = self.valid_from.max(until);
        self.frames_reset_at = self.frames_done;
    }

    /// Pushes contiguous samples starting at [`next`](Self::next); `on_frame` sees every
    /// frame completed by them.
    pub fn push(&mut self, samples: &[f32], mut on_frame: impl FnMut(FrameStat)) {
        for &s in samples {
            let x = f64::from(s);
            if !self.dc_primed {
                self.dc_x = x;
                self.dc_y = 0.0;
                self.dc_primed = true;
            }
            let dc = x - self.dc_x + 0.995 * self.dc_y;
            self.dc_x = x;
            self.dc_y = dc;
            let h = self.hp[0].run(dc);
            let y = self.lp.run(self.hp[1].run(h));
            let sq = y * y;
            self.energy[(self.next % ENERGY_RING as u64) as usize] = sq as f32;
            self.frame_acc += sq;
            self.next += 1;
            if self.next.is_multiple_of(FRAME) {
                let start = self.next - FRAME;
                let f = FrameStat {
                    start,
                    rms: (self.frame_acc / FRAME as f64).sqrt() as f32,
                    valid: start >= self.valid_from,
                };
                self.frames[(self.frames_done % FRAME_RING as u64) as usize] = f;
                self.frames_done += 1;
                self.frame_acc = 0.0;
                on_frame(f);
            }
        }
    }

    /// `N10` of the valid frames that ended at or before `end` and after `end − 2 s`, since
    /// the last reset. `None` without any such frame.
    pub fn noise_before(&mut self, end: u64) -> Option<Noise> {
        let span = NOISE_SPAN_FRAMES as u64 * FRAME;
        let oldest = self
            .frames_done
            .saturating_sub(FRAME_RING as u64)
            .max(self.frames_reset_at);
        let mut n = 0usize;
        for k in (oldest..self.frames_done).rev() {
            let f = self.frames[(k % FRAME_RING as u64) as usize];
            let f_end = f.start + FRAME;
            if f_end > end {
                continue;
            }
            if f_end + span <= end || n == NOISE_SPAN_FRAMES {
                break;
            }
            if f.valid {
                self.scratch[n] = f.rms;
                n += 1;
            }
        }
        if n == 0 {
            return None;
        }
        // Nearest-rank 10th percentile.
        let k = (n as u64 * 10).div_ceil(100).max(1) as usize - 1;
        let v = &mut self.scratch[..n];
        let (_, p, _) = v.select_nth_unstable_by(k, f32::total_cmp);
        Some(Noise { n10: *p, frames: n })
    }

    /// The current estimate (everything pushed so far).
    pub fn noise(&mut self) -> Option<Noise> {
        self.noise_before(self.next)
    }

    /// Band RMS activity of take-local samples `[start, end)` against `threshold`. Unknown
    /// when any of it is before the take, before the last reset, not yet pushed or no longer
    /// retained.
    pub fn window(&self, start: i64, end: i64, threshold: f32) -> Activity {
        let retained = self.next.saturating_sub(ENERGY_RING as u64);
        if start < 0
            || end <= start
            || (start as u64) < self.valid_from.max(retained)
            || end as u64 > self.next
        {
            return Activity::Unknown;
        }
        let sum: f64 = (start as u64..end as u64)
            .map(|i| f64::from(self.energy[(i % ENERGY_RING as u64) as usize]))
            .sum();
        let rms = (sum / (end - start) as f64).sqrt() as f32;
        if rms > threshold {
            Activity::Active
        } else {
            Activity::Inactive
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic white noise in [-1, 1) (xorshift).
    pub(crate) struct Noise32(u32);
    impl Noise32 {
        pub(crate) fn sample(&mut self) -> f32 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            (self.0 as f32 / u32::MAX as f32) * 2.0 - 1.0
        }
    }

    fn tone(hz: f32, amp: f32, n: usize, offset: usize) -> Vec<f32> {
        (0..n)
            .map(|i| {
                let t = (i + offset) as f32 / 16_000.0;
                amp * (2.0 * std::f32::consts::PI * hz * t).sin()
            })
            .collect()
    }

    fn frames(g: &mut SpeechGate, s: &[f32]) -> Vec<FrameStat> {
        let mut v = Vec::new();
        g.push(s, |f| v.push(f));
        v
    }

    // Protects 03 speech gate (fixture G1): in-band speech-level tone opens the gate, while
    // out-of-band hum (60 Hz) and a DC offset of the same size stay below the floor.
    #[test]
    fn band_pass_rejects_hum_and_dc() {
        let cases: [(&str, Vec<f32>, bool); 4] = [
            ("1 kHz at -40 dBFS", tone(1_000.0, 0.01, 16_000, 0), true),
            ("60 Hz hum at -20 dBFS", tone(60.0, 0.1, 16_000, 0), false),
            (
                "DC offset 0.1",
                (0..16_000).map(|_| 0.1f32).collect(),
                false,
            ),
            ("6 kHz at -40 dBFS", tone(6_000.0, 0.01, 16_000, 0), false),
        ];
        for (name, s, active) in cases {
            let mut g = SpeechGate::new();
            let fs = frames(&mut g, &s);
            assert_eq!(fs.len(), 50, "{name}");
            // Skip the first 100 ms of filter settling for the out-of-band cases.
            let rms = fs[5..].iter().map(|f| f.rms).fold(0.0f32, f32::max);
            assert_eq!(rms > ABS_FLOOR * 4.0, active, "{name}: max band rms {rms}");
        }
    }

    // Protects 03 speech gate (fixture G2): N10 tracks the noise floor under intermittent
    // speech, so the threshold is 4 × floor rather than the absolute floor.
    #[test]
    fn n10_tracks_noise_floor_through_speech() {
        let mut g = SpeechGate::new();
        let mut rng = Noise32(0x1234_5678);
        let mut s = Vec::new();
        for k in 0..3 {
            // 400 ms of -60 dBFS noise, then 300 ms of speech-level tone over it.
            s.extend((0..6_400).map(|_| 0.001 * rng.sample()));
            let t = tone(700.0, 0.05, 4_800, k * 4_800);
            s.extend(t.iter().map(|v| v + 0.001 * rng.sample()));
        }
        frames(&mut g, &s);
        let n = g.noise().expect("estimate");
        assert!(n.reliable());
        // Band-limited white noise at 0.001 peak: RMS ≈ 0.001/√3 · √(3100/8000) ≈ 0.00036.
        assert!(n.n10 > 0.000_2 && n.n10 < 0.000_5, "{n:?}");
        assert!(n.threshold() > ABS_FLOOR, "{n:?}");
        assert_eq!(
            g.window(s.len() as i64 - 320, s.len() as i64, n.threshold()),
            Activity::Active
        );
        assert_eq!(
            g.window(28_800 - 640, 28_800 - 320, n.threshold()),
            Activity::Inactive,
            "noise between bursts"
        );
    }

    // Protects ADR-043 noise cap (fixture G4): two seconds of uninterrupted speech make N10
    // speech-level, but the capped threshold still calls that speech active.
    #[test]
    fn uninterrupted_speech_stays_active() {
        let mut g = SpeechGate::new();
        let s = tone(700.0, 0.05, 40_000, 0);
        frames(&mut g, &s);
        let n = g.noise().expect("estimate");
        assert!(n.n10 > NOISE_CAP, "{n:?}");
        assert_eq!(g.window(39_680, 40_000, n.threshold()), Activity::Active);
    }

    // Protects 03 speech gate reset (fixture G3): after a gap the estimator restarts, so
    // quiet evidence needs 10 fresh valid frames and windows reaching back are Unknown.
    #[test]
    fn gap_resets_estimator_and_marks_unknown() {
        let mut g = SpeechGate::new();
        let mut rng = Noise32(7);
        let quiet: Vec<f32> = (0..16_000).map(|_| 0.000_5 * rng.sample()).collect();
        frames(&mut g, &quiet);
        assert!(g.noise().is_some_and(|n| n.reliable()));
        g.reset_until(16_000 + 320);
        let fs = frames(&mut g, &quiet[..3_200]);
        assert!(!fs[0].valid && fs[1].valid);
        let n = g.noise().expect("some frames");
        assert_eq!(n.frames, 9);
        assert!(!n.reliable());
        assert_eq!(g.window(16_000, 16_320, 1.0), Activity::Unknown);
        assert_eq!(g.window(16_320, 16_640, 1.0), Activity::Inactive);
        assert_eq!(g.window(-320, 0, 1.0), Activity::Unknown, "before the take");
        assert_eq!(
            g.window(19_000, 19_400, 1.0),
            Activity::Unknown,
            "not pushed"
        );
    }
}
