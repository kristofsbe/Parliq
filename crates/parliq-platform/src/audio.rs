//! Capture driver boundary (03 · Public boundary).

use parliq_core::TrackId;

/// One raw callback block as the driver saw it: native rate and channel layout,
/// stamped with the driver's clocks for its first frame (03 · `RawBlock`).
///
/// All `*_ns` values are monotonic host nanoseconds in the same domain as the
/// physical key timestamps (mach time on macOS, QPC on Windows,
/// `CLOCK_MONOTONIC` on Linux); a driver never mixes in wall-clock time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RawBlockMeta {
    /// Host time of the block's first frame; meaningful only when
    /// [`host_time_valid`](Self::host_time_valid).
    pub host_ns: u64,
    /// The driver's device-sample position of the first frame; meaningful only
    /// when [`sample_time_valid`](Self::sample_time_valid).
    pub device_sample: u64,
    /// Host time at which the callback started running (arrival, not capture).
    pub callback_ns: u64,
    pub frames: u32,
    pub channels: u16,
    pub host_time_valid: bool,
    pub sample_time_valid: bool,
    /// Set when samples are missing before this block: the driver saw a
    /// sample-time jump, a render error, or the sink dropped earlier blocks.
    pub discontinuity: bool,
}

/// Wait-free, allocation-free sink that the real-time capture callback writes into.
///
/// Implemented by `parliq-audio`'s ring producer and preallocated before
/// [`MicDriver::open`]. **Thread:** the OS audio callback (HAL thread). An
/// implementation must not allocate, lock, log or do I/O.
pub trait RawBlockSink: Send {
    /// Copies `samples` (interleaved f32, `meta.channels` channels,
    /// `meta.frames` frames) into the ring. Returns `false` if the block was
    /// dropped (ring full or block larger than a slot); the driver keeps going
    /// and the next accepted block carries `discontinuity`.
    fn push(&mut self, meta: RawBlockMeta, samples: &[f32]) -> bool;
}

/// Owned handle to a preallocated sink, handed to the driver at `open`.
pub type RawBlockSinkHandle = Box<dyn RawBlockSink>;

/// Identifies one driver start; samples from different epochs never share a clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SourceEpoch(pub u64);

/// Frozen capture configuration for one take (03). Carries the settings revision
/// and the resolved input device and policy.
#[derive(Clone, Debug)]
pub struct FrozenCapture {
    pub track: TrackId,
    /// Platform device UID; `None` selects the system default input.
    pub device_uid: Option<String>,
    /// When `device_uid` is `None`, prefer the built-in input over a Bluetooth/BLE default
    /// input when the built-in is usable (03 §Device selection, default true).
    pub prefer_non_bluetooth: bool,
    pub settings_revision: Option<parliq_core::SettingsRevision>,
}

/// Format the driver negotiated, reported after `open`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DriverFormat {
    pub native_rate_hz: f64,
    pub native_channels: u32,
}

#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[error("microphone permission denied")]
    PermissionDenied,
    #[error("input device unavailable: {0}")]
    DeviceUnavailable(String),
    #[error("driver error {code}: {context}")]
    Driver { code: i64, context: &'static str },
}

/// What the device a capture resolves to looks like, read before `prepare` so the
/// sink can be sized and the warm-window policy applied (03).
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceGeometry {
    pub name: String,
    pub rate_hz: f64,
    pub channels: u32,
    /// Typical frames per callback.
    pub slice_frames: u32,
    /// Bluetooth or Bluetooth LE transport: the warm window is treated as off.
    pub bluetooth: bool,
}

/// Native capture driver: AUHAL on macOS, WASAPI/PipeWire in the ports.
///
/// Lifecycle (ADR-036 prepared unit): `prepare` configures the device without
/// starting it, `start` makes the mic live and begins a new epoch, `stop`
/// returns to prepared (callbacks quiescent), `close` releases everything.
///
/// **Thread:** owned and driven by the audio ingress thread. Callbacks run on the
/// OS audio thread and only touch the sink.
pub trait MicDriver {
    fn probe(&self, capture: &FrozenCapture) -> Result<DeviceGeometry, SourceError>;
    fn prepare(
        &mut self,
        capture: &FrozenCapture,
        sink: RawBlockSinkHandle,
    ) -> Result<(SourceEpoch, DriverFormat), SourceError>;
    /// Starts the prepared device; every start is a new epoch.
    fn start(&mut self) -> Result<SourceEpoch, SourceError>;
    /// Returns after callbacks are quiescent; the device stays prepared.
    fn stop(&mut self) -> Result<(), SourceError>;
    /// Returns after callbacks are quiescent.
    fn close(&mut self) -> Result<(), SourceError>;

    fn open(
        &mut self,
        capture: &FrozenCapture,
        sink: RawBlockSinkHandle,
    ) -> Result<(SourceEpoch, DriverFormat), SourceError> {
        let (_, format) = self.prepare(capture, sink)?;
        match self.start() {
            Ok(epoch) => Ok((epoch, format)),
            Err(e) => {
                let _ = self.close();
                Err(e)
            }
        }
    }
}
