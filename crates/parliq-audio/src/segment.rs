//! Pause segmentation for batch models (ADR-109 "pause-segmented decode during the hold").
//!
//! A batch-only model (Parakeet TDT, Whisper, Cohere, Qwen3-ASR …) would otherwise decode the
//! whole take after key-up. The [`PauseSegmenter`] cuts the take at real pauses while the key
//! is still held, so finished segments decode during the hold and the release decodes only
//! the tail. The rule is a pure function of the take's canonical samples from
//! `SampleIndex(0)`: live pushes in any block size, History re-run, crash recovery, the
//! worker and Labs all find the same cuts, so they decode the same segments (04 §2.2 lead-in
//! parity extends to segmentation).
//!
//! **The rule.** Frames are the [`SpeechGate`]'s causal 20 ms frames on the take's epoch. A
//! frame is *speech* when it is valid and its band RMS is above
//! [`gate::threshold`](crate::gate::threshold) of the `N10` noise estimate over the 2 s
//! before it (the same activity test 03's release gate uses). A cut is made in the middle of
//! a run of non-speech frames when all of these hold at the run's frame end `p`:
//! - the open segment heard at least one speech frame;
//! - the segment, from its start to `p`, is at least [`MIN_SEGMENT`] long;
//! - the run is at least [`PAUSE`] long, or [`LONG_PAUSE`] once the segment is
//!   [`LONG_SEGMENT`] long.
//!
//! A segment that reaches [`MAX_SEGMENT`] without such a pause is cut at the start of its
//! quietest frame in the last [`FORCED_LOOKBACK`] (the earliest one on a tie), so no segment
//! exceeds the models' 30 s windows. Every cut records the frame end `p` at which it was
//! decided: a take whose fence is `F` uses exactly the cuts decided at `p ≤ F`, because a
//! decode of `[0, F)` sees nothing after `F` (the release-time tail is `[last cut, F)`).
//!
//! The constants (3 s minimum, 600 ms pauses, 300 ms once a segment passes 8 s) give each
//! decode a few seconds of context while still cutting often enough in long holds that the
//! release-time tail stays short.

use crate::gate::{FRAME, SpeechGate, threshold};

const MS: u64 = parliq_core::CANONICAL_RATE_HZ as u64 / 1000;
/// Shortest segment a pause may close.
pub const MIN_SEGMENT: u64 = 3_000 * MS;
/// Pause that closes a segment.
pub const PAUSE: u64 = 600 * MS;
/// Segment length after which [`LONG_PAUSE`] is enough.
pub const LONG_SEGMENT: u64 = 8_000 * MS;
/// Pause that closes a long segment.
pub const LONG_PAUSE: u64 = 300 * MS;
/// Longest segment; reaching it forces a cut.
pub const MAX_SEGMENT: u64 = 24_000 * MS;
/// How far back a forced cut looks for the quietest frame.
pub const FORCED_LOOKBACK: u64 = 4_000 * MS;
/// Frames kept for a forced cut's look-back.
const LOOKBACK_FRAMES: usize = (FORCED_LOOKBACK / FRAME) as usize;

/// One cut: segments end and start at `at`; the rule decided it at frame end `decided_at`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cut {
    pub at: u64,
    pub decided_at: u64,
    /// No pause was found within [`MAX_SEGMENT`].
    pub forced: bool,
}

/// Incremental pause segmentation of one take. Allocates once.
pub struct PauseSegmenter {
    gate: SpeechGate,
    /// Start of the open segment.
    seg_start: u64,
    heard_speech: bool,
    /// Non-speech frames in a row, ending at the last frame.
    quiet_frames: u64,
    /// Speech frames per completed frame since the take began, by frame index (for
    /// [`speech_in`](Self::speech_in)); one bit a frame.
    speech: Vec<u64>,
    /// `(frame start, band rms)` of the last frames, oldest first, for a forced cut.
    recent: std::collections::VecDeque<(u64, f32)>,
    cuts: Vec<Cut>,
}

impl Default for PauseSegmenter {
    fn default() -> Self {
        Self::new()
    }
}

impl PauseSegmenter {
    pub fn new() -> Self {
        Self {
            gate: SpeechGate::new(),
            seg_start: 0,
            heard_speech: false,
            quiet_frames: 0,
            speech: Vec::new(),
            recent: std::collections::VecDeque::with_capacity(LOOKBACK_FRAMES),
            cuts: Vec::new(),
        }
    }

    /// Take samples pushed so far.
    pub fn next(&self) -> u64 {
        self.gate.next()
    }

    /// Pushes the take's next contiguous samples; returns the cuts they completed.
    pub fn push(&mut self, mut samples: &[f32]) -> &[Cut] {
        let before = self.cuts.len();
        // At most one frame per gate push: each frame's noise estimate must see exactly the
        // frames before it, whatever the push size (the gate keeps only 128 frame stats).
        while !samples.is_empty() {
            let room = (FRAME - self.gate.next() % FRAME) as usize;
            let (now, rest) = samples.split_at(room.min(samples.len()));
            samples = rest;
            let mut done = None;
            self.gate.push(now, |f| done = Some(f));
            if let Some(f) = done {
                self.frame(f);
            }
        }
        &self.cuts[before..]
    }

    /// One completed gate frame through the rule.
    fn frame(&mut self, f: crate::gate::FrameStat) {
        {
            let end = f.start + FRAME;
            let thr = threshold(self.gate.noise_before(f.start).map(|n| n.n10));
            let speech = f.valid && f.rms > thr;
            let idx = (f.start / FRAME) as usize;
            if self.speech.len() * 64 <= idx {
                self.speech.push(0);
            }
            if speech {
                self.speech[idx / 64] |= 1 << (idx % 64);
            }
            if self.recent.len() == LOOKBACK_FRAMES {
                self.recent.pop_front();
            }
            self.recent.push_back((f.start, f.rms));
            if speech {
                self.heard_speech = true;
                self.quiet_frames = 0;
            } else {
                self.quiet_frames += 1;
            }
            let len = end - self.seg_start;
            let pause = if len >= LONG_SEGMENT {
                LONG_PAUSE
            } else {
                PAUSE
            };
            if !speech
                && self.heard_speech
                && len >= MIN_SEGMENT
                && self.quiet_frames * FRAME >= pause
            {
                let at = end - self.quiet_frames * FRAME / 2 / FRAME * FRAME;
                self.cut(at, end, false);
            } else if len >= MAX_SEGMENT {
                // Quietest frame in the look-back, earliest on a tie; never the segment start.
                let at = self
                    .recent
                    .iter()
                    .filter(|(s, _)| *s > self.seg_start)
                    .fold(None::<(u64, f32)>, |best, &(s, r)| match best {
                        Some((_, br)) if br <= r => best,
                        _ => Some((s, r)),
                    })
                    .map_or(end, |(s, _)| s);
                self.cut(at, end, true);
            }
        }
    }

    fn cut(&mut self, at: u64, decided_at: u64, forced: bool) {
        self.cuts.push(Cut {
            at,
            decided_at,
            forced,
        });
        self.seg_start = at;
        // The frames between the cut and the decision belong to the new segment: a forced
        // cut may leave speech there; a pause cut leaves only the pause's second half.
        let first = (at / FRAME) as usize;
        let last = (decided_at / FRAME) as usize;
        self.heard_speech = (first..last).any(|i| self.frame_is_speech(i));
        self.quiet_frames = if forced {
            (first..last)
                .rev()
                .take_while(|&i| !self.frame_is_speech(i))
                .count() as u64
        } else {
            0
        };
    }

    fn frame_is_speech(&self, idx: usize) -> bool {
        self.speech
            .get(idx / 64)
            .is_some_and(|w| w & (1 << (idx % 64)) != 0)
    }

    /// Every cut so far.
    pub fn cuts(&self) -> &[Cut] {
        &self.cuts
    }

    /// The cuts a take fenced at `fence` uses: those decided at or before it.
    pub fn cuts_for(&self, fence: u64) -> impl Iterator<Item = &Cut> {
        self.cuts.iter().filter(move |c| c.decided_at <= fence)
    }

    /// Whether any whole frame in `[start, end)` was speech.
    pub fn speech_in(&self, start: u64, end: u64) -> bool {
        let first = start.div_ceil(FRAME) as usize;
        let last = (end / FRAME) as usize;
        (first..last).any(|i| self.frame_is_speech(i))
    }
}

/// The segments of a take fenced at `fence`: `[0, c1), [c1, c2) … [cn, fence)`, from the
/// cuts decided by `fence`. The last one may be empty only when a cut sits on the fence.
pub fn segments(cuts: &[Cut], fence: u64) -> Vec<std::ops::Range<u64>> {
    let mut out = Vec::new();
    let mut start = 0;
    for c in cuts.iter().filter(|c| c.decided_at <= fence) {
        out.push(start..c.at);
        start = c.at;
    }
    out.push(start..fence);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic noise at a level in dBFS (xorshift).
    fn noise(ms: u64, db: f32, seed: &mut u32) -> Vec<f32> {
        let amp = 10f32.powf(db / 20.0) * 3f32.sqrt();
        (0..ms * MS)
            .map(|_| {
                *seed ^= *seed << 13;
                *seed ^= *seed >> 17;
                *seed ^= *seed << 5;
                amp * ((*seed as f32 / u32::MAX as f32) * 2.0 - 1.0)
            })
            .collect()
    }

    /// `(speech_ms, pause_ms)` parts: syllable-like bursts with 60 ms dips, over a room floor.
    fn utterance(parts: &[(u64, u64)]) -> Vec<f32> {
        let mut seed = 7;
        let mut a = Vec::new();
        for &(speech, pause) in parts {
            let mut left = speech;
            while left > 0 {
                let burst = if left <= 360 { left } else { 240 };
                a.extend(noise(burst, -20.0, &mut seed));
                left -= burst;
                if left > 0 {
                    a.extend(noise(60, -70.0, &mut seed));
                    left -= 60;
                }
            }
            a.extend(noise(pause, -70.0, &mut seed));
        }
        a
    }

    fn cuts(audio: &[f32], block: usize) -> Vec<Cut> {
        let mut s = PauseSegmenter::new();
        for b in audio.chunks(block) {
            s.push(b);
        }
        s.cuts().to_vec()
    }

    // Protects the ADR-109 segmentation rule: cut points (and their decision points) are the
    // same for every push size, so live, re-run, recovery and the worker cut identically;
    // short segments and short pauses don't cut; long segments cut at shorter pauses; a
    // segment never exceeds MAX_SEGMENT.
    #[test]
    fn cut_rule_table() {
        let ms = |c: &Cut| (c.at / MS, c.decided_at / MS, c.forced);
        type Case = (&'static str, Vec<f32>, &'static [(u64, u64, bool)]);
        let cases: &[Case] = &[
            (
                "one 600 ms pause after 4 s cuts mid-pause",
                utterance(&[(4_000, 1_000), (2_000, 0)]),
                &[(4_320, 4_620, false)],
            ),
            (
                "pauses inside the first 3 s don't cut",
                utterance(&[(800, 650), (800, 650), (2_000, 800), (500, 0)]),
                &[(5_220, 5_520, false)],
            ),
            (
                "400 ms pause cuts only after 8 s",
                utterance(&[(5_000, 400), (4_000, 400), (1_000, 0)]),
                &[(9_580, 9_720, false)],
            ),
            (
                "leading silence alone never cuts",
                {
                    let mut a = vec![0.0; 5 * 16_000];
                    a.extend(utterance(&[(2_000, 0)]));
                    a
                },
                &[],
            ),
        ];
        for (name, audio, want) in cases {
            for block in [160usize, 320, 1_000, 4_096, audio.len().max(1)] {
                let got: Vec<_> = cuts(audio, block).iter().map(ms).collect();
                assert_eq!(&got, want, "{name} (block {block})");
            }
        }
        // 30 s of continuous speech: forced cuts, every segment ≤ MAX_SEGMENT.
        let long = utterance(&[(30_000, 0)]);
        let c = cuts(&long, 512);
        assert!(!c.is_empty() && c.iter().all(|c| c.forced));
        let segs = segments(&c, long.len() as u64);
        assert!(
            segs.iter().all(|s| s.end - s.start <= MAX_SEGMENT),
            "{segs:?}"
        );
        assert_eq!(
            c,
            cuts(&long, 333),
            "forced cuts don't depend on the push size"
        );
        assert_eq!(c, cuts(&long, long.len()), "one push of the whole take");
    }

    // Protects the fence rule: a take fenced at F uses only the cuts decided by F, exactly
    // what a batch run over [0, F) finds (so a re-run of the delivered take segments alike).
    #[test]
    fn fence_selects_the_cuts_a_batch_run_finds() {
        let audio = utterance(&[(4_000, 1_000), (4_000, 1_000), (2_000, 500)]);
        let mut live = PauseSegmenter::new();
        live.push(&audio);
        for fence in (2_000..audio.len() as u64).step_by(1_234) {
            let live_cuts: Vec<Cut> = live.cuts_for(fence).copied().collect();
            let batch = cuts(&audio[..fence as usize], 640);
            assert_eq!(live_cuts, batch, "fence {fence}");
            assert_eq!(segments(live.cuts(), fence), segments(&batch, fence));
        }
    }
}
