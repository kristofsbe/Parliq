//! CoreAudio HAL device queries (03 · Device selection and AUHAL). Read-only:
//! Parliq never writes global input/output device, rate or volume properties.

use objc2_core_audio::{
    AudioObjectAddPropertyListener, AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize,
    AudioObjectID, AudioObjectPropertyAddress, AudioObjectPropertyScope,
    AudioObjectPropertySelector, AudioObjectRemovePropertyListener,
    kAudioDevicePropertyBufferFrameSize, kAudioDevicePropertyDeviceIsAlive,
    kAudioDevicePropertyDeviceIsRunningSomewhere, kAudioDevicePropertyDeviceUID,
    kAudioDevicePropertyLatency, kAudioDevicePropertyNominalSampleRate,
    kAudioDevicePropertySafetyOffset, kAudioDevicePropertyStreamConfiguration,
    kAudioDevicePropertyTransportType, kAudioDeviceTransportTypeBluetooth,
    kAudioDeviceTransportTypeBuiltIn, kAudioHardwarePropertyDefaultInputDevice,
    kAudioHardwarePropertyDefaultOutputDevice, kAudioHardwarePropertyDevices,
    kAudioHardwarePropertyTranslateUIDToDevice, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyName, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeInput,
    kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject,
};
use objc2_core_audio_types::{AudioBuffer, AudioBufferList};
use objc2_core_foundation::{CFRetained, CFString};
use parliq_platform::SourceError;
use std::ffi::c_void;
use std::ptr::{NonNull, null};

/// `kAudioDeviceTransportTypeBLE` ('blea'); not exported by the bindings.
const TRANSPORT_BLE: u32 = u32::from_be_bytes(*b"blea");

const SYSTEM: AudioObjectID = kAudioObjectSystemObject as AudioObjectID;

fn addr(
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    }
}

fn hal_err(code: i32, context: &'static str) -> SourceError {
    SourceError::Driver {
        code: i64::from(code),
        context,
    }
}

/// Reads a fixed-size POD property.
fn get<T: Copy + Default>(
    object: AudioObjectID,
    a: AudioObjectPropertyAddress,
    context: &'static str,
) -> Result<T, SourceError> {
    let mut value = T::default();
    let mut size = size_of::<T>() as u32;
    // SAFETY: `value` is a writable `T` of `size` bytes; the address is valid.
    let rc = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&a),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    };
    if rc != 0 {
        return Err(hal_err(rc, context));
    }
    Ok(value)
}

/// Reads a CFString property (returned +1, released on drop).
fn get_string(object: AudioObjectID, selector: AudioObjectPropertySelector) -> Option<String> {
    let a = addr(selector, kAudioObjectPropertyScopeGlobal);
    let mut raw: *const CFString = null();
    let mut size = size_of::<*const CFString>() as u32;
    // SAFETY: the HAL writes one CFStringRef into `raw` under the create rule.
    let rc = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&a),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::from(&mut raw).cast(),
        )
    };
    if rc != 0 {
        return None;
    }
    let ptr = NonNull::new(raw.cast_mut())?;
    // SAFETY: +1 reference returned by the HAL; ownership moves into CFRetained.
    let s = unsafe { CFRetained::from_raw(ptr) };
    Some(s.to_string())
}

/// Number of `T` elements needed to hold `size` bytes without under-allocating when
/// `size` is not a multiple of `size_of::<T>()` (review 2026-11-28 B17).
fn array_len_for_bytes(size: usize, elem_size: usize) -> usize {
    if size == 0 || elem_size == 0 {
        0
    } else {
        size.div_ceil(elem_size)
    }
}

/// Reads a variable-length array of POD values.
fn get_array<T: Copy + Default>(
    object: AudioObjectID,
    a: AudioObjectPropertyAddress,
    context: &'static str,
) -> Result<Vec<T>, SourceError> {
    let mut size = 0u32;
    // SAFETY: valid address and out-pointer.
    let rc = unsafe {
        AudioObjectGetPropertyDataSize(
            object,
            NonNull::from(&a),
            0,
            null(),
            NonNull::from(&mut size),
        )
    };
    if rc != 0 {
        return Err(hal_err(rc, context));
    }
    let elem = size_of::<T>();
    let count = array_len_for_bytes(size as usize, elem);
    let mut v = vec![T::default(); count];
    if v.is_empty() {
        return Ok(v);
    }
    let mut cap = u32::try_from(v.len().saturating_mul(elem)).unwrap_or(u32::MAX);
    // SAFETY: `v` has room for `cap == v.len() * size_of::<T>()` bytes (`>= size`).
    let rc = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&a),
            0,
            null(),
            NonNull::from(&mut cap),
            NonNull::new_unchecked(v.as_mut_ptr()).cast(),
        )
    };
    if rc != 0 {
        return Err(hal_err(rc, context));
    }
    v.truncate(cap as usize / elem);
    Ok(v)
}

/// Reads a variable-length byte property into an 8-byte-aligned `u64` buffer, returning
/// both the backing storage and the exact byte count written by CoreAudio.
fn get_aligned_bytes(
    object: AudioObjectID,
    a: AudioObjectPropertyAddress,
    context: &'static str,
) -> Result<(Vec<u64>, usize), SourceError> {
    let mut size = 0u32;
    // SAFETY: valid address and out-pointer.
    let rc = unsafe {
        AudioObjectGetPropertyDataSize(
            object,
            NonNull::from(&a),
            0,
            null(),
            NonNull::from(&mut size),
        )
    };
    if rc != 0 {
        return Err(hal_err(rc, context));
    }
    let count = array_len_for_bytes(size as usize, size_of::<u64>());
    let mut v = vec![0u64; count];
    if v.is_empty() {
        return Ok((v, 0));
    }
    let mut cap = u32::try_from(v.len().saturating_mul(size_of::<u64>())).unwrap_or(u32::MAX);
    // SAFETY: `v` has room for `cap` bytes (`>= size`), aligned to 8 bytes.
    let rc = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&a),
            0,
            null(),
            NonNull::from(&mut cap),
            NonNull::new_unchecked(v.as_mut_ptr()).cast(),
        )
    };
    if rc != 0 {
        return Err(hal_err(rc, context));
    }
    let bytes = (cap as usize).min(v.len() * size_of::<u64>());
    Ok((v, bytes))
}

/// Total channels of the device's streams in `scope`.
fn channels(device: AudioObjectID, scope: AudioObjectPropertyScope) -> u32 {
    let a = addr(kAudioDevicePropertyStreamConfiguration, scope);
    // u64 backing keeps the AudioBufferList's 8-byte alignment.
    let Ok((raw, bytes)) = get_aligned_bytes(device, a, "stream configuration") else {
        return 0;
    };
    if bytes < size_of::<u32>() {
        return 0;
    }
    let abl = raw.as_ptr().cast::<AudioBufferList>();
    // SAFETY: the HAL filled an AudioBufferList of `bytes`; we bound every
    // buffer read by that size.
    unsafe {
        let n = (*abl).mNumberBuffers as usize;
        let first = (&raw const (*abl).mBuffers).cast::<AudioBuffer>();
        let header = first as usize - abl as usize;
        (0..n)
            .take_while(|i| header + (i + 1) * size_of::<AudioBuffer>() <= bytes)
            .map(|i| (*first.add(i)).mNumberChannels)
            .sum()
    }
}

/// Four-character code as text (`'bltn'` → `"bltn"`).
pub fn fourcc(code: u32) -> String {
    code.to_be_bytes()
        .iter()
        .map(|&b| if b.is_ascii_graphic() { b as char } else { '?' })
        .collect()
}

/// One HAL device as S8 and the capture owner see it.
#[derive(Clone, Debug)]
pub struct DeviceInfo {
    pub id: AudioObjectID,
    pub uid: String,
    pub name: String,
    /// FourCC transport, e.g. `bltn`, `usb `, `blue`, `virt`.
    pub transport: String,
    pub bluetooth: bool,
    pub alive: bool,
    pub input_channels: u32,
    pub output_channels: u32,
    pub nominal_rate_hz: f64,
    /// Current IO buffer size (frames per callback).
    pub buffer_frames: u32,
    /// Input-scope device latency and safety offset, frames: the delay between
    /// the acoustic event and the input timestamp the HAL reports.
    pub input_latency_frames: u32,
    pub input_safety_offset_frames: u32,
    pub running_somewhere: bool,
}

pub fn describe(id: AudioObjectID) -> DeviceInfo {
    let g = kAudioObjectPropertyScopeGlobal;
    let transport: u32 =
        get(id, addr(kAudioDevicePropertyTransportType, g), "transport").unwrap_or_default();
    DeviceInfo {
        id,
        uid: get_string(id, kAudioDevicePropertyDeviceUID).unwrap_or_default(),
        name: get_string(id, kAudioObjectPropertyName).unwrap_or_default(),
        transport: fourcc(transport),
        bluetooth: transport == kAudioDeviceTransportTypeBluetooth || transport == TRANSPORT_BLE,
        alive: get::<u32>(id, addr(kAudioDevicePropertyDeviceIsAlive, g), "alive")
            .is_ok_and(|v| v != 0),
        input_channels: channels(id, kAudioObjectPropertyScopeInput),
        output_channels: channels(id, kAudioObjectPropertyScopeOutput),
        nominal_rate_hz: get(id, addr(kAudioDevicePropertyNominalSampleRate, g), "rate")
            .unwrap_or_default(),
        buffer_frames: get(
            id,
            addr(kAudioDevicePropertyBufferFrameSize, g),
            "buffer size",
        )
        .unwrap_or_default(),
        input_latency_frames: get(
            id,
            addr(kAudioDevicePropertyLatency, kAudioObjectPropertyScopeInput),
            "latency",
        )
        .unwrap_or_default(),
        input_safety_offset_frames: get(
            id,
            addr(
                kAudioDevicePropertySafetyOffset,
                kAudioObjectPropertyScopeInput,
            ),
            "safety offset",
        )
        .unwrap_or_default(),
        running_somewhere: is_running_somewhere(id),
    }
}

/// True when any process (including us) is running IO on the device; a cold
/// open on such a device isn't really cold.
pub fn is_running_somewhere(id: AudioObjectID) -> bool {
    get::<u32>(
        id,
        addr(
            kAudioDevicePropertyDeviceIsRunningSomewhere,
            kAudioObjectPropertyScopeGlobal,
        ),
        "running somewhere",
    )
    .is_ok_and(|v| v != 0)
}

/// Every device with at least one input channel.
pub fn input_devices() -> Result<Vec<DeviceInfo>, SourceError> {
    let ids: Vec<AudioObjectID> = get_array(
        SYSTEM,
        addr(
            kAudioHardwarePropertyDevices,
            kAudioObjectPropertyScopeGlobal,
        ),
        "device list",
    )?;
    Ok(ids
        .into_iter()
        .map(describe)
        .filter(|d| d.input_channels > 0)
        .collect())
}

pub fn default_input() -> Option<AudioObjectID> {
    let a = addr(
        kAudioHardwarePropertyDefaultInputDevice,
        kAudioObjectPropertyScopeGlobal,
    );
    get::<AudioObjectID>(SYSTEM, a, "default input")
        .ok()
        .filter(|&id| id != 0)
}

pub fn default_output() -> Option<AudioObjectID> {
    let a = addr(
        kAudioHardwarePropertyDefaultOutputDevice,
        kAudioObjectPropertyScopeGlobal,
    );
    get::<AudioObjectID>(SYSTEM, a, "default output")
        .ok()
        .filter(|&id| id != 0)
}

/// Resolves a persisted UID with `kAudioHardwarePropertyTranslateUIDToDevice`
/// and confirms the device is alive and has input (03).
pub fn device_for_uid(uid: &str) -> Result<AudioObjectID, SourceError> {
    let cf = CFString::from_str(uid);
    let qualifier: *const CFString = &*cf;
    let a = addr(
        kAudioHardwarePropertyTranslateUIDToDevice,
        kAudioObjectPropertyScopeGlobal,
    );
    let mut id: AudioObjectID = 0;
    let mut size = size_of::<AudioObjectID>() as u32;
    // SAFETY: the qualifier is a live CFStringRef of pointer size; `id` is a
    // writable AudioObjectID.
    let rc = unsafe {
        AudioObjectGetPropertyData(
            SYSTEM,
            NonNull::from(&a),
            size_of::<*const CFString>() as u32,
            (&raw const qualifier).cast::<c_void>(),
            NonNull::from(&mut size),
            NonNull::from(&mut id).cast(),
        )
    };
    if rc != 0 {
        return Err(hal_err(rc, "translate UID"));
    }
    if id == 0 {
        return Err(SourceError::DeviceUnavailable(uid.to_string()));
    }
    let d = describe(id);
    if !d.alive || d.input_channels == 0 {
        return Err(SourceError::DeviceUnavailable(uid.to_string()));
    }
    Ok(id)
}

/// Pure default-device selection (03 §Device selection): when `prefer_non_bluetooth` is on
/// and the system default input is Bluetooth/BLE, pick a usable built-in input if one exists.
pub fn select_default_input(
    default_id: AudioObjectID,
    devices: &[DeviceInfo],
    prefer_non_bluetooth: bool,
) -> AudioObjectID {
    if !prefer_non_bluetooth {
        return default_id;
    }
    let default_is_bt = devices
        .iter()
        .find(|d| d.id == default_id)
        .is_some_and(|d| d.bluetooth);
    if !default_is_bt {
        return default_id;
    }
    let built_in_code = fourcc(kAudioDeviceTransportTypeBuiltIn);
    devices
        .iter()
        .find(|d| d.alive && d.input_channels > 0 && !d.bluetooth && d.transport == built_in_code)
        .map_or(default_id, |d| d.id)
}

/// Resolves `audio.device` to a CoreAudio input device ID (03 §Device selection).
/// Never writes any global macOS audio property.
pub fn resolve_input(
    device_uid: Option<&str>,
    prefer_non_bluetooth: bool,
) -> Result<AudioObjectID, SourceError> {
    if let Some(uid) = device_uid {
        return device_for_uid(uid);
    }
    let default_id =
        default_input().ok_or_else(|| SourceError::DeviceUnavailable("no default input".into()))?;
    if !prefer_non_bluetooth {
        return Ok(default_id);
    }
    let def = describe(default_id);
    if !def.bluetooth {
        return Ok(default_id);
    }
    let all = input_devices().unwrap_or_default();
    let chosen = select_default_input(default_id, &all, true);
    if chosen != default_id {
        tracing::info!(
            default_device = %def.name,
            chosen_id = chosen,
            "prefer_non_bluetooth: using built-in input instead of Bluetooth default"
        );
    }
    Ok(chosen)
}

type RouteCb = Box<dyn Fn() + Send + Sync>;

unsafe extern "C-unwind" fn route_listener_proc(
    _object: AudioObjectID,
    _count: u32,
    _addrs: NonNull<AudioObjectPropertyAddress>,
    client: *mut c_void,
) -> i32 {
    if !client.is_null() {
        // SAFETY: `client` is the `RouteCb` kept alive until `AudioRouteListener::drop`,
        // which unregisters both listeners before freeing it.
        let cb = unsafe { &*(client as *const RouteCb) };
        cb();
    }
    0
}

/// Watches `kAudioHardwarePropertyDevices` and `kAudioHardwarePropertyDefaultInputDevice`
/// (03 §Device selection). Unregisters before dropping its callback.
pub struct AudioRouteListener {
    ctx: *mut RouteCb,
    addrs: Vec<AudioObjectPropertyAddress>,
}

// SAFETY: `ctx` is only read from CoreAudio's listener thread and freed on Drop after
// `AudioObjectRemovePropertyListener` returns.
unsafe impl Send for AudioRouteListener {}

impl AudioRouteListener {
    pub fn start(on_change: impl Fn() + Send + Sync + 'static) -> Self {
        let cb: RouteCb = Box::new(on_change);
        let ctx = Box::into_raw(Box::new(cb));
        let wanted = [
            addr(
                kAudioHardwarePropertyDevices,
                kAudioObjectPropertyScopeGlobal,
            ),
            addr(
                kAudioHardwarePropertyDefaultInputDevice,
                kAudioObjectPropertyScopeGlobal,
            ),
        ];
        let mut installed = Vec::with_capacity(wanted.len());
        for a in wanted {
            // SAFETY: `ctx` lives until Drop removes the listener.
            let rc = unsafe {
                AudioObjectAddPropertyListener(
                    SYSTEM,
                    NonNull::from(&a),
                    Some(route_listener_proc),
                    ctx.cast(),
                )
            };
            if rc == 0 {
                installed.push(a);
            } else {
                tracing::warn!(
                    rc,
                    selector = a.mSelector,
                    "CoreAudio route listener failed"
                );
            }
        }
        Self {
            ctx,
            addrs: installed,
        }
    }
}

impl Drop for AudioRouteListener {
    fn drop(&mut self) {
        for a in &self.addrs {
            // SAFETY: matching removal for every registered address.
            unsafe {
                AudioObjectRemovePropertyListener(
                    SYSTEM,
                    NonNull::from(a),
                    Some(route_listener_proc),
                    self.ctx.cast(),
                );
            }
        }
        // SAFETY: listeners are removed; free the callback box.
        unsafe { drop(Box::from_raw(self.ctx)) };
    }
}

/// Classification of an active device property change (review 2026-11-28 X2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceEvent {
    /// Device disconnected or lost all input streams: abort the active take and drop hardware.
    Lost(&'static str),
    /// Benign format/stream change (e.g. Bluetooth A2DP→HFP switch while starting): keep the
    /// active take running and re-prepare the unit for the next take.
    Reconfigure(&'static str),
}

/// Configured format expectations for [`DeviceListener`].
#[derive(Clone, Copy, Debug)]
pub struct ListenerConfig {
    pub expected_rate_hz: f64,
    pub expected_channels: u32,
    pub bluetooth: bool,
}

/// Pure classification of a sample-rate change notification (review 2026-11-28 X2).
pub(crate) fn classify_rate_change(
    actual_rate_hz: Option<f64>,
    cfg: ListenerConfig,
    starting: bool,
) -> Option<DeviceEvent> {
    if let Some(rate) = actual_rate_hz
        && (rate - cfg.expected_rate_hz).abs() <= 1.0
    {
        return None;
    }
    if cfg.bluetooth || starting {
        Some(DeviceEvent::Reconfigure("input sample rate changed"))
    } else {
        Some(DeviceEvent::Lost("input sample rate changed"))
    }
}

/// Pure classification of an input stream-configuration change notification (review 2026-11-28 X2).
pub(crate) fn classify_stream_change(
    actual_channels: u32,
    cfg: ListenerConfig,
    starting: bool,
) -> Option<DeviceEvent> {
    if actual_channels == 0 {
        return Some(DeviceEvent::Lost("input stream removed"));
    }
    if actual_channels == cfg.expected_channels {
        return None;
    }
    if cfg.bluetooth || starting {
        Some(DeviceEvent::Reconfigure(
            "input stream configuration changed",
        ))
    } else {
        Some(DeviceEvent::Lost("input stream configuration changed"))
    }
}

type DeviceEventCb = Box<dyn Fn(DeviceEvent) + Send + Sync>;

struct DeviceListenerCtx {
    cb: DeviceEventCb,
    cfg: ListenerConfig,
    starting: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

unsafe extern "C-unwind" fn device_listener_proc(
    object: AudioObjectID,
    count: u32,
    addrs: NonNull<AudioObjectPropertyAddress>,
    client: *mut c_void,
) -> i32 {
    if client.is_null() {
        return 0;
    }
    // SAFETY: `addrs` has `count` elements; `client` lives until `DeviceListener::drop`
    // unregisters all listeners.
    let slice = unsafe { std::slice::from_raw_parts(addrs.as_ptr(), count as usize) };
    let ctx = unsafe { &*(client as *const DeviceListenerCtx) };
    let starting = ctx.starting.load(std::sync::atomic::Ordering::Acquire);
    for a in slice {
        match a.mSelector {
            s if s == kAudioDevicePropertyDeviceIsAlive => {
                let alive = get::<u32>(
                    object,
                    addr(
                        kAudioDevicePropertyDeviceIsAlive,
                        kAudioObjectPropertyScopeGlobal,
                    ),
                    "alive",
                )
                .is_ok_and(|v| v != 0);
                if !alive {
                    (ctx.cb)(DeviceEvent::Lost("input device disconnected"));
                    return 0;
                }
            }
            s if s == kAudioDevicePropertyNominalSampleRate => {
                let rate = get::<f64>(
                    object,
                    addr(
                        kAudioDevicePropertyNominalSampleRate,
                        kAudioObjectPropertyScopeGlobal,
                    ),
                    "rate",
                )
                .ok();
                if let Some(ev) = classify_rate_change(rate, ctx.cfg, starting) {
                    (ctx.cb)(ev);
                    return 0;
                }
            }
            s if s == kAudioDevicePropertyStreamConfiguration => {
                let ch = channels(object, kAudioObjectPropertyScopeInput);
                if let Some(ev) = classify_stream_change(ch, ctx.cfg, starting) {
                    (ctx.cb)(ev);
                    return 0;
                }
            }
            _ => {}
        }
    }
    0
}

/// Watches an active device's alive, sample-rate and input-stream properties (03 §Device
/// selection). Removed before the device's AUHAL unit is disposed.
pub struct DeviceListener {
    device: AudioObjectID,
    ctx: *mut DeviceListenerCtx,
    addrs: Vec<AudioObjectPropertyAddress>,
}

// SAFETY: `ctx` is only read from CoreAudio's listener thread and freed on Drop after
// `AudioObjectRemovePropertyListener` returns.
unsafe impl Send for DeviceListener {}

impl DeviceListener {
    pub fn start(
        device: AudioObjectID,
        cfg: ListenerConfig,
        starting: std::sync::Arc<std::sync::atomic::AtomicBool>,
        on_event: impl Fn(DeviceEvent) + Send + Sync + 'static,
    ) -> Self {
        let ctx = Box::into_raw(Box::new(DeviceListenerCtx {
            cb: Box::new(on_event),
            cfg,
            starting,
        }));
        let wanted = [
            addr(
                kAudioDevicePropertyDeviceIsAlive,
                kAudioObjectPropertyScopeGlobal,
            ),
            addr(
                kAudioDevicePropertyNominalSampleRate,
                kAudioObjectPropertyScopeGlobal,
            ),
            addr(
                kAudioDevicePropertyStreamConfiguration,
                kAudioObjectPropertyScopeInput,
            ),
        ];
        let mut installed = Vec::with_capacity(wanted.len());
        for a in wanted {
            // SAFETY: `ctx` lives until Drop removes the listener.
            let rc = unsafe {
                AudioObjectAddPropertyListener(
                    device,
                    NonNull::from(&a),
                    Some(device_listener_proc),
                    ctx.cast(),
                )
            };
            if rc == 0 {
                installed.push(a);
            }
        }
        Self {
            device,
            ctx,
            addrs: installed,
        }
    }
}

impl Drop for DeviceListener {
    fn drop(&mut self) {
        for a in &self.addrs {
            // SAFETY: matching removal for every registered address.
            unsafe {
                AudioObjectRemovePropertyListener(
                    self.device,
                    NonNull::from(a),
                    Some(device_listener_proc),
                    self.ctx.cast(),
                );
            }
        }
        // SAFETY: listeners are removed; free the callback box.
        unsafe { drop(Box::from_raw(self.ctx)) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: u32, transport: &str, bluetooth: bool, alive: bool, ch: u32) -> DeviceInfo {
        DeviceInfo {
            id,
            uid: format!("uid-{id}"),
            name: format!("dev-{id}"),
            transport: transport.into(),
            bluetooth,
            alive,
            input_channels: ch,
            output_channels: 0,
            nominal_rate_hz: 48_000.0,
            buffer_frames: 512,
            input_latency_frames: 0,
            input_safety_offset_frames: 0,
            running_somewhere: false,
        }
    }

    // review 2026-11-28 #6: SystemDefault{prefer_non_bluetooth} chooses built-in over a
    // Bluetooth default when built-in is usable, and respects prefer_non_bluetooth = false.
    #[test]
    fn select_default_avoids_bluetooth_when_preferred() {
        let bt = dev(10, "blue", true, true, 1);
        let builtin = dev(20, "bltn", false, true, 1);
        let usb = dev(30, "usb ", false, true, 2);

        assert_eq!(
            select_default_input(10, &[bt.clone(), builtin.clone(), usb.clone()], true),
            20,
            "Bluetooth default with prefer_non_bluetooth chooses built-in"
        );
        assert_eq!(
            select_default_input(10, &[bt.clone(), builtin.clone()], false),
            10,
            "prefer_non_bluetooth = false keeps Bluetooth default"
        );
        assert_eq!(
            select_default_input(30, &[bt.clone(), builtin.clone(), usb.clone()], true),
            30,
            "non-Bluetooth default (USB) stays selected"
        );
        assert_eq!(
            select_default_input(10, &[bt.clone(), usb], true),
            10,
            "no built-in input falls back to default"
        );
        let dead_builtin = dev(21, "bltn", false, false, 1);
        assert_eq!(
            select_default_input(10, &[bt, dead_builtin], true),
            10,
            "dead built-in input falls back to default"
        );
    }

    // review 2026-11-28 B17: array_len_for_bytes rounds up so backing storage is always at
    // least `size` bytes even when CoreAudio reports a non-multiple of `size_of::<T>()`.
    #[test]
    fn array_len_rounds_up_for_odd_sizes() {
        assert_eq!(array_len_for_bytes(0, 8), 0);
        assert_eq!(array_len_for_bytes(8, 8), 1);
        assert_eq!(array_len_for_bytes(20, 8), 3);
        assert!(array_len_for_bytes(20, 8) * 8 >= 20);
        assert_eq!(array_len_for_bytes(1, 4), 1);
    }

    // review 2026-11-28 X2: Bluetooth A2DP→HFP rate/stream notifications and unchanged
    // properties must not report DeviceEvent::Lost and abort an active take.
    #[test]
    fn device_change_classification_handles_bluetooth_and_benign_events() {
        let bt = ListenerConfig {
            expected_rate_hz: 48_000.0,
            expected_channels: 1,
            bluetooth: true,
        };
        let usb = ListenerConfig {
            expected_rate_hz: 48_000.0,
            expected_channels: 2,
            bluetooth: false,
        };
        // Same rate/channels → benign no-op.
        assert_eq!(classify_rate_change(Some(48_000.0), bt, false), None);
        assert_eq!(classify_rate_change(Some(48_000.0), usb, false), None);
        assert_eq!(classify_stream_change(1, bt, false), None);
        assert_eq!(classify_stream_change(2, usb, false), None);
        // Bluetooth A2DP (48 kHz) → HFP (16 kHz / 24 kHz) reconfigures for next take, never fails.
        assert!(matches!(
            classify_rate_change(Some(16_000.0), bt, true),
            Some(DeviceEvent::Reconfigure(_))
        ));
        assert!(matches!(
            classify_rate_change(Some(24_000.0), bt, false),
            Some(DeviceEvent::Reconfigure(_))
        ));
        // Startup transition on non-BT also defers to Reconfigure; steady-state rate change is Lost.
        assert!(matches!(
            classify_rate_change(Some(44_100.0), usb, true),
            Some(DeviceEvent::Reconfigure(_))
        ));
        assert!(matches!(
            classify_rate_change(Some(44_100.0), usb, false),
            Some(DeviceEvent::Lost(_))
        ));
        // Zero input channels is always Lost (even on Bluetooth).
        assert!(matches!(
            classify_stream_change(0, bt, true),
            Some(DeviceEvent::Lost(_))
        ));
        // Channel change on Bluetooth reconfigures; steady-state USB channel change is Lost.
        assert!(matches!(
            classify_stream_change(2, bt, false),
            Some(DeviceEvent::Reconfigure(_))
        ));
        assert!(matches!(
            classify_stream_change(1, usb, false),
            Some(DeviceEvent::Lost(_))
        ));
    }
}
