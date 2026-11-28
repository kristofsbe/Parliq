//! The capture owner (03 · Capture states, Ready cue, Clocks and release).
//!
//! One ingress thread owns the [`MicDriver`] and the raw ring's consumer. It writes every
//! block into the native-rate [`PreRoll`], admits a take through the one coverage test,
//! resamples the take from its start index to the canonical 16 kHz (`SampleIndex(0)` is the
//! take's first sample, pre-roll included), projects the release fence from the physical
//! key-up and cuts the take there. After an accepted take the device stays live for the warm
//! window, feeding only the pre-roll; otherwise it returns to the prepared state (ADR-036).
//!
//! Canonical audio is quantized once to PCM16 (03 step 2) and every consumer gets those
//! exact values: the engine as `i16 / 32768.0`, the spool as `i16`, so live and replay feed
//! identical input. The speech gate runs on the same samples; it drives the release fence
//! (03 step 4, [`crate::fence`]) and, on a cold take, the `EarlyGate` onset check
//! ([`crate::onset`]). After key-up, audio past what every possible fence includes is held
//! back until the fence decides, so the output never runs past the fence.
//!
//! With a [`SpoolFeed`] the owner also drives the take's spool lifecycle: open (provisional)
//! at `Arm`, acceptance, audio, hold at key-up (no syncs until the coordinator seals), the
//! fence, discard on abandon, a `Cancelled` seal on Esc and a `Partial` seal on interruption.
//! It only enqueues; the writer thread does the disk work.

use crate::fence::{FencePolicy, FenceStep, FenceTracker};
use crate::gate::SpeechGate;
use crate::onset::{NoiseRef, OnsetDetector};
use crate::preroll::{Coverage, PreRoll};
use crate::resample::Resampler;
use crate::ring::{RingConfig, RingConsumer, raw_ring};
use crate::spool::{EndReason, SpoolFeed, StartRecord};
use parliq_core::{
    CANONICAL_RATE_HZ, CaptureStart, CoverageCause, GestureId, OnsetEvidence, ReleaseFence,
    SampleIndex, StartCoverage, TakeId,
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
    /// `None` = `audio.warm_window = off`; `Duration::MAX` = `always`.
    pub warm_window: Option<Duration>,
    pub preroll_ms: u32,
    pub lookback_ms: u32,
    pub base_tail_ms: u32,
    /// No first block this long after a start interrupts the take (03 step 5: initial 750 ms).
    pub first_block_timeout: Duration,
    /// No advancing audio this long after the mic went live interrupts the take and closes
    /// the stalled device (03 step 5: watchdog active while capturing).
    pub stall_timeout: Duration,
    /// Bluetooth input: how long a leading exact-zero run may hold the ready cue back,
    /// from its first block (03 · Ready cue, ADR-051: initial 200 ms). After it the take
    /// starts with the next block, still `partial`.
    pub signal_wait: Duration,
    /// Monotonic host nanoseconds in the key-event and audio clock domain.
    pub clock: fn() -> u64,
}

impl CaptureConfig {
    pub fn new(clock: fn() -> u64) -> Self {
        Self {
            capture: FrozenCapture {
                track: parliq_core::TrackId::Mic,
                device_uid: None,
                prefer_non_bluetooth: true,
                settings_revision: None,
            },
            channel: 0,
            warm_window: Some(Duration::from_secs(120)),
            preroll_ms: 450,
            lookback_ms: 300,
            base_tail_ms: 120,
            first_block_timeout: Duration::from_millis(750),
            stall_timeout: Duration::from_millis(750),
            signal_wait: Duration::from_millis(200),
            clock,
        }
    }
}

/// Coordinator → capture owner. Gesture-scoped: a command for another gesture is ignored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureCmd {
    /// Physical press: start the mic if needed and admit a take once coverage is known.
    /// `take` names the take's spool directory and every spool notice.
    Arm {
        gesture: GestureId,
        take: TakeId,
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
    /// A new `audio.warm_window` (02b, applied live). It governs every window started
    /// from now on; a running idle window ends now if the new one is off or already over.
    SetWarmWindow(Option<Duration>),
    /// A new `audio.device` / `audio.channel` (02b, applied live between gestures): the
    /// platform device UID (`None` = system default), whether `SystemDefault` prefers a
    /// built-in input over Bluetooth, and the channel taken from multichannel devices. A
    /// changed device closes the prepared unit and any warm window, so the next press
    /// prepares the new one. Sent during a take, it waits for the take to end: a running
    /// take never changes input.
    SetInput {
        device_uid: Option<String>,
        prefer_non_bluetooth: bool,
        channel: usize,
    },
    /// OS audio device list or default input changed (03 §Device selection): re-resolve
    /// when idle, or drop the warm window after the current take so the next take re-probes.
    RouteChanged,
    /// The active hardware device died or its stream geometry broke (03 §Device selection):
    /// interrupt any active take and tear down the prepared unit immediately.
    DeviceLost(String),
    /// System sleep, screen lock or inactive console session (03, 08): cut any live take at
    /// its emitted audio, close hardware immediately and drop the prepared unit.
    Suspend,
    /// Settings › Microphone's live meter (13 §3.3.4, 02b `StartMicTest`) on or off. On, it
    /// runs the selected input if it's stopped and reports [`CaptureOutput::meter`] at most
    /// every [`METER_EVERY`]. Samples still go only to the pre-roll ring (no spool, no
    /// engine), and the meter never starts or extends the warm window: off again, a mic it
    /// opened stops unless a take or a real warm window holds it.
    Meter(bool),
    Shutdown,
}

/// The live meter's report interval: the warm-idle drain timer (ADR-036), so a meter on
/// an idle mic adds no wakeups beyond the ones a warm window has.
pub const METER_EVERY: Duration = Duration::from_millis(100);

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
    /// Acoustic evidence that a cold take's first word may be clipped (03 onset-clip
    /// detector), reported once, as soon as it is known (usually during the take).
    fn onset_suspected(&mut self, gesture: GestureId, evidence: OnsetEvidence);
    fn failed(&mut self, gesture: Option<GestureId>, error: String);
    /// A device gap inside the take was filled with silence (once per take). The take's
    /// audio is complete in length but not in content: it must not auto-paste (03).
    fn gap(&mut self, _gesture: GestureId) {}
    /// The device went live or stopped (the warm indicator).
    fn mic(&mut self, live: bool);
    /// The live meter (`CaptureCmd::Meter`): peak and RMS of the selected channel since
    /// the last report, as PCM16 magnitudes (0..=32767).
    fn meter(&mut self, _peak: u16, _rms: u16) {}
}

/// Peak and sum of squares since the last meter report.
#[derive(Default)]
struct MeterAcc {
    peak: f32,
    sum_sq: f64,
    n: u64,
    last_ns: u64,
}

impl MeterAcc {
    fn add(&mut self, samples: &[f32], channels: usize, channel: usize) {
        for s in samples.iter().skip(channel).step_by(channels.max(1)) {
            let a = if s.is_finite() { s.abs() } else { 0.0 };
            self.peak = self.peak.max(a);
            self.sum_sq += f64::from(a) * f64::from(a);
            self.n += 1;
        }
    }

    /// The report due at `now`, resetting the window.
    fn take(&mut self, now: u64) -> Option<(u16, u16)> {
        if self.n == 0 || now.saturating_sub(self.last_ns) < nanos(METER_EVERY) {
            return None;
        }
        let q = |v: f64| (v.clamp(0.0, 1.0) * 32_767.0).round() as u16;
        let out = (
            q(f64::from(self.peak)),
            q((self.sum_sq / self.n as f64).sqrt()),
        );
        *self = MeterAcc {
            last_ns: now,
            ..MeterAcc::default()
        };
        Some(out)
    }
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
        Self::spawn_with_spool(make_driver, config, output, None)
    }

    /// As [`spawn`](Self::spawn), also writing every take to the spool behind `spool`.
    pub fn spawn_with_spool<D, F>(
        make_driver: F,
        config: CaptureConfig,
        output: Box<dyn CaptureOutput>,
        spool: Option<SpoolFeed>,
    ) -> std::io::Result<Self>
    where
        D: MicDriver,
        F: FnOnce() -> D + Send + 'static,
    {
        let (tx, rx) = mpsc::channel();
        let join = thread::Builder::new()
            .name("parliq-ingress".into())
            .spawn(move || {
                let mut owner = Owner::new(make_driver(), config, output, rx, spool);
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

/// A take whose canonical stream is running.
struct Live {
    /// Pre-roll index of the take's canonical sample 0.
    start_native: u64,
    next_native: u64,
    origin_ns: u64,
    rs: Resampler,
    gate: SpeechGate,
    /// Quantized samples produced but not yet emitted; `held[0]` is sample `emitted`.
    held: Vec<i16>,
    nonfinite: u64,
    /// `CaptureOutput::gap` was sent for this take.
    gap_reported: bool,
    onset: OnsetDetector,
    /// Canonical samples already sent to the output and the spool.
    emitted: u64,
    /// Present once the key-up is known and the fence is still being decided.
    tracker: Option<FenceTracker>,
    fence: Option<ReleaseFence>,
    /// Pre-roll gap count when the take began: a later gap makes the clock unreliable for
    /// the quiet shortcut.
    gaps_at_start: u64,
}

enum Phase {
    /// Waiting for coverage (cold open in progress).
    Pending,
    Live(Box<Live>),
}

struct Take {
    gesture: GestureId,
    take: TakeId,
    press_ns: u64,
    accepted: bool,
    /// The warm-window deadline that was running at the press, if any.
    resume_warm: Option<u64>,
    key_up_ns: Option<u64>,
    phase: Phase,
}

/// Reusable per-block scratch buffers, allocated once and reused across takes.
struct Work {
    canon: Vec<f32>,
    q: Vec<i16>,
    f: Vec<f32>,
}

/// Where emitted audio goes.
struct Sinks<'a> {
    out: &'a mut dyn CaptureOutput,
    spool: Option<&'a mut SpoolFeed>,
    gesture: GestureId,
    take: TakeId,
}

/// Canonical samples a device gap's silence can still influence through the resampler.
const GAP_SMEAR: u64 = 64;

struct Owner<D: MicDriver> {
    driver: D,
    cfg: CaptureConfig,
    out: Box<dyn CaptureOutput>,
    rx: Receiver<CaptureCmd>,
    spool: Option<SpoolFeed>,
    prepared: Option<Prepared>,
    mic: Mic,
    /// Host time of the last block drained while `Mic::Live`, for the stall watchdog.
    last_block_ns: u64,
    warm_until: Option<u64>,
    take: Option<Take>,
    /// Released previous takes finishing their bounded tail while a new press is armed.
    draining: Vec<Take>,
    /// A `SetInput` that arrived during a take, applied once it ends.
    pending_input: Option<(Option<String>, bool, usize)>,
    /// A default-route / device-list change seen during a take; re-prepare once idle.
    route_dirty: bool,
    /// The last reliable `N10`, for the next cold take's onset check.
    noise_ref: Option<NoiseRef>,
    /// The live meter is on (`CaptureCmd::Meter`).
    meter: Option<MeterAcc>,
    scratch: Vec<f32>,
    work: Work,
}

impl<D: MicDriver> Owner<D> {
    fn new(
        driver: D,
        cfg: CaptureConfig,
        out: Box<dyn CaptureOutput>,
        rx: Receiver<CaptureCmd>,
        spool: Option<SpoolFeed>,
    ) -> Self {
        Self {
            driver,
            cfg,
            out,
            rx,
            spool,
            prepared: None,
            mic: Mic::Stopped,
            last_block_ns: 0,
            warm_until: None,
            take: None,
            draining: Vec::new(),
            pending_input: None,
            route_dirty: false,
            noise_ref: None,
            meter: None,
            scratch: Vec::with_capacity(8192),
            work: Work {
                canon: Vec::with_capacity(4096),
                q: Vec::with_capacity(4096),
                f: Vec::with_capacity(8192),
            },
        }
    }

    fn sinks<'a>(
        out: &'a mut Box<dyn CaptureOutput>,
        spool: &'a mut Option<SpoolFeed>,
        (gesture, take): (GestureId, TakeId),
    ) -> Sinks<'a> {
        Sinks {
            out: out.as_mut(),
            spool: spool.as_mut(),
            gesture,
            take,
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
            // Producer wakes are one-shot until re-armed; a block that landed meanwhile is
            // drained now instead of after the timer.
            let ring_empty = self.prepared.as_ref().is_none_or(|p| p.ring.arm_wake());
            if ring_empty {
                match self.wait_timeout() {
                    Some(t) => thread::park_timeout(t),
                    None => thread::park(),
                }
            }
            while let Ok(cmd) = self.rx.try_recv() {
                if cmd == CaptureCmd::Shutdown {
                    for t in self.draining.drain(..).chain(self.take.take()) {
                        if let Some(s) = self.spool.as_ref() {
                            s.interrupt(t.take, EndReason::Shutdown);
                        }
                    }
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
        if self.take.is_some() || !self.draining.is_empty() {
            return Some(Duration::from_millis(20));
        }
        match self.mic {
            Mic::Stopped => None,
            // Warm idle or starting meter: drain on a ≤ 100 ms timer (ADR-036).
            Mic::Starting(_) | Mic::Live => Some(Duration::from_millis(100)),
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
        // An HFP link's first ~40 ms are digital zeros: not real samples (ADR-051).
        preroll.set_require_signal(geometry.bluetooth);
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

    /// Nothing needs the mic any more (a take or a warm window ended): stop it, unless the
    /// live meter is on, which keeps it running for the ring and the meter alone.
    fn idle_mic(&mut self) {
        // A released take is still draining its tail: keep the mic until it settles
        // (`finish_if_fenced` hands the mic decision to the last one).
        if !self.draining.is_empty() {
            return;
        }
        if self.meter.is_some() && self.mic != Mic::Stopped {
            self.warm_until = None;
            if let Some(p) = self.prepared.as_ref() {
                p.ring.set_notify(false);
            }
            return;
        }
        self.stop_mic();
    }

    fn set_meter(&mut self, on: bool) {
        match (on, self.meter.is_some()) {
            (true, false) => {
                self.meter = Some(MeterAcc::default());
                if self.mic == Mic::Stopped {
                    if let Err(e) = self.start_mic() {
                        self.out.failed(None, e.to_string());
                        return;
                    }
                    // Idle: drain on the warm-idle timer, not on producer wakes.
                    if self.take.is_none()
                        && let Some(p) = self.prepared.as_ref()
                    {
                        p.ring.set_notify(false);
                    }
                }
                tracing::info!("mic meter on");
            }
            (false, true) => {
                self.meter = None;
                // A mic only the meter held stops; a take or a warm window keeps it.
                if self.take.is_none() && self.warm_until.is_none() {
                    self.stop_mic();
                }
                tracing::info!("mic meter off");
            }
            _ => {}
        }
    }

    fn command(&mut self, cmd: CaptureCmd) {
        match cmd {
            CaptureCmd::Meter(on) => self.set_meter(on),
            CaptureCmd::Arm {
                gesture,
                take,
                press_ns,
            } => self.arm(gesture, take, press_ns),
            CaptureCmd::Accept { gesture } => self.accept(gesture),
            CaptureCmd::Release { gesture, key_up_ns } => {
                self.accept(gesture);
                if let Some(t) = self.take.as_mut().filter(|t| t.gesture == gesture)
                    && t.key_up_ns.is_none()
                {
                    t.key_up_ns = Some(key_up_ns);
                    if let Some(s) = self.spool.as_ref() {
                        s.hold(t.take, key_up_ns);
                    }
                }
                self.project_fence();
            }
            CaptureCmd::Abandon { gesture } => {
                let Some(t) = self.take.take_if(|t| t.gesture == gesture) else {
                    return;
                };
                if let Some(s) = self.spool.as_ref() {
                    s.discard(t.take);
                }
                // An abandoned press never starts or extends the warm window (03): a window
                // that was already open keeps its old deadline.
                match t.resume_warm {
                    Some(until) => self.go_warm(until),
                    None => self.idle_mic(),
                }
            }
            CaptureCmd::Cancel { gesture } => {
                if let Some(t) = self.take.take_if(|t| t.gesture == gesture) {
                    if let Some(s) = self.spool.as_ref() {
                        s.cancel(t.take);
                    }
                    // An accepted take: a quick redo should find the mic warm.
                    self.after_accepted(t.resume_warm);
                }
            }
            CaptureCmd::SetWarmWindow(w) => {
                self.cfg.warm_window = w;
                if self.take.is_none()
                    && let Some(until) = self.warm_until
                {
                    match w {
                        None => self.idle_mic(),
                        Some(w) => {
                            let cap = self.now().saturating_add(nanos(w));
                            self.warm_until = Some(until.min(cap));
                        }
                    }
                }
            }
            CaptureCmd::SetInput {
                device_uid,
                prefer_non_bluetooth,
                channel,
            } => {
                self.pending_input = Some((device_uid, prefer_non_bluetooth, channel));
                self.apply_input();
            }
            CaptureCmd::RouteChanged => self.route_changed(),
            CaptureCmd::DeviceLost(reason) => self.fail_hardware(reason),
            CaptureCmd::Suspend => self.suspend(),
            CaptureCmd::Shutdown => {}
        }
    }

    /// Applies a pending `SetInput` once no take is open.
    fn apply_input(&mut self) {
        if self.take.is_some() || !self.draining.is_empty() {
            return;
        }
        let Some((uid, prefer_non_bluetooth, channel)) = self.pending_input.take() else {
            return;
        };
        // The pre-roll holds only the selected channel, so a channel change drops it like a
        // device change does: the next press starts cold and says so (review 2026-11-28 A4).
        let channel_changed = self.cfg.channel != channel;
        self.cfg.channel = channel;
        if self.cfg.capture.device_uid != uid
            || self.cfg.capture.prefer_non_bluetooth != prefer_non_bluetooth
            || channel_changed
        {
            tracing::info!(
                explicit = uid.is_some(),
                prefer_non_bluetooth,
                channel,
                "input device or channel changed"
            );
            self.cfg.capture.device_uid = uid;
            self.cfg.capture.prefer_non_bluetooth = prefer_non_bluetooth;
            self.reset_hardware();
        }
    }

    /// OS device list or default input changed (03 §Device selection).
    fn route_changed(&mut self) {
        if self.take.is_some() || !self.draining.is_empty() {
            self.route_dirty = true;
            return;
        }
        let meter_on = self.meter.is_some();
        self.reset_hardware();
        if meter_on && let Err(e) = self.start_mic() {
            self.out.failed(None, e.to_string());
        }
    }

    /// Stops and closes the prepared hardware unit so the next open re-resolves it.
    fn reset_hardware(&mut self) {
        self.stop_mic();
        let _ = self.driver.close();
        self.prepared = None;
        self.route_dirty = false;
    }

    /// Hardware died or stalled while live: interrupt every active/draining take and drop
    /// the dead unit so the next press re-resolves a working device.
    fn fail_hardware(&mut self, error: String) {
        let mut had_take = false;
        for t in self.draining.drain(..).chain(self.take.take()) {
            had_take = true;
            if let Some(s) = self.spool.as_ref() {
                s.interrupt(t.take, EndReason::Device);
            }
            self.out.failed(Some(t.gesture), error.clone());
        }
        if !had_take {
            tracing::warn!(%error, "idle input stalled or lost; closing device");
        }
        self.reset_hardware();
    }

    /// Sleep, screen lock or inactive console session (03, 08): cut any live take that
    /// already has audio at its emitted extent so it finishes cleanly as a draft, interrupt
    /// any pending/empty take, and close hardware immediately.
    fn suspend(&mut self) {
        let now = self.now();
        let pending: Vec<Take> = self.draining.drain(..).chain(self.take.take()).collect();
        for mut t in pending {
            if let Phase::Live(live) = &mut t.phase
                && live.emitted > 0
            {
                let key_up_host_ns = t.key_up_ns.unwrap_or(now);
                let f = ReleaseFence {
                    key_up_sample: SampleIndex(live.emitted),
                    fence_sample: SampleIndex(live.emitted),
                    key_up_host_ns,
                    extended_for_speech: false,
                };
                live.fence = Some(f);
                self.complete_fenced(t, false);
            } else {
                if let Some(s) = self.spool.as_ref() {
                    s.interrupt(t.take, EndReason::Device);
                }
                self.out
                    .failed(Some(t.gesture), "capture suspended (sleep or lock)".into());
            }
        }
        self.reset_hardware();
    }

    fn accept(&mut self, gesture: GestureId) {
        if let Some(t) = self.take.as_mut().filter(|t| t.gesture == gesture)
            && !t.accepted
        {
            t.accepted = true;
            if let Some(s) = self.spool.as_ref() {
                s.accept(t.take);
            }
        }
    }

    fn arm(&mut self, gesture: GestureId, take: TakeId, press_ns: u64) {
        // A fresh press bounds a take still in its tail at this press (03 step 5).
        // A live previous take finishes draining its bounded tail concurrently instead of
        // failing as "superseded" when the last HAL block hasn't arrived yet. One whose
        // key-up never arrived is bounded at this press, as before.
        if let Some(mut prev) = self.take.take() {
            if let Phase::Live(live) = &mut prev.phase {
                let bound = project(press_ns, live.origin_ns).0;
                let f = match (live.fence, live.tracker.as_mut()) {
                    (Some(mut f), _) => {
                        if f.fence_sample.0 > bound {
                            f.fence_sample = SampleIndex(bound);
                        }
                        f
                    }
                    (None, Some(tr)) => tr.bound(bound, live.emitted),
                    (None, None) => {
                        prev.key_up_ns = Some(press_ns);
                        ReleaseFence {
                            key_up_sample: SampleIndex(bound),
                            fence_sample: SampleIndex(bound),
                            key_up_host_ns: press_ns,
                            extended_for_speech: false,
                        }
                    }
                };
                live.fence = Some(f);
                if let Some(p) = self.prepared.as_mut() {
                    p.preroll
                        .set_owned_until(fence_native(live, f.fence_sample.0, p.rate));
                }
                let ids = (prev.gesture, prev.take);
                let mut sinks = Self::sinks(&mut self.out, &mut self.spool, ids);
                advance_and_emit(&mut self.work, live, &mut sinks);
                if live.emitted >= f.fence_sample.0 {
                    self.complete_fenced(prev, false);
                } else {
                    self.draining.push(prev);
                }
            } else {
                self.out
                    .failed(Some(prev.gesture), "superseded by a new press".into());
                if let Some(s) = self.spool.as_ref() {
                    s.interrupt(prev.take, EndReason::Superseded);
                }
            }
        }
        if self.mic == Mic::Stopped {
            if let Err(e) = self.start_mic() {
                self.out.failed(Some(gesture), e.to_string());
                return;
            }
        } else if let Some(p) = self.prepared.as_ref() {
            p.ring.set_notify(true);
        }
        if let (Some(s), Some(p)) = (self.spool.as_mut(), self.prepared.as_ref()) {
            s.open(take, gesture, press_ns, &p.geometry.name);
        }
        let resume_warm = self.warm_until.take();
        self.take = Some(Take {
            gesture,
            take,
            press_ns,
            accepted: false,
            resume_warm,
            key_up_ns: None,
            phase: Phase::Pending,
        });
        self.drain();
        self.tick();
    }

    /// Drains the ring into the pre-roll and feeds any draining and live takes block by block.
    fn drain(&mut self) {
        let Some(p) = self.prepared.as_mut() else {
            return;
        };
        let channel = self.cfg.channel;
        let draining = &mut self.draining;
        let take = &mut self.take;
        let out = &mut self.out;
        let spool = &mut self.spool;
        let scratch = &mut self.scratch;
        let work = &mut self.work;
        let meter = &mut self.meter;
        let channels = p.geometry.channels.max(1) as usize;
        let mut blocks = 0usize;
        p.ring.drain(|meta, samples| {
            blocks += 1;
            p.preroll.write_block(meta, samples, channel);
            if let Some(m) = meter.as_mut() {
                m.add(samples, channels, channel.min(channels - 1));
            }
            for dt in draining.iter_mut() {
                feed_live(&p.preroll, dt, scratch, work, out, spool);
            }
            if let Some(t) = take.as_mut() {
                feed_live(&p.preroll, t, scratch, work, out, spool);
            }
        });
        if blocks > 0 {
            self.last_block_ns = (self.cfg.clock)();
            if matches!(self.mic, Mic::Starting(_)) {
                self.mic = Mic::Live;
            }
        }
        if p.ring.take_overflow()
            && let Some(t) = take.as_ref()
        {
            tracing::warn!(gesture = t.gesture.0, "capture ring overflow");
        }
    }

    fn tick(&mut self) {
        if self.pending_input.is_some() {
            self.apply_input();
        }
        let now = self.now();
        // Coverage for a pending take.
        if let Some(t) = self.take.as_mut()
            && matches!(t.phase, Phase::Pending)
            && let Some(p) = self.prepared.as_mut()
        {
            // Bluetooth: the zero run held the cue back too long; trust the next block.
            if let Some(since) = p.preroll.awaiting_signal_since()
                && now.saturating_sub(since) > self.cfg.signal_wait.as_nanos() as u64
            {
                tracing::warn!(
                    gesture = t.gesture.0,
                    device = %p.geometry.name,
                    "input still digital silence after the signal wait; starting the take"
                );
                p.preroll.end_signal_wait();
            }
            let lookback = PreRoll::samples_for_ms(p.rate, self.cfg.lookback_ms) as u64;
            if let Coverage::Ready(dec) = p.preroll.coverage(t.press_ns, lookback) {
                let origin_ns =
                    (i128::from(t.press_ns) + i128::from(dec.start_rel_us) * 1000) as u64;
                let report = StartReport {
                    start: dec.start,
                    coverage: dec.coverage,
                    start_uncovered_us: dec.start_uncovered_us,
                    sample_ready_us: dec.start_rel_us,
                    origin_host_ns: origin_ns,
                };
                self.out.ready(t.gesture, report);
                if let Some(s) = self.spool.as_ref() {
                    s.start(
                        t.take,
                        StartRecord {
                            capture_start: dec.start,
                            coverage: dec.coverage,
                            start_uncovered_us: dec.start_uncovered_us,
                            sample_ready_us: dec.start_rel_us,
                            origin_host_ns: origin_ns,
                        },
                    );
                }
                let n_ref = self
                    .noise_ref
                    .as_ref()
                    .and_then(|r| r.usable(&p.geometry.name, now));
                let mut rs = Resampler::new(p.rate, CANONICAL_RATE_HZ);
                self.scratch.clear();
                let to = p.preroll.next_index();
                p.preroll.read(dec.start_index, to, &mut self.scratch);
                self.work.canon.clear();
                rs.process(&self.scratch, &mut self.work.canon);
                let mut live = Box::new(Live {
                    start_native: dec.start_index,
                    next_native: to,
                    origin_ns,
                    rs,
                    gate: SpeechGate::new(),
                    held: Vec::with_capacity(8192),
                    nonfinite: 0,
                    gap_reported: false,
                    onset: OnsetDetector::new(dec.start, n_ref),
                    emitted: 0,
                    tracker: None,
                    fence: None,
                    gaps_at_start: p.preroll.gaps(),
                });
                // Released while still pending (a cold open slower than the intent
                // threshold): fence the pre-roll's first emission too, so it can't carry
                // post-release audio (review 2026-11-28 A8).
                if let Some(key_up_ns) = t.key_up_ns {
                    live.tracker = Some(FenceTracker::new(
                        FencePolicy::with_base_tail_ms(self.cfg.base_tail_ms),
                        project_signed(key_up_ns, origin_ns),
                        key_up_ns,
                        true,
                    ));
                }
                let ids = (t.gesture, t.take);
                let mut sinks = Self::sinks(&mut self.out, &mut self.spool, ids);
                process(&mut self.work, &mut live, &mut sinks, None);
                t.phase = Phase::Live(live);
                self.project_fence();
            }
        }
        // Watchdog: a start that never delivered audio, or a live mic that stalled
        // (USB unplug, BT drop; 03 step 5).
        let stalled_reason = match self.mic {
            Mic::Starting(at) if now.saturating_sub(at) > nanos(self.cfg.first_block_timeout) => {
                let name = self
                    .prepared
                    .as_ref()
                    .map(|p| p.geometry.name.clone())
                    .unwrap_or_default();
                Some(format!("no audio from {name}"))
            }
            Mic::Live if now.saturating_sub(self.last_block_ns) > nanos(self.cfg.stall_timeout) => {
                let name = self
                    .prepared
                    .as_ref()
                    .map(|p| p.geometry.name.clone())
                    .unwrap_or_default();
                Some(format!("audio stalled from {name}"))
            }
            _ => None,
        };
        if let Some(reason) = stalled_reason {
            if matches!(self.mic, Mic::Starting(_))
                && self.take.is_none()
                && self.draining.is_empty()
            {
                // Starting watchdog for a meter-only open: report failure as before.
                self.out.failed(None, reason.clone());
            }
            self.fail_hardware(reason);
        }
        self.finish_if_fenced();
        // Warm window expiry.
        if self.take.is_none()
            && self.draining.is_empty()
            && let Some(until) = self.warm_until
            && now >= until
        {
            self.idle_mic();
        }
        // The live meter, at most every METER_EVERY.
        if let Some((peak, rms)) = self.meter.as_mut().and_then(|m| m.take(now)) {
            self.out.meter(peak, rms);
        }
    }

    /// Starts the fence decision once both the key-up and the take origin are known.
    fn project_fence(&mut self) {
        let policy = FencePolicy::with_base_tail_ms(self.cfg.base_tail_ms);
        let gaps_now = self.prepared.as_ref().map(|p| p.preroll.gaps());
        if let Some(t) = self.take.as_mut()
            && let Some(key_up_ns) = t.key_up_ns
            && let Phase::Live(live) = &mut t.phase
            && live.tracker.is_none()
            && live.fence.is_none()
        {
            let clock_ok = gaps_now == Some(live.gaps_at_start);
            live.tracker = Some(FenceTracker::new(
                policy,
                project_signed(key_up_ns, live.origin_ns),
                key_up_ns,
                clock_ok,
            ));
            let ids = (t.gesture, t.take);
            let mut sinks = Self::sinks(&mut self.out, &mut self.spool, ids);
            advance_and_emit(&mut self.work, live, &mut sinks);
        }
        self.finish_if_fenced();
    }

    fn finish_if_fenced(&mut self) {
        // First complete any released previous takes whose bounded tail just finished.
        let mut i = 0;
        while i < self.draining.len() {
            let done = match &self.draining[i].phase {
                Phase::Live(live) => live.fence.is_some_and(|f| live.emitted >= f.fence_sample.0),
                Phase::Pending => false,
            };
            if done {
                let t = self.draining.remove(i);
                // The last draining take settles the mic once the newer take has gone
                // (abandoned or cancelled while this tail was still arriving).
                let last = self.take.is_none() && self.draining.is_empty();
                self.complete_fenced(t, last);
            } else {
                i += 1;
            }
        }
        let done = self.take.as_ref().is_some_and(|t| match &t.phase {
            Phase::Live(live) => live.fence.is_some_and(|f| live.emitted >= f.fence_sample.0),
            Phase::Pending => false,
        });
        if !done {
            return;
        }
        let Some(t) = self.take.take() else { return };
        self.complete_fenced(t, true);
    }

    fn complete_fenced(&mut self, t: Take, update_mic: bool) {
        if let Phase::Live(mut live) = t.phase {
            if let (Some(f), Some(p)) = (live.fence, self.prepared.as_mut()) {
                p.preroll
                    .set_owned_until(fence_native(&live, f.fence_sample.0, p.rate));
            }
            if let Some(f) = live.fence {
                self.out.fence(t.gesture, f);
                if let Some(s) = self.spool.as_ref() {
                    s.fence(t.take, f);
                }
            }
            if live.nonfinite > 0 {
                tracing::warn!(
                    gesture = t.gesture.0,
                    samples = live.nonfinite,
                    "non-finite input normalized to silence"
                );
            }
            // Remember the noise floor for the next cold take on this device.
            if let (Some(n), Some(p)) = (live.gate.noise(), self.prepared.as_ref())
                && n.reliable()
            {
                self.noise_ref = Some(NoiseRef {
                    device: p.geometry.name.clone(),
                    n10: n.n10,
                    at_ns: self.now(),
                });
            }
        }
        if !update_mic {
            return;
        }
        if self.route_dirty && self.draining.is_empty() {
            let meter_on = self.meter.is_some();
            self.reset_hardware();
            if meter_on && let Err(e) = self.start_mic() {
                self.out.failed(None, e.to_string());
            }
            return;
        }
        if t.accepted {
            self.after_accepted(t.resume_warm);
        } else {
            match t.resume_warm {
                Some(until) => self.go_warm(until),
                None => self.idle_mic(),
            }
        }
    }

    /// An accepted take ended: start the warm window (never while the input is Bluetooth),
    /// or return to the prepared state.
    fn after_accepted(&mut self, resume: Option<u64>) {
        let bluetooth = self.prepared.as_ref().is_some_and(|p| p.geometry.bluetooth);
        match (self.cfg.warm_window, bluetooth) {
            (Some(w), false) => {
                let until = self.now().saturating_add(nanos(w));
                self.go_warm(resume.map_or(until, |r| r.max(until)));
            }
            _ => self.idle_mic(),
        }
    }

    fn go_warm(&mut self, until: u64) {
        self.warm_until = Some(until);
        if let Some(p) = self.prepared.as_ref() {
            p.ring.set_notify(false);
        }
    }
}

/// `d` in ns, saturating (`always` is `Duration::MAX`).
fn nanos(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

/// Signed `ceil((t - origin) · 16 kHz)` (03 step 4).
fn project_signed(t_ns: u64, origin_ns: u64) -> i64 {
    let d = i128::from(t_ns) - i128::from(origin_ns);
    let rate = i128::from(CANONICAL_RATE_HZ);
    let ns = i128::from(NS_PER_MS) * 1000;
    (d * rate).div_euclid(ns) as i64 + i64::from((d * rate).rem_euclid(ns) != 0)
}

/// `ceil((t - origin) · 16 kHz)`, clamped at 0 (03 step 4).
fn project(t_ns: u64, origin_ns: u64) -> SampleIndex {
    SampleIndex(project_signed(t_ns, origin_ns).max(0) as u64)
}

/// Quantize once (03 step 2): non-finite → silence, ×32768, round half away from zero,
/// saturate to s16.
fn quantize(s: f32, nonfinite: &mut u64) -> i16 {
    if !s.is_finite() {
        *nonfinite += 1;
        return 0;
    }
    (s * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16
}

/// The one conversion from canonical PCM16 to the engine's `f32` (03 step 2). Live capture
/// and every replay of spooled audio (recovery, re-run, worker) use it, so the engine sees
/// identical input on every path (03 6c lead-in parity).
#[inline]
pub fn pcm16_to_f32(q: i16) -> f32 {
    f32::from(q) / 32_768.0
}

/// Pre-roll index just past canonical sample `fence` of `live` (ceil, so the boundary never
/// falls inside audio the take owns).
fn fence_native(live: &Live, fence: u64, native_rate: u32) -> u64 {
    let rate = u128::from(native_rate);
    let canon = u128::from(CANONICAL_RATE_HZ);
    let offset = (u128::from(fence) * rate).div_ceil(canon);
    live.start_native
        .saturating_add(u64::try_from(offset).unwrap_or(u64::MAX))
}

/// Feeds newly arrived pre-roll samples into one live take.
fn feed_live(
    preroll: &PreRoll,
    t: &mut Take,
    scratch: &mut Vec<f32>,
    work: &mut Work,
    out: &mut Box<dyn CaptureOutput>,
    spool: &mut Option<SpoolFeed>,
) {
    let Phase::Live(live) = &mut t.phase else {
        return;
    };
    scratch.clear();
    let to = preroll.next_index();
    let silent = preroll.read(live.next_native, to, scratch);
    live.next_native = to;
    work.canon.clear();
    live.rs.process(scratch, &mut work.canon);
    let gap = (silent > 0).then(|| live.gate.next() + work.canon.len() as u64 + GAP_SMEAR);
    if silent > 0 && !live.gap_reported {
        live.gap_reported = true;
        out.gap(t.gesture);
    }
    let mut sinks = Sinks {
        out: out.as_mut(),
        spool: spool.as_mut(),
        gesture: t.gesture,
        take: t.take,
    };
    process(work, live, &mut sinks, gap);
}

/// New canonical samples in `w.canon` (continuing at `live.gate.next()`): quantize, run the
/// gate and the onset check, then emit what the fence allows. `gap_until` marks samples a
/// device gap filled with silence.
fn process(w: &mut Work, live: &mut Live, sinks: &mut Sinks<'_>, gap_until: Option<u64>) {
    if w.canon.is_empty() {
        return;
    }
    let first = live.gate.next();
    if let Some(until) = gap_until {
        live.gate.reset_until(until);
        if let Some(s) = sinks.spool.as_deref() {
            s.gap(sinks.take, first, first + w.canon.len() as u64);
        }
    }
    w.q.clear();
    w.f.clear();
    for &s in &w.canon {
        let q = quantize(s, &mut live.nonfinite);
        w.q.push(q);
        w.f.push(pcm16_to_f32(q));
    }
    let mut evidence = None;
    let onset = &mut live.onset;
    live.gate.push(&w.f, |frame| {
        if evidence.is_none() {
            evidence = onset.frame(frame);
        }
    });
    if let Some(e) = evidence {
        sinks.out.onset_suspected(sinks.gesture, e);
        if let Some(s) = sinks.spool.as_deref() {
            s.onset(sinks.take, e);
        }
    }
    live.held.extend_from_slice(&w.q);
    advance_and_emit(w, live, sinks);
}

/// Advances a pending fence decision and emits held audio up to what it allows.
fn advance_and_emit(w: &mut Work, live: &mut Live, sinks: &mut Sinks<'_>) {
    let mut limit = u64::MAX;
    if live.fence.is_none()
        && let Some(t) = live.tracker.as_mut()
    {
        match t.advance(&mut live.gate, live.emitted) {
            FenceStep::Wait { emit_to } => limit = emit_to,
            FenceStep::Done(f) => live.fence = Some(f),
        }
    }
    if let Some(f) = live.fence {
        limit = f.fence_sample.0;
    }
    let n = (limit.saturating_sub(live.emitted)).min(live.held.len() as u64) as usize;
    if n == 0 {
        return;
    }
    w.f.clear();
    w.f.extend(live.held[..n].iter().map(|&q| f32::from(q) / 32_768.0));
    sinks
        .out
        .audio(sinks.gesture, SampleIndex(live.emitted), &w.f);
    if let Some(s) = sinks.spool.as_deref_mut() {
        s.pcm(sinks.take, live.emitted, &live.held[..n]);
    }
    live.held.drain(..n);
    live.emitted += n as u64;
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
        assert_eq!(project_signed(0, 62_501), -1);
        assert_eq!(project_signed(0, 62_500), -1);
        assert_eq!(project_signed(0, 62_499), 0);
    }

    // Protects 03 step 2: quantize once with deterministic rounding and saturation.
    #[test]
    fn quantize_rounds_and_saturates() {
        let mut bad = 0;
        assert_eq!(quantize(0.5 / 32_768.0, &mut bad), 1);
        assert_eq!(quantize(-0.5 / 32_768.0, &mut bad), -1);
        assert_eq!(quantize(1.0, &mut bad), 32_767);
        assert_eq!(quantize(-1.5, &mut bad), -32_768);
        assert_eq!(quantize(f32::NAN, &mut bad), 0);
        assert_eq!(bad, 1);
    }
}
