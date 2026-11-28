//! `cpal` comparator for S8 (12 §S8, behind the `cpal` feature). Same
//! [`MicDriver`] contract as AUHAL so the spike compares like with like.
//!
//! cpal exposes the callback's host time but not the device sample time, so
//! blocks carry `sample_time_valid = false`; discontinuities can't be detected
//! here. cpal's own `capture` instant subtracts an estimated latency; we keep
//! the raw callback host time (the AUHAL `mHostTime` it is derived from) so the
//! two drivers report the same quantity.

use super::alloc_audit;
use super::auhal::{AuhalDriver, next_epoch};
use super::ffi::now_ns;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use parliq_platform::{
    DeviceGeometry, DriverFormat, FrozenCapture, MicDriver, RawBlockMeta, RawBlockSinkHandle,
    SourceEpoch, SourceError,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

fn err(context: &'static str) -> impl Fn(cpal::Error) -> SourceError {
    move |_| SourceError::Driver { code: -1, context }
}

/// Resolves a CoreAudio UID to a cpal device (outside any timed region: a
/// real capture owner would cache this).
pub fn resolve(uid: Option<&str>) -> Result<cpal::Device, SourceError> {
    let host = cpal::default_host();
    match uid {
        None => host
            .default_input_device()
            .ok_or_else(|| SourceError::DeviceUnavailable("no default input".into())),
        Some(uid) => host
            .input_devices()
            .map_err(err("cpal input_devices"))?
            .find(|d| d.id().is_ok_and(|id| id.id() == uid))
            .ok_or_else(|| SourceError::DeviceUnavailable(uid.to_string())),
    }
}

/// cpal-backed [`MicDriver`].
#[derive(Default)]
pub struct CpalDriver {
    device: Option<cpal::Device>,
    stream: Option<cpal::Stream>,
    callbacks: Arc<AtomicU64>,
}

impl CpalDriver {
    /// Pre-resolved device; `open` then times only stream build + play.
    pub fn with_device(device: cpal::Device) -> Self {
        Self {
            device: Some(device),
            ..Self::default()
        }
    }

    pub fn callbacks(&self) -> u64 {
        self.callbacks.load(Ordering::Relaxed)
    }
}

impl MicDriver for CpalDriver {
    fn probe(&self, capture: &FrozenCapture) -> Result<DeviceGeometry, SourceError> {
        AuhalDriver::new().probe(capture)
    }

    /// Builds the stream paused; `start` plays it.
    fn prepare(
        &mut self,
        capture: &FrozenCapture,
        mut sink: RawBlockSinkHandle,
    ) -> Result<(SourceEpoch, DriverFormat), SourceError> {
        self.close()?;
        let device = match self.device.clone() {
            Some(d) => d,
            None => {
                let uid = match &capture.device_uid {
                    Some(u) => Some(u.clone()),
                    None if capture.prefer_non_bluetooth => {
                        super::devices::resolve_input(None, true)
                            .ok()
                            .map(|id| super::devices::describe(id).uid)
                            .filter(|u| !u.is_empty())
                    }
                    None => None,
                };
                resolve(uid.as_deref())?
            }
        };
        let supported = device
            .default_input_config()
            .map_err(err("cpal default_input_config"))?;
        let config: cpal::StreamConfig = supported.config();
        let channels = config.channels;
        let rate = f64::from(config.sample_rate);
        let mut next_sample = 0u64;
        let callbacks = self.callbacks.clone();
        let stream = device
            .build_input_stream::<f32, _, _>(
                config,
                move |data: &[f32], info: &cpal::InputCallbackInfo| {
                    alloc_audit::enter();
                    let callback_ns = now_ns();
                    callbacks.fetch_add(1, Ordering::Relaxed);
                    let frames = (data.len() / usize::from(channels.max(1))) as u32;
                    let host_ns = info
                        .timestamp()
                        .callback
                        .duration_since(cpal::StreamInstant::ZERO)
                        .as_nanos() as u64;
                    let meta = RawBlockMeta {
                        host_ns,
                        device_sample: next_sample,
                        callback_ns,
                        frames,
                        channels,
                        host_time_valid: host_ns != 0,
                        sample_time_valid: false,
                        discontinuity: false,
                    };
                    next_sample += u64::from(frames);
                    sink.push(meta, data);
                    alloc_audit::exit();
                },
                |_e| {},
                None,
            )
            .map_err(err("cpal build_input_stream"))?;
        self.stream = Some(stream);
        Ok((
            next_epoch(),
            DriverFormat {
                native_rate_hz: rate,
                native_channels: u32::from(channels),
            },
        ))
    }

    fn start(&mut self) -> Result<SourceEpoch, SourceError> {
        let s = self.stream.as_ref().ok_or(SourceError::Driver {
            code: 0,
            context: "start before prepare",
        })?;
        s.play().map_err(err("cpal play"))?;
        Ok(next_epoch())
    }

    fn stop(&mut self) -> Result<(), SourceError> {
        if let Some(s) = &self.stream {
            s.pause().map_err(err("cpal pause"))?;
        }
        Ok(())
    }

    fn close(&mut self) -> Result<(), SourceError> {
        if let Some(s) = self.stream.take() {
            let _ = s.pause();
            drop(s);
        }
        Ok(())
    }
}
