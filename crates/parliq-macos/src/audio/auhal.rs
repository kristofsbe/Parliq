//! Input-only AUHAL capture driver (03 · Device selection and AUHAL), the
//! macOS [`MicDriver`].
//!
//! Setup follows 03 step by step: HAL output unit, input enabled on element 1
//! and output disabled on element 0, explicit device, client format =
//! non-interleaved Float32 at the hardware rate and channel count, our own
//! preallocated buffers (`ShouldAllocateBuffer = 0`), input callback with a
//! caller-owned context. The callback renders into those buffers, stamps the
//! block with the HAL's `AudioTimeStamp`, and pushes it into the preallocated
//! sink. It never allocates, locks, logs or does I/O; S8 verifies that with
//! the [`alloc_audit`](super::alloc_audit) hook.
//!
//! [`AuhalDriver::prepare`] and [`AuhalDriver::start`] split `open` so S8 can
//! time an initialized-but-stopped unit separately (03 suggests testing it).

use super::alloc_audit;
use super::devices::{DeviceEvent, DeviceListener, ListenerConfig, describe, resolve_input};
use super::ffi::{Timebase, now_ticks, timebase};
use objc2_audio_toolbox::{
    AURenderCallbackStruct, AudioComponentDescription, AudioComponentFindNext,
    AudioComponentInstanceDispose, AudioComponentInstanceNew, AudioOutputUnitStart,
    AudioOutputUnitStop, AudioUnit, AudioUnitGetProperty, AudioUnitInitialize, AudioUnitPropertyID,
    AudioUnitRender, AudioUnitRenderActionFlags, AudioUnitScope, AudioUnitSetProperty,
    AudioUnitUninitialize, kAudioOutputUnitProperty_CurrentDevice,
    kAudioOutputUnitProperty_EnableIO, kAudioOutputUnitProperty_SetInputCallback,
    kAudioUnitManufacturer_Apple, kAudioUnitProperty_MaximumFramesPerSlice,
    kAudioUnitProperty_ShouldAllocateBuffer, kAudioUnitProperty_StreamFormat,
    kAudioUnitScope_Global, kAudioUnitScope_Input, kAudioUnitScope_Output,
    kAudioUnitSubType_HALOutput, kAudioUnitType_Output,
};
use objc2_core_audio::AudioObjectID;
use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp, AudioTimeStampFlags,
    kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved, kAudioFormatFlagIsPacked,
    kAudioFormatLinearPCM,
};
use parliq_platform::{
    DeviceGeometry, DriverFormat, FrozenCapture, MicDriver, RawBlockMeta, RawBlockSinkHandle,
    SourceEpoch, SourceError,
};
use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::ptr::{NonNull, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const INPUT_ELEMENT: u32 = 1;
const OUTPUT_ELEMENT: u32 = 0;
/// Channel counts above this are rejected as unsupported geometry (03).
const MAX_CHANNELS: u32 = 64;

static NEXT_EPOCH: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_epoch() -> SourceEpoch {
    SourceEpoch(NEXT_EPOCH.fetch_add(1, Ordering::Relaxed))
}

/// Callback counters, updated with relaxed atomics on the HAL thread.
#[derive(Debug, Default)]
struct AtomicStats {
    callbacks: AtomicU64,
    render_errors: AtomicU64,
    oversize: AtomicU64,
    discontinuities: AtomicU64,
    sink_drops: AtomicU64,
    max_cost_ticks: AtomicU64,
    total_cost_ticks: AtomicU64,
}

/// Snapshot of one capture's callback counters.
#[derive(Clone, Copy, Debug, Default)]
pub struct CallbackStats {
    pub callbacks: u64,
    pub render_errors: u64,
    /// Callbacks asking for more frames than `MaximumFramesPerSlice`.
    pub oversize: u64,
    /// Sample-time jumps seen by the callback.
    pub discontinuities: u64,
    pub sink_drops: u64,
    pub max_cost_ns: u64,
    pub total_cost_ns: u64,
    pub max_frames_per_slice: u32,
}

/// State the HAL callback reads through its refcon. Fields set during
/// `prepare` are written only before `AudioOutputUnitStart`; afterwards only
/// the callback touches the `UnsafeCell`s.
struct CallbackCtx {
    unit: AudioUnit,
    admit: AtomicBool,
    /// Cleared on the first HAL callback after start so [`DeviceListener`] knows startup
    /// profile transitions (e.g. Bluetooth A2DP→HFP) have settled (review 2026-11-28 X2).
    starting: Arc<AtomicBool>,
    timebase: Timebase,
    channels: u32,
    max_frames: u32,
    sink: UnsafeCell<RawBlockSinkHandle>,
    /// Backing for a variable-length `AudioBufferList` with `channels`
    /// buffers (header + n × AudioBuffer fits in n + 1 AudioBuffers).
    abl: UnsafeCell<Box<[AudioBuffer]>>,
    planes: UnsafeCell<Box<[f32]>>,
    interleaved: UnsafeCell<Box<[f32]>>,
    expected_sample: UnsafeCell<Option<f64>>,
    pending_discontinuity: UnsafeCell<bool>,
    stats: AtomicStats,
}

impl CallbackCtx {
    fn snapshot(&self, tb: Timebase) -> CallbackStats {
        let s = &self.stats;
        CallbackStats {
            callbacks: s.callbacks.load(Ordering::Relaxed),
            render_errors: s.render_errors.load(Ordering::Relaxed),
            oversize: s.oversize.load(Ordering::Relaxed),
            discontinuities: s.discontinuities.load(Ordering::Relaxed),
            sink_drops: s.sink_drops.load(Ordering::Relaxed),
            max_cost_ns: tb.ticks_to_ns(s.max_cost_ticks.load(Ordering::Relaxed)),
            total_cost_ns: tb.ticks_to_ns(s.total_cost_ticks.load(Ordering::Relaxed)),
            max_frames_per_slice: self.max_frames,
        }
    }
}

/// The HAL input callback. Runs on the CoreAudio IO thread.
unsafe extern "C-unwind" fn input_proc(
    refcon: NonNull<c_void>,
    flags: NonNull<AudioUnitRenderActionFlags>,
    ts: NonNull<AudioTimeStamp>,
    bus: u32,
    frames: u32,
    _data: *mut AudioBufferList,
) -> i32 {
    let entry = now_ticks();
    alloc_audit::enter();
    // SAFETY: refcon is the CallbackCtx registered in `prepare`; it outlives
    // every callback because `close` frees it only after the unit stopped and
    // was disposed.
    let ctx = unsafe { refcon.cast::<CallbackCtx>().as_ref() };
    if ctx.admit.load(Ordering::Acquire) {
        if ctx.starting.load(Ordering::Relaxed) {
            ctx.starting.store(false, Ordering::Release);
        }
        // SAFETY: only this callback touches the UnsafeCells after start.
        unsafe { render(ctx, flags, ts, bus, frames, entry) };
        let cost = now_ticks().saturating_sub(entry);
        ctx.stats.max_cost_ticks.fetch_max(cost, Ordering::Relaxed);
        ctx.stats
            .total_cost_ticks
            .fetch_add(cost, Ordering::Relaxed);
    }
    alloc_audit::exit();
    0
}

/// # Safety
/// Callback thread only; `ctx` buffers were sized in `prepare`.
unsafe fn render(
    ctx: &CallbackCtx,
    flags: NonNull<AudioUnitRenderActionFlags>,
    ts: NonNull<AudioTimeStamp>,
    bus: u32,
    frames: u32,
    entry_ticks: u64,
) {
    let stats = &ctx.stats;
    stats.callbacks.fetch_add(1, Ordering::Relaxed);
    // SAFETY (whole body): callback-thread-only access per CallbackCtx docs.
    let pending = unsafe { &mut *ctx.pending_discontinuity.get() };
    if frames > ctx.max_frames {
        stats.oversize.fetch_add(1, Ordering::Relaxed);
        *pending = true;
        return;
    }
    let channels = ctx.channels as usize;
    let max = ctx.max_frames as usize;
    let n = frames as usize;
    let planes = unsafe { &mut *ctx.planes.get() };
    let abl_store = unsafe { &mut *ctx.abl.get() };
    let abl = abl_store.as_mut_ptr().cast::<AudioBufferList>();
    unsafe {
        (*abl).mNumberBuffers = ctx.channels;
        let bufs = (&raw mut (*abl).mBuffers).cast::<AudioBuffer>();
        for ch in 0..channels {
            *bufs.add(ch) = AudioBuffer {
                mNumberChannels: 1,
                mDataByteSize: frames * 4,
                mData: planes.as_mut_ptr().add(ch * max).cast(),
            };
        }
    }
    // SAFETY: valid unit, caller's flags/timestamp, our preallocated list.
    let rc = unsafe {
        AudioUnitRender(
            ctx.unit,
            flags.as_ptr(),
            ts,
            bus,
            frames,
            NonNull::new_unchecked(abl),
        )
    };
    if rc != 0 {
        stats.render_errors.fetch_add(1, Ordering::Relaxed);
        *pending = true;
        return;
    }
    let t = unsafe { ts.as_ref() };
    let host_valid = t.mFlags.contains(AudioTimeStampFlags::HostTimeValid);
    let sample_valid =
        t.mFlags.contains(AudioTimeStampFlags::SampleTimeValid) && t.mSampleTime >= 0.0;
    let mut discontinuity = std::mem::take(pending);
    let expected = unsafe { &mut *ctx.expected_sample.get() };
    if sample_valid {
        if let Some(e) = *expected
            && (t.mSampleTime - e).abs() > 0.5
        {
            discontinuity = true;
            stats.discontinuities.fetch_add(1, Ordering::Relaxed);
        }
        *expected = Some(t.mSampleTime + f64::from(frames));
    } else {
        *expected = None;
    }
    let samples: &[f32] = if channels == 1 {
        &planes[..n]
    } else {
        let inter = unsafe { &mut *ctx.interleaved.get() };
        for f in 0..n {
            for ch in 0..channels {
                inter[f * channels + ch] = planes[ch * max + f];
            }
        }
        &inter[..n * channels]
    };
    let meta = RawBlockMeta {
        host_ns: if host_valid {
            ctx.timebase.ticks_to_ns(t.mHostTime)
        } else {
            0
        },
        device_sample: if sample_valid {
            t.mSampleTime as u64
        } else {
            0
        },
        callback_ns: ctx.timebase.ticks_to_ns(entry_ticks),
        frames,
        channels: ctx.channels as u16,
        host_time_valid: host_valid,
        sample_time_valid: sample_valid,
        discontinuity,
    };
    let sink = unsafe { &mut *ctx.sink.get() };
    if !sink.push(meta, samples) {
        stats.sink_drops.fetch_add(1, Ordering::Relaxed);
    }
}

fn check(rc: i32, context: &'static str) -> Result<(), SourceError> {
    if rc == 0 {
        Ok(())
    } else {
        Err(SourceError::Driver {
            code: i64::from(rc),
            context,
        })
    }
}

fn set_prop<T>(
    unit: AudioUnit,
    id: AudioUnitPropertyID,
    scope: AudioUnitScope,
    element: u32,
    value: &T,
    context: &'static str,
) -> Result<(), SourceError> {
    // SAFETY: `value` is a live `T` of the size we pass.
    let rc = unsafe {
        AudioUnitSetProperty(
            unit,
            id,
            scope,
            element,
            (value as *const T).cast(),
            size_of::<T>() as u32,
        )
    };
    check(rc, context)
}

fn get_prop<T: Default>(
    unit: AudioUnit,
    id: AudioUnitPropertyID,
    scope: AudioUnitScope,
    element: u32,
    context: &'static str,
) -> Result<T, SourceError> {
    let mut value = T::default();
    let mut size = size_of::<T>() as u32;
    // SAFETY: writable `T` of `size` bytes.
    let rc = unsafe {
        AudioUnitGetProperty(
            unit,
            id,
            scope,
            element,
            NonNull::from(&mut value).cast(),
            NonNull::from(&mut size),
        )
    };
    check(rc, context)?;
    Ok(value)
}

fn asbd_default() -> AudioStreamBasicDescription {
    AudioStreamBasicDescription {
        mSampleRate: 0.0,
        mFormatID: 0,
        mFormatFlags: 0,
        mBytesPerPacket: 0,
        mFramesPerPacket: 0,
        mBytesPerFrame: 0,
        mChannelsPerFrame: 0,
        mBitsPerChannel: 0,
        mReserved: 0,
    }
}

#[derive(Clone, Copy)]
struct Asbd(AudioStreamBasicDescription);
impl Default for Asbd {
    fn default() -> Self {
        Self(asbd_default())
    }
}

struct Prepared {
    unit: AudioUnit,
    ctx: *mut CallbackCtx,
    started: bool,
    starting: Arc<AtomicBool>,
    device: AudioObjectID,
    epoch: SourceEpoch,
    format: DriverFormat,
    _listener: Option<DeviceListener>,
}

/// Callback invoked when the active device dies or its stream format changes.
pub type DeviceEventHandler = Arc<dyn Fn(DeviceEvent) + Send + Sync>;

/// Only free the HAL callback context when `AudioComponentInstanceDispose` succeeded
/// (review 2026-11-28 B16: avoids a UAF if a defective driver fails to dispose).
fn should_free_after_dispose(dispose_rc: i32) -> bool {
    dispose_rc == 0
}

/// AUHAL [`MicDriver`]. **Thread:** the capture owner (ingress) thread.
#[derive(Default)]
pub struct AuhalDriver {
    prepared: Option<Prepared>,
    last_stats: CallbackStats,
    on_device_event: Option<DeviceEventHandler>,
}

// SAFETY: the raw unit/context pointers are only used from the owning thread;
// the HAL thread reaches the context through its refcon, never via this type.
unsafe impl Send for AuhalDriver {}

impl AuhalDriver {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attaches a listener for active-device disconnect / stream-format changes (03).
    pub fn with_device_listener(on_device_event: DeviceEventHandler) -> Self {
        Self {
            prepared: None,
            last_stats: CallbackStats::default(),
            on_device_event: Some(on_device_event),
        }
    }

    /// Steps 1–11 of 03's setup: everything except `AudioOutputUnitStart`.
    /// The mic stays inactive until [`start`](Self::start).
    pub fn prepare(
        &mut self,
        capture: &FrozenCapture,
        sink: RawBlockSinkHandle,
    ) -> Result<(SourceEpoch, DriverFormat), SourceError> {
        // Creating the input IO proc asks for the microphone if it was never asked: a TCC
        // prompt at launch, with no user action, that also stalls every other process's
        // input start until it's answered. Wait for onboarding's request instead.
        if crate::permissions::mic_not_asked() {
            return Err(SourceError::PermissionDenied);
        }
        if self.prepared.is_some() {
            self.close()?;
        }
        let device = resolve_input(capture.device_uid.as_deref(), capture.prefer_non_bluetooth)?;
        let desc = AudioComponentDescription {
            componentType: kAudioUnitType_Output,
            componentSubType: kAudioUnitSubType_HALOutput,
            componentManufacturer: kAudioUnitManufacturer_Apple,
            componentFlags: 0,
            componentFlagsMask: 0,
        };
        // SAFETY: valid description pointer; null starts the search.
        let comp = unsafe { AudioComponentFindNext(null_mut(), NonNull::from(&desc)) };
        if comp.is_null() {
            return Err(SourceError::Driver {
                code: 0,
                context: "HAL output component not found",
            });
        }
        let mut unit: AudioUnit = null_mut();
        // SAFETY: valid component and out-pointer.
        check(
            unsafe { AudioComponentInstanceNew(comp, NonNull::from(&mut unit)) },
            "AudioComponentInstanceNew",
        )?;
        let tb = timebase();
        let starting = Arc::new(AtomicBool::new(false));
        let ctx = Box::into_raw(Box::new(CallbackCtx {
            unit,
            admit: AtomicBool::new(false),
            starting: starting.clone(),
            timebase: tb,
            channels: 0,
            max_frames: 0,
            sink: UnsafeCell::new(sink),
            abl: UnsafeCell::new(Box::new([])),
            planes: UnsafeCell::new(Box::new([])),
            interleaved: UnsafeCell::new(Box::new([])),
            expected_sample: UnsafeCell::new(None),
            pending_discontinuity: UnsafeCell::new(false),
            stats: AtomicStats::default(),
        }));
        match configure(unit, ctx, device) {
            Ok(format) => {
                let epoch = next_epoch();
                let bluetooth = describe(device).bluetooth;
                let listener = self.on_device_event.as_ref().map(|cb| {
                    let cb = cb.clone();
                    let cfg = ListenerConfig {
                        expected_rate_hz: format.native_rate_hz,
                        expected_channels: format.native_channels,
                        bluetooth,
                    };
                    DeviceListener::start(device, cfg, starting.clone(), move |ev| cb(ev))
                });
                self.prepared = Some(Prepared {
                    unit,
                    ctx,
                    started: false,
                    starting,
                    device,
                    epoch,
                    format,
                    _listener: listener,
                });
                Ok((epoch, format))
            }
            Err(e) => {
                // SAFETY: the unit never started; dispose it, then free ctx only if dispose
                // succeeded (review 2026-11-28 B16: same UAF guard as `close`).
                unsafe {
                    AudioUnitUninitialize(unit);
                    let rc = AudioComponentInstanceDispose(unit);
                    if should_free_after_dispose(rc) {
                        drop(Box::from_raw(ctx));
                    } else {
                        tracing::warn!(
                            rc,
                            "AUHAL dispose failed during prepare cleanup; leaking callback context"
                        );
                    }
                }
                Err(e)
            }
        }
    }

    /// Step 12: opens admission and starts the unit (the mic goes live). Every start,
    /// including a restart after [`stop`](Self::stop), is a new epoch.
    pub fn start(&mut self) -> Result<SourceEpoch, SourceError> {
        let Some(p) = self.prepared.as_mut() else {
            return Err(SourceError::Driver {
                code: 0,
                context: "start before prepare",
            });
        };
        if p.started {
            return Ok(p.epoch);
        }
        // SAFETY: ctx is live until close, and callbacks are quiescent while stopped,
        // so the owner may reset the callback's sample bookkeeping.
        p.starting.store(true, Ordering::Release);
        unsafe {
            *(*p.ctx).expected_sample.get() = None;
            *(*p.ctx).pending_discontinuity.get() = false;
            (*p.ctx).admit.store(true, Ordering::Release);
        }
        // SAFETY: initialized unit.
        let rc = unsafe { AudioOutputUnitStart(p.unit) };
        if rc != 0 {
            p.starting.store(false, Ordering::Release);
            // SAFETY: as above.
            unsafe { (*p.ctx).admit.store(false, Ordering::Release) };
            check(rc, "AudioOutputUnitStart")?;
        }
        p.started = true;
        p.epoch = next_epoch();
        Ok(p.epoch)
    }

    /// Stops the unit and keeps it initialized (the prepared state, ADR-036).
    /// `AudioOutputUnitStop` returns after the IO proc stopped.
    pub fn stop(&mut self) -> Result<(), SourceError> {
        let Some(p) = self.prepared.as_mut() else {
            return Ok(());
        };
        if !p.started {
            return Ok(());
        }
        // SAFETY: ctx/unit live while prepared.
        unsafe {
            (*p.ctx).admit.store(false, Ordering::Release);
            check(AudioOutputUnitStop(p.unit), "AudioOutputUnitStop")?;
        }
        p.started = false;
        Ok(())
    }

    /// Geometry of the device `capture` resolves to.
    pub fn probe(&self, capture: &FrozenCapture) -> Result<DeviceGeometry, SourceError> {
        let id = resolve_input(capture.device_uid.as_deref(), capture.prefer_non_bluetooth)?;
        let d = super::devices::describe(id);
        if d.input_channels == 0 {
            return Err(SourceError::DeviceUnavailable(format!(
                "{} has no input",
                d.name
            )));
        }
        Ok(DeviceGeometry {
            name: d.name,
            rate_hz: d.nominal_rate_hz,
            channels: d.input_channels,
            slice_frames: d.buffer_frames,
            bluetooth: d.bluetooth,
        })
    }

    /// Counters of the running capture, or of the last closed one.
    pub fn stats(&self) -> CallbackStats {
        match &self.prepared {
            // SAFETY: ctx is live while prepared.
            Some(p) => unsafe { (*p.ctx).snapshot(timebase()) },
            None => self.last_stats,
        }
    }

    pub fn device(&self) -> Option<AudioObjectID> {
        self.prepared.as_ref().map(|p| p.device)
    }

    pub fn epoch(&self) -> Option<SourceEpoch> {
        self.prepared.as_ref().map(|p| p.epoch)
    }

    pub fn format(&self) -> Option<DriverFormat> {
        self.prepared.as_ref().map(|p| p.format)
    }
}

/// 03 steps 3–11 on a fresh unit.
fn configure(
    unit: AudioUnit,
    ctx: *mut CallbackCtx,
    device: AudioObjectID,
) -> Result<DriverFormat, SourceError> {
    let one: u32 = 1;
    let zero: u32 = 0;
    set_prop(
        unit,
        kAudioOutputUnitProperty_EnableIO,
        kAudioUnitScope_Output,
        OUTPUT_ELEMENT,
        &zero,
        "disable output",
    )?;
    set_prop(
        unit,
        kAudioOutputUnitProperty_EnableIO,
        kAudioUnitScope_Input,
        INPUT_ELEMENT,
        &one,
        "enable input",
    )?;
    set_prop(
        unit,
        kAudioOutputUnitProperty_CurrentDevice,
        kAudioUnitScope_Global,
        OUTPUT_ELEMENT,
        &device,
        "current device",
    )?;
    let hw: Asbd = get_prop(
        unit,
        kAudioUnitProperty_StreamFormat,
        kAudioUnitScope_Input,
        INPUT_ELEMENT,
        "hardware format",
    )?;
    let rate = hw.0.mSampleRate;
    let channels = hw.0.mChannelsPerFrame;
    if rate.is_nan() || rate <= 0.0 || channels == 0 || channels > MAX_CHANNELS {
        return Err(SourceError::Driver {
            code: i64::from(channels),
            context: "unsupported input geometry",
        });
    }
    let client = AudioStreamBasicDescription {
        mSampleRate: rate,
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsFloat
            | kAudioFormatFlagIsPacked
            | kAudioFormatFlagIsNonInterleaved,
        mBytesPerPacket: 4,
        mFramesPerPacket: 1,
        mBytesPerFrame: 4,
        mChannelsPerFrame: channels,
        mBitsPerChannel: 32,
        mReserved: 0,
    };
    set_prop(
        unit,
        kAudioUnitProperty_StreamFormat,
        kAudioUnitScope_Output,
        INPUT_ELEMENT,
        &client,
        "client format",
    )?;
    set_prop(
        unit,
        kAudioUnitProperty_ShouldAllocateBuffer,
        kAudioUnitScope_Output,
        INPUT_ELEMENT,
        &zero,
        "should allocate buffer",
    )?;
    let cb = AURenderCallbackStruct {
        inputProc: Some(input_proc),
        inputProcRefCon: ctx.cast(),
    };
    set_prop(
        unit,
        kAudioOutputUnitProperty_SetInputCallback,
        kAudioUnitScope_Global,
        OUTPUT_ELEMENT,
        &cb,
        "input callback",
    )?;
    // SAFETY: configured unit.
    check(unsafe { AudioUnitInitialize(unit) }, "AudioUnitInitialize")?;
    let max_frames: u32 = get_prop(
        unit,
        kAudioUnitProperty_MaximumFramesPerSlice,
        kAudioUnitScope_Global,
        OUTPUT_ELEMENT,
        "max frames per slice",
    )?;
    let negotiated: Asbd = get_prop(
        unit,
        kAudioUnitProperty_StreamFormat,
        kAudioUnitScope_Output,
        INPUT_ELEMENT,
        "negotiated format",
    )?;
    let n = negotiated.0;
    if n.mSampleRate != rate
        || n.mChannelsPerFrame != channels
        || n.mFormatFlags & kAudioFormatFlagIsNonInterleaved == 0
        || n.mFormatFlags & kAudioFormatFlagIsFloat == 0
    {
        return Err(SourceError::Driver {
            code: i64::from(n.mFormatFlags),
            context: "client format not accepted",
        });
    }
    // SAFETY: the unit hasn't started, so nothing else reads ctx yet.
    let c = unsafe { &mut *ctx };
    let samples = channels as usize * max_frames as usize;
    c.channels = channels;
    c.max_frames = max_frames;
    *c.abl.get_mut() = vec![
        AudioBuffer {
            mNumberChannels: 0,
            mDataByteSize: 0,
            mData: null_mut(),
        };
        channels as usize + 1
    ]
    .into_boxed_slice();
    *c.planes.get_mut() = vec![0.0; samples].into_boxed_slice();
    *c.interleaved.get_mut() = vec![0.0; if channels > 1 { samples } else { 0 }].into_boxed_slice();
    Ok(DriverFormat {
        native_rate_hz: rate,
        native_channels: channels,
    })
}

impl MicDriver for AuhalDriver {
    fn probe(&self, capture: &FrozenCapture) -> Result<DeviceGeometry, SourceError> {
        AuhalDriver::probe(self, capture)
    }

    fn prepare(
        &mut self,
        capture: &FrozenCapture,
        sink: RawBlockSinkHandle,
    ) -> Result<(SourceEpoch, DriverFormat), SourceError> {
        AuhalDriver::prepare(self, capture, sink)
    }

    fn start(&mut self) -> Result<SourceEpoch, SourceError> {
        AuhalDriver::start(self)
    }

    fn stop(&mut self) -> Result<(), SourceError> {
        AuhalDriver::stop(self)
    }

    /// Closes admission, stops, uninitializes and disposes the unit, then
    /// frees the callback context. `AudioOutputUnitStop` returns after the IO
    /// proc stopped, so no callback can still hold the refcon.
    fn close(&mut self) -> Result<(), SourceError> {
        let Some(p) = self.prepared.take() else {
            return Ok(());
        };
        // SAFETY: ctx/unit are live until freed below; order per 03.
        unsafe {
            (*p.ctx).admit.store(false, Ordering::Release);
            if p.started {
                AudioOutputUnitStop(p.unit);
            }
            AudioUnitUninitialize(p.unit);
            let rc = AudioComponentInstanceDispose(p.unit);
            self.last_stats = (*p.ctx).snapshot(timebase());
            if rc != 0 {
                // A defective driver couldn't dispose: keep the closed context
                // alive (leak) rather than free memory a callback might reach.
                return Err(SourceError::Driver {
                    code: i64::from(rc),
                    context: "dispose failed; restart required",
                });
            }
            drop(Box::from_raw(p.ctx));
        }
        Ok(())
    }
}

impl Drop for AuhalDriver {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // review 2026-11-28 B16: prepare error cleanup only frees CallbackCtx when dispose succeeds.
    #[test]
    fn dispose_guard_only_frees_on_ok() {
        assert!(should_free_after_dispose(0));
        assert!(!should_free_after_dispose(-1));
        assert!(!should_free_after_dispose(-10863));
    }
}
