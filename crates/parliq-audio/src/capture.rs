//! The capture owner (03 · Capture states, Ready cue, Clocks and release).
//!
//! One ingress thread owns the [`MicDriver`] and the raw ring's consumer. It writes every
//! block into the native-rate [`PreRoll`], admits a take through the one coverage test,
//! resamples the take from its start index to the canonical 16 kHz (`SampleIndex(0)` is the
//! take's first sample, pre-roll included), projects the release fence from the physical
//! key-up and cuts the take there. After an accepted take the device stays live for the warm
//! window, feeding only the pre-roll; otherwise it returns to the prepared state (ADR-036).
//!
//! M1 scope: the fence is the key-up projection plus the 120 ms base tail. The speech gate's
//! quiet shortcut and tail extension (03 step 4) arrive with the gate.

use crate::preroll::{Coverage, PreRoll};
use crate::resample::Resampler;
use crate::ring::{RingConfig, RingConsumer, raw_ring};
use parliq_core::{
    CANONICAL_RATE_HZ, CaptureStart, CoverageCause, GestureId, ReleaseFence, SampleIndex,
    StartCoverage,
};
use parliq_platform::{DeviceGeometry, FrozenCapture, MicDriver, SourceError};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, Thread};
use std::time::Duration;

const NS_PER_MS: u64 = 1_000_000;

#[derive(Clone, Debug)]
pub struct CaptureConfig {
    pub capture: FrozenCapture,
    /// Input channel taken from multichannel devices (03 step 2: initial channel 0).
    pub channel: usize,
    /// `None` = `audio.warm_window = off`.
    pub warm_window: Option<Duration>,
    pub preroll_ms: u32,
    pub lookback_ms: u32,
    pub base_tail_ms: u32,
    /// No first block this long after a start interrupts the take (03 step 5: initial 750 ms).
    pub first_block_timeout: Duration,
    /// Monotonic host nanoseconds in the key-event and audio clock domain.
    pub clock: fn() -> u64,
}

impl CaptureConfig {
    pub fn new(clock: fn() -> u64) -> Self {
        Self {
            capture: FrozenCapture {
                track: parliq_core::TrackId::Mic,
                device_uid: None,
                settings_revision: None,
            },
            channel: 0,
            warm_window: Some(Duration::from_secs(120)),
            preroll_ms: 450,
            lookback_ms: 300,
            base_tail_ms: 120,
            first_block_timeout: Duration::from_millis(750),
            clock,
        }
    }
}

/// Coordinator → capture owner. Gesture-scoped: a command for another gesture is ignored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureCmd {
    /// Physical press: start the mic if needed and admit a take once coverage is known.
    Arm {
        gesture: GestureId,
        press_ns: u64,
    },
    /// The gesture passed the intent threshold: it may start the warm window.
    Accept {
        gesture: GestureId,
    },
    /// Physical key-up: project the fence and finish the take.
    Release {
        gesture: GestureId,
        key_up_ns: u64,
    },
    /// Short press or chord: drop the take; never starts or extends the warm window.
    Abandon {
        gesture: GestureId,
    },
    /// Esc on an accepted take: drop the take without a fence.
    Cancel {
        gesture: GestureId,
    },
    Shutdown,
}

/// How a take's start relates to the press (03 · Ready cue, start coverage).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartReport {
    pub start: CaptureStart,
    pub coverage: StartCoverage,
    pub start_uncovered_us: i64,
    /// Host time of the take's first sample minus the press, µs.
    pub sample_ready_us: i64,
    /// Host time of `SampleIndex(0)`.
    pub origin_host_ns: u64,
}

/// What the capture owner reports, called on the ingress thread. Implementations hand off
/// and return quickly.
pub trait CaptureOutput: Send {
    fn ready(&mut self, gesture: GestureId, report: StartReport);
    /// Canonical take audio, contiguous from `SampleIndex(0)`, never past the fence.
    fn audio(&mut self, gesture: GestureId, start: SampleIndex, samples: &[f32]);
    fn fence(&mut self, gesture: GestureId, fence: ReleaseFence);
    fn failed(&mut self, gesture: Option<GestureId>, error: String);
    /// The device went live or stopped (the warm indicator).
    fn mic(&mut self, live: bool);
}

/// `Send` handle to the capture owner thread.
#[derive(Clone)]
pub struct CaptureHandle {
    tx: Sender<CaptureCmd>,
    thread: Thread,
}

impl CaptureHandle {
    /// Spawns the ingress thread; `make_driver` runs on it, so the driver never moves.
    pub fn spawn<D, F>(
        make_driver: F,
        config: CaptureConfig,
        output: Box<dyn CaptureOutput>,
    ) -> std::io::Result<Self>
    where
        D: MicDriver,
        F: FnOnce() -> D + Send + 'static,
    {
        let (tx, rx) = mpsc::channel();
        let join = thread::Builder::new()
            .name("parliq-ingress".into())
            .spawn(move || {
                let mut owner = Owner::new(make_driver(), config, output, rx);
                owner.run();
            })?;
        Ok(Self {
            tx,
            thread: join.thread().clone(),
        })
    }

    pub fn send(&self, cmd: CaptureCmd) {
        if self.tx.send(cmd).is_ok() {
            self.thread.unpark();
        }
    }
}

struct Prepared {
    geometry: DeviceGeometry,
    ring: RingConsumer,
    preroll: PreRoll,
    rate: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mic {
    Stopped,
    /// Started at host ns; first block not seen yet.
    Starting(u64),
    Live,
}

enum Phase {
    /// Waiting for coverage (cold open in progress).
    Pending,
    Live {
        next_native: u64,
        origin_ns: u64,
        rs: Resampler,
        fence: Option<ReleaseFence>,
    },
}

struct Take {
    gesture: GestureId,
    press_ns: u64,
    accepted: bool,
    /// The warm-window deadline that was running at the press, if any.
    resume_warm: Option<u64>,
    key_up_ns: Option<u64>,
    phase: Phase,
}

struct Owner<D: MicDriver> {
    driver: D,
    cfg: CaptureConfig,
    out: Box<dyn CaptureOutput>,
    rx: Receiver<CaptureCmd>,
    prepared: Option<Prepared>,
    mic: Mic,
    warm_until: Option<u64>,
    take: Option<Take>,
    scratch: Vec<f32>,
    canon: Vec<f32>,
}

impl<D: MicDriver> Owner<D> {
    fn new(
        driver: D,
        cfg: CaptureConfig,
        out: Box<dyn CaptureOutput>,
        rx: Receiver<CaptureCmd>,
    ) -> Self {
        Self {
            driver,
            cfg,
            out,
            rx,
            prepared: None,
            mic: Mic::Stopped,
            warm_until: None,
            take: None,
            scratch: Vec::with_capacity(8192),
            canon: Vec::with_capacity(4096),
        }
    }

    fn now(&self) -> u64 {
        (self.cfg.clock)()
    }

    fn run(&mut self) {
        if let Err(e) = self.ensure_prepared() {
            self.out.failed(None, e.to_string());
        }
        loop {
            match self.wait_timeout() {
                Some(t) => thread::park_timeout(t),
                None => thread::park(),
            }
            while let Ok(cmd) = self.rx.try_recv() {
                if cmd == CaptureCmd::Shutdown {
                    self.stop_mic();
                    let _ = self.driver.close();
                    return;
                }
                self.command(cmd);
            }
            self.drain();
            self.tick();
        }
    }

    fn wait_timeout(&self) -> Option<Duration> {
        match (self.mic, &self.take) {
            (Mic::Stopped, None) => None,
            (_, Some(_)) => Some(Duration::from_millis(20)),
            // Warm idle: producer wakes are off; drain on a ≤ 100 ms timer (ADR-036).
            (_, None) => Some(Duration::from_millis(100)),
        }
    }

    /// Prepares the device `capture` resolves to, re-preparing when the route changed.
    fn ensure_prepared(&mut self) -> Result<(), SourceError> {
        let geometry = self.driver.probe(&self.cfg.capture)?;
        if self
            .prepared
            .as_ref()
            .is_some_and(|p| p.geometry == geometry)
        {
            return Ok(());
        }
        self.stop_mic();
        let _ = self.driver.close();
        self.prepared = None;
        let slice = (geometry.slice_frames as usize).max(64);
        let ring_cfg = RingConfig::for_duration(
            Duration::from_millis(600),
            geometry.rate_hz.max(8_000.0),
            slice,
            (slice * 2).max(1024),
            geometry.channels.max(1) as usize,
        );
        let (producer, ring) = raw_ring(ring_cfg, Some(thread::current()));
        let (_, format) = self.driver.prepare(&self.cfg.capture, Box::new(producer))?;
        let rate = format.native_rate_hz.round() as u32;
        let mut preroll = PreRoll::new(rate, PreRoll::samples_for_ms(rate, self.cfg.preroll_ms));
        preroll.start_epoch(CoverageCause::Cold);
        self.prepared = Some(Prepared {
            geometry,
            ring,
            preroll,
            rate,
        });
        Ok(())
    }

    fn start_mic(&mut self) -> Result<(), SourceError> {
        if self.mic != Mic::Stopped {
            return Ok(());
        }
        self.ensure_prepared()?;
        let now = self.now();
        if let Some(p) = self.prepared.as_mut() {
            // Discard anything left from the previous epoch before the new one begins.
            p.ring.drain(|_, _| {});
            p.preroll.start_epoch(CoverageCause::Cold);
            p.ring.set_notify(true);
        }
        self.driver.start()?;
        self.mic = Mic::Starting(now);
        self.out.mic(true);
        Ok(())
    }

    fn stop_mic(&mut self) {
        if self.mic == Mic::Stopped {
            return;
        }
        if let Err(e) = self.driver.stop() {
            self.out.failed(None, e.to_string());
        }
        self.mic = Mic::Stopped;
        self.warm_until = None;
        self.out.mic(false);
    }

    fn command(&mut self, cmd: CaptureCmd) {
        match cmd {
            CaptureCmd::Arm { gesture, press_ns } => self.arm(gesture, press_ns),
            CaptureCmd::Accept { gesture } => {
                if let Some(t) = self.take.as_mut().filter(|t| t.gesture == gesture) {
                    t.accepted = true;
                }
            }
            CaptureCmd::Release { gesture, key_up_ns } => {
                if let Some(t) = self.take.as_mut().filter(|t| t.gesture == gesture) {
                    t.key_up_ns = Some(key_up_ns);
                    t.accepted = true;
                }
                self.project_fence();
            }
            CaptureCmd::Abandon { gesture } => {
                let Some(t) = self.take.take_if(|t| t.gesture == gesture) else {
                    return;
                };
                // An abandoned press never starts or extends the warm window (03): a window
                // that was already open keeps its old deadline.
                match t.resume_warm {
                    Some(until) => self.go_warm(until),
                    None => self.stop_mic(),
                }
            }
            CaptureCmd::Cancel { gesture } => {
                if let Some(t) = self.take.take_if(|t| t.gesture == gesture) {
                    // An accepted take: a quick redo should find the mic warm.
                    self.after_accepted(t.resume_warm);
                }
            }
            CaptureCmd::Shutdown => {}
        }
    }

    fn arm(&mut self, gesture: GestureId, press_ns: u64) {
        // A fresh press bounds a take still in its tail at this press (03 step 5).
        if let Some(t) = self.take.as_mut()
            && let Phase::Live {
                origin_ns, fence, ..
            } = &mut t.phase
        {
            let bound = project(press_ns, *origin_ns);
            match fence {
                Some(f) if f.fence_sample > bound => f.fence_sample = bound,
                None => {
                    t.key_up_ns = Some(press_ns);
                    *fence = Some(ReleaseFence {
                        key_up_sample: SampleIndex(bound.0),
                        fence_sample: bound,
                        key_up_host_ns: press_ns,
                        extended_for_speech: false,
                    });
                }
                _ => {}
            }
            self.drain();
            self.finish_if_fenced();
        }
        if let Some(old) = self.take.take() {
            self.out
                .failed(Some(old.gesture), "superseded by a new press".into());
        }
        if self.mic == Mic::Stopped {
            if let Err(e) = self.start_mic() {
                self.out.failed(Some(gesture), e.to_string());
                return;
            }
        } else if let Some(p) = self.prepared.as_ref() {
            p.ring.set_notify(true);
        }
        let resume_warm = self.warm_until.take();
        self.take = Some(Take {
            gesture,
            press_ns,
            accepted: false,
            resume_warm,
            key_up_ns: None,
            phase: Phase::Pending,
        });
        self.drain();
        self.tick();
    }

    /// Drains the ring into the pre-roll and feeds the live take block by block.
    fn drain(&mut self) {
        let Some(p) = self.prepared.as_mut() else {
            return;
        };
        let channel = self.cfg.channel;
        let take = &mut self.take;
        let out = &mut self.out;
        let scratch = &mut self.scratch;
        let canon = &mut self.canon;
        let mut blocks = 0usize;
        p.ring.drain(|meta, samples| {
            blocks += 1;
            p.preroll.write_block(meta, samples, channel);
            if let Some(t) = take.as_mut()
                && let Phase::Live {
                    next_native,
                    rs,
                    fence,
                    ..
                } = &mut t.phase
            {
                scratch.clear();
                let to = p.preroll.next_index();
                p.preroll.read(*next_native, to, scratch);
                *next_native = to;
                canon.clear();
                let first = rs.produced();
                rs.process(scratch, canon);
                emit(out.as_mut(), t.gesture, first, canon, fence.as_ref());
            }
        });
        if blocks > 0 && matches!(self.mic, Mic::Starting(_)) {
            self.mic = Mic::Live;
        }
        if p.ring.take_overflow()
            && let Some(t) = take.as_ref()
        {
            tracing::warn!(gesture = t.gesture.0, "capture ring overflow");
        }
    }

    fn tick(&mut self) {
        let now = self.now();
        // Coverage for a pending take.
        if let Some(t) = self.take.as_mut()
            && matches!(t.phase, Phase::Pending)
            && let Some(p) = self.prepared.as_mut()
        {
            let lookback = PreRoll::samples_for_ms(p.rate, self.cfg.lookback_ms) as u64;
            if let Coverage::Ready(dec) = p.preroll.coverage(t.press_ns, lookback) {
                let origin_ns =
                    (i128::from(t.press_ns) + i128::from(dec.start_rel_us) * 1000) as u64;
                self.out.ready(
                    t.gesture,
                    StartReport {
                        start: dec.start,
                        coverage: dec.coverage,
                        start_uncovered_us: dec.start_uncovered_us,
                        sample_ready_us: dec.start_rel_us,
                        origin_host_ns: origin_ns,
                    },
                );
                let mut rs = Resampler::new(p.rate, CANONICAL_RATE_HZ);
                self.scratch.clear();
                let to = p.preroll.next_index();
                p.preroll.read(dec.start_index, to, &mut self.scratch);
                self.canon.clear();
                rs.process(&self.scratch, &mut self.canon);
                t.phase = Phase::Live {
                    next_native: to,
                    origin_ns,
                    rs,
                    fence: None,
                };
                emit(self.out.as_mut(), t.gesture, 0, &self.canon, None);
                self.project_fence();
            }
        }
        // Watchdog: a start that never delivered audio.
        if let Mic::Starting(at) = self.mic
            && now.saturating_sub(at) > self.cfg.first_block_timeout.as_nanos() as u64
        {
            let gesture = self.take.take().map(|t| t.gesture);
            let name = self
                .prepared
                .as_ref()
                .map(|p| p.geometry.name.clone())
                .unwrap_or_default();
            self.out.failed(gesture, format!("no audio from {name}"));
            self.stop_mic();
            self.prepared = None;
            let _ = self.driver.close();
        }
        self.finish_if_fenced();
        // Warm window expiry.
        if self.take.is_none()
            && let Some(until) = self.warm_until
            && now >= until
        {
            self.stop_mic();
        }
    }

    /// Computes the fence once both the key-up and the take origin are known.
    fn project_fence(&mut self) {
        let tail = u64::from(self.cfg.base_tail_ms) * u64::from(CANONICAL_RATE_HZ) / 1000;
        if let Some(t) = self.take.as_mut()
            && let Some(key_up_ns) = t.key_up_ns
            && let Phase::Live {
                origin_ns, fence, ..
            } = &mut t.phase
            && fence.is_none()
        {
            let key_up = project(key_up_ns, *origin_ns);
            *fence = Some(ReleaseFence {
                key_up_sample: key_up,
                fence_sample: SampleIndex(key_up.0 + tail),
                key_up_host_ns: key_up_ns,
                extended_for_speech: false,
            });
        }
        self.finish_if_fenced();
    }

    fn finish_if_fenced(&mut self) {
        let done = self.take.as_ref().is_some_and(|t| match &t.phase {
            Phase::Live {
                rs, fence: Some(f), ..
            } => rs.produced() >= f.fence_sample.0,
            _ => false,
        });
        if !done {
            return;
        }
        let Some(t) = self.take.take() else { return };
        if let Phase::Live { fence: Some(f), .. } = t.phase {
            self.out.fence(t.gesture, f);
        }
        if t.accepted {
            self.after_accepted(t.resume_warm);
        } else {
            match t.resume_warm {
                Some(until) => self.go_warm(until),
                None => self.stop_mic(),
            }
        }
    }

    /// An accepted take ended: start the warm window (never while the input is Bluetooth),
    /// or return to the prepared state.
    fn after_accepted(&mut self, resume: Option<u64>) {
        let bluetooth = self.prepared.as_ref().is_some_and(|p| p.geometry.bluetooth);
        match (self.cfg.warm_window, bluetooth) {
            (Some(w), false) => {
                let until = self.now() + w.as_nanos() as u64;
                self.go_warm(resume.map_or(until, |r| r.max(until)));
            }
            _ => self.stop_mic(),
        }
    }

    fn go_warm(&mut self, until: u64) {
        self.warm_until = Some(until);
        if let Some(p) = self.prepared.as_ref() {
            p.ring.set_notify(false);
        }
    }
}

/// `ceil((t - origin) · 16 kHz)`, clamped at 0 (03 step 4).
fn project(t_ns: u64, origin_ns: u64) -> SampleIndex {
    let d = i128::from(t_ns) - i128::from(origin_ns);
    if d <= 0 {
        return SampleIndex(0);
    }
    let rate = i128::from(CANONICAL_RATE_HZ);
    let ns = i128::from(NS_PER_MS) * 1000;
    SampleIndex(((d * rate + ns - 1) / ns) as u64)
}

/// Sends `canon` (starting at `first`) to the output, cut at the fence.
fn emit(
    out: &mut dyn CaptureOutput,
    gesture: GestureId,
    first: u64,
    canon: &[f32],
    fence: Option<&ReleaseFence>,
) {
    let end = fence.map_or(u64::MAX, |f| f.fence_sample.0);
    if first >= end || canon.is_empty() {
        return;
    }
    let n = ((end - first) as usize).min(canon.len());
    out.audio(gesture, SampleIndex(first), &canon[..n]);
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects 03 step 4: key-up projects with ceil into the take's sample coordinates.
    #[test]
    fn key_up_projection_uses_ceil_and_clamps() {
        assert_eq!(project(1_000, 2_000), SampleIndex(0));
        assert_eq!(project(1_000_000_000, 0), SampleIndex(16_000));
        assert_eq!(project(1_000_000_001, 0), SampleIndex(16_001));
        assert_eq!(project(62_500, 0), SampleIndex(1));
        assert_eq!(project(62_501, 0), SampleIndex(2));
    }
}
