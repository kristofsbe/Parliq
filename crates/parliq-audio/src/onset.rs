//! Onset-clip detector (03 · Ready cue, start coverage and onset check).
//!
//! Acoustic evidence that speech was already under way when a cold take's first sample
//! arrived. It only flags: it never pads, synthesizes or reorders speech.
//!
//! 1. [`OnsetDetector`] (`EarlyGate`): the gate is active in either of the first two valid
//!    20 ms frames of a cold take, against `max(0.00050, 4 · N_ref)`, where `N_ref` is the
//!    last `N10` from the previous epoch on the same device if it's under 10 min old, else
//!    the floor alone (frames 1–2 can't estimate their own noise).
//! 2. [`early_first_word`] (`EarlyFirstWord`): the engine's first decoded word starts within
//!    160 ms (two encoder frames) of the first valid sample.

use crate::gate::{self, FrameStat};
use parliq_core::{CaptureStart, OnsetEvidence, SampleIndex};
use std::time::Duration;

/// 160 ms at 16 kHz (03: initial, two encoder frames).
pub const EARLY_FIRST_WORD_SAMPLES: u64 = 2_560;
/// `N_ref` older than this is ignored (03).
pub const NOISE_REF_MAX_AGE: Duration = Duration::from_secs(600);

/// The last reliable `N10` of an epoch, remembered for the next cold take on that device.
#[derive(Clone, Debug, PartialEq)]
pub struct NoiseRef {
    /// Device identity (the prepared route's name and geometry).
    pub device: String,
    pub n10: f32,
    /// Host time the estimate was taken.
    pub at_ns: u64,
}

impl NoiseRef {
    /// `N_ref` for a cold take on `device` starting at `now_ns`, if still usable.
    pub fn usable(&self, device: &str, now_ns: u64) -> Option<f32> {
        let fresh = now_ns.saturating_sub(self.at_ns) < NOISE_REF_MAX_AGE.as_nanos() as u64;
        (self.device == device && fresh).then_some(self.n10)
    }
}

/// `EarlyGate` evidence from the first two valid frames of a cold take.
#[derive(Clone, Copy, Debug)]
pub struct OnsetDetector {
    threshold: f32,
    /// Valid frames still to inspect; 0 = finished (or a warm take).
    remaining: u8,
}

impl OnsetDetector {
    pub fn new(start: CaptureStart, n_ref: Option<f32>) -> Self {
        Self {
            threshold: gate::threshold(n_ref),
            remaining: match start {
                CaptureStart::Cold => 2,
                CaptureStart::Warm => 0,
            },
        }
    }

    /// Feed every completed gate frame in order; returns the evidence once, when it fires.
    pub fn frame(&mut self, f: FrameStat) -> Option<OnsetEvidence> {
        if self.remaining == 0 || !f.valid {
            return None;
        }
        self.remaining -= 1;
        if f.rms > self.threshold {
            self.remaining = 0;
            return Some(OnsetEvidence::EarlyGate);
        }
        None
    }
}

/// The engine-side rule: `first_word_start` (take coordinates, lead-in removed) within
/// 160 ms of `first_valid` (the take's first trustworthy sample, `SampleIndex(0)` for a cold
/// take) flags `EarlyFirstWord`. Cold takes only; the coordinator calls this when the engine
/// reports `FirstWordTiming` and forwards a hit like any other onset evidence.
pub fn early_first_word(
    start: CaptureStart,
    first_valid: SampleIndex,
    first_word_start: SampleIndex,
) -> Option<OnsetEvidence> {
    (start == CaptureStart::Cold
        && first_word_start.0.saturating_sub(first_valid.0) < EARLY_FIRST_WORD_SAMPLES)
        .then_some(OnsetEvidence::EarlyFirstWord)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gate::SpeechGate;

    fn first_frames(signal: impl Fn(usize) -> f32, n_ref: Option<f32>) -> Option<OnsetEvidence> {
        let s: Vec<f32> = (0..1_600).map(signal).collect();
        let mut g = SpeechGate::new();
        let mut d = OnsetDetector::new(CaptureStart::Cold, n_ref);
        let mut hit = None;
        g.push(&s, |f| hit = hit.or(d.frame(f)));
        hit
    }

    fn speech(i: usize) -> f32 {
        0.03 * (2.0 * std::f32::consts::PI * 500.0 * i as f32 / 16_000.0).sin()
    }

    // Protects 03 onset-clip detector (fixtures O1–O4): speech in frame 1 or 2 of a cold take
    // flags EarlyGate; speech from frame 3 doesn't; a noisy N_ref raises the bar.
    #[test]
    fn early_gate_uses_first_two_frames() {
        assert_eq!(
            first_frames(speech, None),
            Some(OnsetEvidence::EarlyGate),
            "O1 speech from the first sample"
        );
        assert_eq!(
            first_frames(|i| if i >= 320 { speech(i) } else { 0.0 }, None),
            Some(OnsetEvidence::EarlyGate),
            "O2 speech starting in frame 2"
        );
        assert_eq!(
            first_frames(|i| if i >= 640 { speech(i) } else { 0.0 }, None),
            None,
            "O3 speech from frame 3 is a reaction, not a clip"
        );
        let soft = |i: usize| speech(i) / 30.0; // band RMS ≈ 0.0007
        assert_eq!(first_frames(soft, None), Some(OnsetEvidence::EarlyGate));
        assert_eq!(
            first_frames(soft, Some(0.000_3)),
            None,
            "O4 N_ref 0.0003 → threshold 0.0012"
        );
        let mut warm = OnsetDetector::new(CaptureStart::Warm, None);
        assert_eq!(
            warm.frame(FrameStat {
                start: 0,
                rms: 1.0,
                valid: true
            }),
            None
        );
    }

    // Protects 03 N_ref rule: another device or an estimate ≥ 10 min old is ignored.
    #[test]
    fn noise_ref_is_device_and_age_bound() {
        let r = NoiseRef {
            device: "MacBook Pro Microphone".into(),
            n10: 0.001,
            at_ns: 1_000,
        };
        assert_eq!(
            r.usable("MacBook Pro Microphone", 1_000 + 599_000_000_000),
            Some(0.001)
        );
        assert_eq!(
            r.usable("MacBook Pro Microphone", 1_000 + 600_000_000_000),
            None
        );
        assert_eq!(r.usable("USB Mic", 2_000), None);
    }

    // Protects 03 onset rule 2: a first word inside 160 ms of the first valid sample flags a
    // cold take, never a warm one.
    #[test]
    fn early_first_word_rule() {
        let cold = CaptureStart::Cold;
        let z = SampleIndex(0);
        assert_eq!(
            early_first_word(cold, z, SampleIndex(2_559)),
            Some(OnsetEvidence::EarlyFirstWord)
        );
        assert_eq!(early_first_word(cold, z, SampleIndex(2_560)), None);
        assert_eq!(
            early_first_word(CaptureStart::Warm, z, SampleIndex(0)),
            None
        );
    }
}
