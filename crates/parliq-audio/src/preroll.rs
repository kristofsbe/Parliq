//! Warm-window pre-roll ring and the start-coverage test (03 · Ready cue,
//! start coverage and onset check).
//!
//! The ingress thread writes every block of the running epoch here (one
//! channel, native rate; resampling to the canonical 16 kHz comes with M1).
//! At `Arm` the coordinator asks [`PreRoll::coverage`] whether the ring covers
//! the physical press. One test serves every start: a cold open, a warm ring
//! gap, a stale epoch and a delayed `Arm` all come out `partial` with their
//! cause and `start_uncovered_us`; only a contiguous run from at or before the
//! press is `full`. Coverage is recorded, never inferred: without a trusted
//! clock anchor the answer is [`Coverage::Pending`], not a guess.
//!
//! **Signal gate (Bluetooth input, ADR-051).** An HFP link delivers digital zeros for tens
//! of milliseconds after its first callback. With [`PreRoll::set_require_signal`] on, a
//! leading run of exact-zero samples isn't trustworthy: the epoch's first sample is the
//! first non-zero one, so `Ready` (and the `listening` cue) waits for real audio and
//! `start_uncovered_us` counts the zero run. [`PreRoll::end_signal_wait`] bounds the wait:
//! the next block is trusted whatever it holds, and the take stays `partial`.

use parliq_core::{CaptureStart, CoverageCause, StartCoverage};
use parliq_platform::RawBlockMeta;

const NS_PER_S: i128 = 1_000_000_000;

/// A trusted (sample index, host time) pair inside the current epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Anchor {
    index: u64,
    host_ns: u64,
}

/// Answer to "does the ring cover this press?".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coverage {
    /// No trustworthy sample of the epoch yet (cold open in progress). The
    /// HUD stays in `arming`; ask again after the next block.
    Pending,
    Ready(StartDecision),
}

/// Where the take starts and how well that start covers the press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartDecision {
    pub start: CaptureStart,
    pub coverage: StartCoverage,
    /// Epoch-local index of the take's first sample (`SampleIndex(0)` later).
    pub start_index: u64,
    /// Host time of that first sample minus the press, µs (negative when
    /// pre-roll reaches back before the press).
    pub start_rel_us: i64,
    /// Press → first trustworthy sample, µs; 0 when coverage is full.
    pub start_uncovered_us: i64,
}

/// Fixed-capacity mono ring for the running epoch, plus the timeline facts the
/// coverage test needs. Allocates once, in [`PreRoll::new`].
pub struct PreRoll {
    /// Sample `index` lives at `buf[index % capacity]`, so skipped (missing)
    /// frames keep the addressing linear; `contiguous_from` keeps the stale
    /// slots they leave behind out of every take.
    buf: Box<[f32]>,
    rate_hz: u32,
    /// Epoch-local index of the next sample to be written.
    next_index: u64,
    /// First index of the current contiguous run (moves on every gap).
    contiguous_from: u64,
    /// First trustworthy sample of the epoch.
    epoch_first: Option<Anchor>,
    /// Latest trustworthy anchor (projections use the nearest one).
    anchor: Option<Anchor>,
    /// Device-sample position expected for the next block.
    expected_device_sample: Option<u64>,
    /// Cause recorded if the epoch's first sample comes after the press.
    uncovered_cause: CoverageCause,
    gaps: u64,
    /// Bluetooth input: exact-zero samples before the first non-zero one aren't trusted.
    require_signal: bool,
    /// Host time of the first block of a zero run still being held back, this epoch.
    zero_run_since: Option<u64>,
    /// The bounded signal wait ran out: the next block is trusted as it is.
    signal_wait_over: bool,
    /// First index no earlier take owns: a take's audio ends at its fence, and the next
    /// take's pre-roll starts at or after it (03 step 5, review 2026-11-28 A3).
    owned_until: u64,
}

impl PreRoll {
    /// `capacity` samples at `rate_hz` (03: retain initial 450 ms).
    pub fn new(rate_hz: u32, capacity: usize) -> Self {
        Self {
            buf: vec![0.0; capacity.max(1)].into_boxed_slice(),
            rate_hz: rate_hz.max(1),
            next_index: 0,
            contiguous_from: 0,
            epoch_first: None,
            anchor: None,
            expected_device_sample: None,
            uncovered_cause: CoverageCause::Cold,
            gaps: 0,
            require_signal: false,
            zero_run_since: None,
            signal_wait_over: false,
            owned_until: 0,
        }
    }

    /// Bluetooth input (03 · Ready cue): hold the epoch's first trustworthy sample until a
    /// non-zero one arrives. Applies from the next epoch on.
    pub fn set_require_signal(&mut self, on: bool) {
        self.require_signal = on;
    }

    /// Host time of the first held-back zero block while the epoch still waits for signal.
    pub fn awaiting_signal_since(&self) -> Option<u64> {
        self.zero_run_since.filter(|_| self.epoch_first.is_none())
    }

    /// The signal wait timed out: trust the next block whatever it holds.
    pub fn end_signal_wait(&mut self) {
        self.signal_wait_over = true;
    }

    /// Samples covering `ms` at `rate_hz`.
    pub fn samples_for_ms(rate_hz: u32, ms: u32) -> usize {
        (u64::from(rate_hz) * u64::from(ms) / 1000) as usize
    }

    /// Starts a new epoch: drops everything retained. `cause` labels a take
    /// whose press precedes this epoch's first sample: `Cold` for a closed
    /// mic, `StaleEpoch` after a route/format/clock reset dropped a warm ring.
    pub fn start_epoch(&mut self, cause: CoverageCause) {
        self.next_index = 0;
        self.contiguous_from = 0;
        self.epoch_first = None;
        self.anchor = None;
        self.expected_device_sample = None;
        self.uncovered_cause = cause;
        self.zero_run_since = None;
        self.signal_wait_over = false;
        self.owned_until = 0;
    }

    /// An earlier take owns every sample before `index` (its fence, in this epoch's
    /// indices); later takes never start before it.
    pub fn set_owned_until(&mut self, index: u64) {
        self.owned_until = self.owned_until.max(index);
    }

    /// Appends channel `channel` of an interleaved block.
    pub fn write_block(&mut self, meta: &RawBlockMeta, samples: &[f32], channel: usize) {
        let channels = usize::from(meta.channels.max(1));
        let channel = channel.min(channels - 1);
        let frames = (samples.len() / channels).min(meta.frames as usize);

        // Gap accounting: advance the index across known missing frames so the
        // timeline stays true, and restart the contiguous run.
        let mut gap = meta.discontinuity;
        if meta.sample_time_valid {
            if let Some(expected) = self.expected_device_sample
                && meta.device_sample != expected
            {
                gap = true;
                if meta.device_sample > expected {
                    self.next_index += meta.device_sample - expected;
                }
            }
            self.expected_device_sample = Some(meta.device_sample + frames as u64);
        } else {
            self.expected_device_sample = None;
        }
        if gap && self.next_index > 0 {
            self.gaps += 1;
            self.contiguous_from = self.next_index;
            // Retained samples before the gap stay readable but can't extend a
            // take across it; `contiguous_from` enforces that.
        }

        if meta.host_time_valid {
            let a = Anchor {
                index: self.next_index,
                host_ns: meta.host_ns,
            };
            self.anchor = Some(a);
            if self.epoch_first.is_none() {
                // The signal gate: the first trustworthy sample is the first non-zero one.
                let lead = if self.require_signal && !self.signal_wait_over {
                    (0..frames)
                        .position(|f| samples[f * channels + channel] != 0.0)
                        .unwrap_or(frames)
                } else {
                    0
                };
                if lead == frames {
                    self.zero_run_since.get_or_insert(meta.host_ns);
                    self.contiguous_from = self.next_index + frames as u64;
                } else {
                    let first = Anchor {
                        index: a.index + lead as u64,
                        host_ns: self.host_ns_of(a, a.index + lead as u64) as u64,
                    };
                    self.epoch_first = Some(first);
                    self.contiguous_from = self.contiguous_from.max(first.index);
                }
            }
        } else if self.anchor.is_none() {
            // Untrusted samples before the first anchor never count as coverage.
            self.contiguous_from = self.next_index + frames as u64;
        }

        let cap = self.buf.len() as u64;
        let mut pos = (self.next_index % cap) as usize;
        for f in 0..frames {
            self.buf[pos] = samples[f * channels + channel];
            pos += 1;
            if pos == self.buf.len() {
                pos = 0;
            }
        }
        self.next_index += frames as u64;
    }

    /// Oldest retained epoch-local index.
    pub fn retained_from(&self) -> u64 {
        self.next_index.saturating_sub(self.buf.len() as u64)
    }

    pub fn next_index(&self) -> u64 {
        self.next_index
    }

    /// First index of the current contiguous run; samples before it across a gap are stale.
    pub fn contiguous_from(&self) -> u64 {
        self.contiguous_from
    }

    pub fn rate_hz(&self) -> u32 {
        self.rate_hz
    }

    /// Appends samples `[from, to)` to `out`. Indices no longer retained, or below
    /// `contiguous_from` (frames a gap skipped), come out as silence; returns how many did.
    /// Callers read after every block, so an unread index below `contiguous_from` can only
    /// be a skipped frame.
    pub fn read(&self, from: u64, to: u64, out: &mut Vec<f32>) -> u64 {
        let to = to.min(self.next_index);
        let floor = self.retained_from().max(self.contiguous_from);
        let cap = self.buf.len() as u64;
        let mut silent = 0;
        for i in from..to {
            if i < floor {
                out.push(0.0);
                silent += 1;
            } else {
                out.push(self.buf[(i % cap) as usize]);
            }
        }
        silent
    }

    /// Gaps seen in this epoch.
    pub fn gaps(&self) -> u64 {
        self.gaps
    }

    fn host_ns_of(&self, a: Anchor, index: u64) -> i128 {
        let d = i128::from(index) - i128::from(a.index);
        i128::from(a.host_ns) + (d * NS_PER_S).div_euclid(i128::from(self.rate_hz))
    }

    /// The coverage test for a press at host time `press_ns`, keeping at most
    /// `max_lookback` samples before the press (03: initial 300 ms).
    pub fn coverage(&self, press_ns: u64, max_lookback: u64) -> Coverage {
        let (Some(anchor), Some(first)) = (self.anchor, self.epoch_first) else {
            return Coverage::Pending;
        };
        let rate = i128::from(self.rate_hz);
        // Index of the sample containing the press (floor), projected from the
        // nearest anchor with integer math.
        let press_idx = i128::from(anchor.index)
            + ((i128::from(press_ns) - i128::from(anchor.host_ns)) * rate).div_euclid(NS_PER_S);
        let retained = i128::from(self.retained_from());
        // Audio an earlier take owns is never reused: the boundary acts like the start of
        // the contiguous run.
        let owned = i128::from(self.owned_until);
        let contiguous = i128::from(self.contiguous_from);

        let (start, coverage, capture_start) = if press_idx < i128::from(first.index) {
            // The epoch began after the press: a cold or stale start.
            let start = retained.max(contiguous).max(owned);
            let cause = self.uncovered_cause;
            (start, StartCoverage::Partial { cause }, CaptureStart::Cold)
        } else if press_idx < retained {
            (
                retained.max(contiguous).max(owned),
                StartCoverage::Partial {
                    cause: CoverageCause::DelayedArm,
                },
                CaptureStart::Warm,
            )
        } else if owned > press_idx && owned >= contiguous {
            // The press came before the previous take's fence (its arm arrived after that
            // take had already closed): start where its audio ends.
            (
                owned,
                StartCoverage::Partial {
                    cause: CoverageCause::DelayedArm,
                },
                CaptureStart::Warm,
            )
        } else if contiguous > press_idx {
            (
                contiguous.max(owned),
                StartCoverage::Partial {
                    cause: CoverageCause::RingGap,
                },
                CaptureStart::Warm,
            )
        } else {
            let start = (press_idx - i128::from(max_lookback))
                .max(retained)
                .max(contiguous)
                .max(owned);
            (start, StartCoverage::Full, CaptureStart::Warm)
        };
        let start_index = start.max(0) as u64;
        let rel_ns = self.host_ns_of(anchor, start_index) - i128::from(press_ns);
        let rel_us = rel_ns.div_euclid(1000) as i64;
        let uncovered_us = match coverage {
            StartCoverage::Full => 0,
            StartCoverage::Partial { .. } => rel_us.max(0),
        };
        Coverage::Ready(StartDecision {
            start: capture_start,
            coverage,
            start_index,
            start_rel_us: rel_us,
            start_uncovered_us: uncovered_us,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;
    const BLOCK: u32 = 480; // 10 ms
    const T0: u64 = 5_000_000_000; // epoch's first sample at 5 s host time

    fn block(i: u64) -> RawBlockMeta {
        RawBlockMeta {
            host_ns: T0 + i * 10_000_000,
            device_sample: i * u64::from(BLOCK),
            callback_ns: T0 + i * 10_000_000 + 10_000_000,
            frames: BLOCK,
            channels: 1,
            host_time_valid: true,
            sample_time_valid: true,
            discontinuity: false,
        }
    }

    /// 450 ms ring fed `n` contiguous 10 ms blocks starting at T0.
    fn warm(n: u64) -> PreRoll {
        let mut p = PreRoll::new(RATE, PreRoll::samples_for_ms(RATE, 450));
        p.start_epoch(CoverageCause::Cold);
        let s = [0.0f32; BLOCK as usize];
        for i in 0..n {
            p.write_block(&block(i), &s, 0);
        }
        p
    }

    const LOOKBACK: u64 = 14_400; // 300 ms at 48 kHz

    fn ready(c: Coverage) -> StartDecision {
        match c {
            Coverage::Ready(d) => d,
            Coverage::Pending => panic!("expected a decision"),
        }
    }

    // Protects 03 warm start: a press inside a running epoch is `full`, keeps at
    // most 300 ms of same-epoch pre-roll, and has 0 uncovered µs.
    #[test]
    fn warm_press_is_full_with_bounded_lookback() {
        let p = warm(100); // 1 s running
        let press = T0 + 995_000_000;
        let d = ready(p.coverage(press, LOOKBACK));
        assert_eq!(d.coverage, StartCoverage::Full);
        assert_eq!(d.start, CaptureStart::Warm);
        assert_eq!(d.start_uncovered_us, 0);
        assert_eq!(d.start_rel_us, -300_000);
    }

    // review 2026-11-28 A3: a press 100 ms after the previous take's fence takes pre-roll
    // only from that fence on, never the previous take's last word; a press before the fence
    // (its arm arrived after the take closed) starts at the fence, partial/DelayedArm.
    #[test]
    fn preroll_never_reaches_into_the_previous_take() {
        let mut p = warm(100); // 1 s running
        let fence_idx = 43_200; // previous take owns everything before 900 ms
        p.set_owned_until(fence_idx);
        let d = ready(p.coverage(T0 + 1_000_000_000 - 1, LOOKBACK));
        assert_eq!(d.coverage, StartCoverage::Full);
        assert_eq!(d.start_index, fence_idx);
        assert_eq!(d.start_rel_us, -100_000);

        let d = ready(p.coverage(T0 + 850_000_000, LOOKBACK));
        assert_eq!(
            d.coverage,
            StartCoverage::Partial {
                cause: CoverageCause::DelayedArm
            }
        );
        assert_eq!(d.start_index, fence_idx);
        assert_eq!(d.start_uncovered_us, 50_000);

        // A new epoch forgets the boundary.
        p.start_epoch(CoverageCause::StaleEpoch);
        let s = [0.0f32; BLOCK as usize];
        for i in 0..100 {
            p.write_block(&block(i), &s, 0);
        }
        let d = ready(p.coverage(T0 + 995_000_000, LOOKBACK));
        assert_eq!(d.start_rel_us, -300_000);
    }

    // Protects 03 cold start (AC 6b): the epoch's first sample comes after the
    // press, so coverage is partial/cold with uncovered = press → first sample.
    #[test]
    fn cold_open_is_partial_with_uncovered_time() {
        let mut p = PreRoll::new(RATE, PreRoll::samples_for_ms(RATE, 450));
        p.start_epoch(CoverageCause::Cold);
        let press = T0 - 42_000_000;
        assert_eq!(p.coverage(press, LOOKBACK), Coverage::Pending);
        p.write_block(&block(0), &[0.0; BLOCK as usize], 0);
        let d = ready(p.coverage(press, LOOKBACK));
        assert_eq!(
            d.coverage,
            StartCoverage::Partial {
                cause: CoverageCause::Cold
            }
        );
        assert_eq!(d.start, CaptureStart::Cold);
        assert_eq!(d.start_index, 0);
        assert_eq!(d.start_uncovered_us, 42_000);
    }

    // Protects 03 stale epoch (AC 6b): after a route change drops the warm ring,
    // the new epoch's late start is labelled StaleEpoch, not Cold.
    #[test]
    fn stale_epoch_is_labelled() {
        let mut p = warm(50);
        p.start_epoch(CoverageCause::StaleEpoch);
        let press = T0 + 600_000_000;
        let mut b = block(70);
        b.device_sample = 0; // new epoch restarts the device clock
        p.write_block(&b, &[0.0; BLOCK as usize], 0);
        let d = ready(p.coverage(press, LOOKBACK));
        assert_eq!(
            d.coverage,
            StartCoverage::Partial {
                cause: CoverageCause::StaleEpoch
            }
        );
        assert_eq!(d.start_uncovered_us, 100_000);
    }

    // Protects 03 warm ring gap (AC 6b): a discontinuity after the press means
    // the take can't be contiguous from the press; it starts after the gap.
    #[test]
    fn ring_gap_after_press_is_partial() {
        let mut p = warm(80);
        let press = T0 + 785_000_000; // inside block 78
        // Blocks 80..82 are lost: the device clock jumps by 3 blocks.
        let s = [0.0f32; BLOCK as usize];
        p.write_block(&block(83), &s, 0);
        let d = ready(p.coverage(press, LOOKBACK));
        assert_eq!(
            d.coverage,
            StartCoverage::Partial {
                cause: CoverageCause::RingGap
            }
        );
        assert_eq!(d.start_index, 83 * u64::from(BLOCK));
        assert_eq!(d.start_uncovered_us, 45_000);
        assert_eq!(p.gaps(), 1);
    }

    // Protects 03 "a gap before the kept window doesn't matter": a gap older
    // than the press only clamps the lookback; coverage stays full.
    #[test]
    fn gap_before_press_only_clamps_lookback() {
        let mut p = warm(40);
        let s = [0.0f32; BLOCK as usize];
        for i in 42..61 {
            p.write_block(&block(i), &s, 0); // blocks 40, 41 lost
        }
        let press = T0 + 500_000_000; // 80 ms after the gap ends at 420 ms
        let d = ready(p.coverage(press, LOOKBACK));
        assert_eq!(d.coverage, StartCoverage::Full);
        assert_eq!(d.start_index, 42 * u64::from(BLOCK));
        assert_eq!(d.start_rel_us, -80_000);
    }

    // Protects 03 delayed Arm (AC 6b): a press older than the ring's retention is
    // partial/DelayedArm and starts at the oldest retained sample.
    #[test]
    fn delayed_arm_older_than_ring() {
        let p = warm(200); // 2 s running, ring keeps the last 450 ms
        let press = T0 + 1_000_000_000;
        let d = ready(p.coverage(press, LOOKBACK));
        assert_eq!(
            d.coverage,
            StartCoverage::Partial {
                cause: CoverageCause::DelayedArm
            }
        );
        assert_eq!(d.start_index, p.retained_from());
        assert_eq!(d.start_uncovered_us, 550_000);
    }

    // Protects 03 "rational/integer sample projections": at 44.1 kHz a press is
    // mapped to the sample containing it with no float drift, from the nearest
    // anchor, and the lookback lands on an exact sample.
    #[test]
    fn projection_is_exact_at_44k1() {
        let rate = 44_100u32;
        let mut p = PreRoll::new(rate, PreRoll::samples_for_ms(rate, 450));
        p.start_epoch(CoverageCause::Cold);
        let frames = 441u32;
        let s = [0.0f32; 441];
        for i in 0..100u64 {
            let m = RawBlockMeta {
                host_ns: T0 + i * 10_000_000,
                device_sample: i * u64::from(frames),
                frames,
                channels: 1,
                host_time_valid: true,
                sample_time_valid: true,
                ..RawBlockMeta::default()
            };
            p.write_block(&m, &s, 0);
        }
        // Sample 43_658 starts at 990 ms − 22_675.74 ns = 989_977_324.26 ns.
        let d = ready(p.coverage(T0 + 989_977_325, 0));
        assert_eq!(d.start_index, 43_658);
        assert_eq!(d.coverage, StartCoverage::Full);
        let d = ready(p.coverage(T0 + 989_977_324, 0));
        assert_eq!(
            d.start_index, 43_657,
            "0.26 ns earlier is the previous sample"
        );
    }

    // Protects 03 · Ready cue on Bluetooth input (ADR-051, S8 session A2: AirPods/HFP send
    // ~40 ms of digital zeros after the first callback). Table: (gate on, wait ended after
    // block, zero samples before the signal) → when `Ready` appears and what it reports.
    #[test]
    fn leading_zero_run_is_uncovered_on_bluetooth() {
        struct Case {
            name: &'static str,
            gate: bool,
            /// `end_signal_wait` is called after this many blocks.
            end_wait_after: Option<u64>,
            /// Exact-zero samples at the head of the epoch.
            zeros: u64,
            /// First block after which `coverage` is `Ready`.
            ready_after: u64,
            start_index: u64,
            uncovered_us: i64,
        }
        let press = T0 - 6_000_000; // first callback 6 ms after the press (A2, prepared unit)
        let cases = [
            Case {
                name: "wired input: zeros are trusted (BlackHole silence, a quiet room)",
                gate: false,
                end_wait_after: None,
                zeros: 1_920,
                ready_after: 0,
                start_index: 0,
                uncovered_us: 6_000,
            },
            Case {
                name: "HFP: 40 ms of zeros, signal mid-block",
                gate: true,
                end_wait_after: None,
                zeros: 1_920 + 120,
                ready_after: 4,
                start_index: 2_040,
                uncovered_us: 6_000 + 42_500,
            },
            Case {
                name: "HFP: signal from the first sample",
                gate: true,
                end_wait_after: None,
                zeros: 0,
                ready_after: 0,
                start_index: 0,
                uncovered_us: 6_000,
            },
            Case {
                name: "HFP: zeros outlast the bounded wait; the next block is trusted",
                gate: true,
                end_wait_after: Some(20),
                zeros: u64::MAX,
                ready_after: 20,
                start_index: 20 * u64::from(BLOCK),
                uncovered_us: 6_000 + 200_000,
            },
        ];
        for c in cases {
            let mut p = PreRoll::new(RATE, PreRoll::samples_for_ms(RATE, 450));
            p.set_require_signal(c.gate);
            p.start_epoch(CoverageCause::Cold);
            let mut ready_at = None;
            for i in 0..40u64 {
                let s: Vec<f32> = (0..u64::from(BLOCK))
                    .map(|k| {
                        if i * u64::from(BLOCK) + k < c.zeros {
                            0.0
                        } else {
                            0.01
                        }
                    })
                    .collect();
                p.write_block(&block(i), &s, 0);
                if let Coverage::Ready(d) = p.coverage(press, LOOKBACK) {
                    ready_at = Some((i, d));
                    break;
                }
                assert!(p.awaiting_signal_since().is_some() == c.gate, "{}", c.name);
                if c.end_wait_after == Some(i + 1) {
                    p.end_signal_wait();
                }
            }
            let (at, d) = ready_at.unwrap_or_else(|| panic!("{}: never ready", c.name));
            assert_eq!(at, c.ready_after, "{}", c.name);
            assert_eq!(d.start, CaptureStart::Cold, "{}", c.name);
            assert_eq!(
                d.coverage,
                StartCoverage::Partial {
                    cause: CoverageCause::Cold
                },
                "{}",
                c.name
            );
            assert_eq!(d.start_index, c.start_index, "{}", c.name);
            assert_eq!(d.start_uncovered_us, c.uncovered_us, "{}", c.name);
            assert_eq!(p.awaiting_signal_since(), None, "{}", c.name);
        }
    }
}
