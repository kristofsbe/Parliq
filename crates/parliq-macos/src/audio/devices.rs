//! CoreAudio HAL device queries (03 · Device selection and AUHAL). Read-only:
//! Parliq never writes global input/output device, rate or volume properties.

use objc2_core_audio::{
    AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectID,
    AudioObjectPropertyAddress, AudioObjectPropertyScope, AudioObjectPropertySelector,
    kAudioDevicePropertyBufferFrameSize, kAudioDevicePropertyDeviceIsAlive,
    kAudioDevicePropertyDeviceIsRunningSomewhere, kAudioDevicePropertyDeviceUID,
    kAudioDevicePropertyLatency, kAudioDevicePropertyNominalSampleRate,
    kAudioDevicePropertySafetyOffset, kAudioDevicePropertyStreamConfiguration,
    kAudioDevicePropertyTransportType, kAudioDeviceTransportTypeBluetooth,
    kAudioHardwarePropertyDefaultInputDevice, kAudioHardwarePropertyDefaultOutputDevice,
    kAudioHardwarePropertyDevices, kAudioHardwarePropertyTranslateUIDToDevice,
    kAudioObjectPropertyElementMain, kAudioObjectPropertyName, kAudioObjectPropertyScopeGlobal,
    kAudioObjectPropertyScopeInput, kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject,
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
    let mut v = vec![T::default(); size as usize / size_of::<T>()];
    if v.is_empty() {
        return Ok(v);
    }
    // SAFETY: `v` has room for `size` bytes.
    let rc = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&a),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::new_unchecked(v.as_mut_ptr()).cast(),
        )
    };
    if rc != 0 {
        return Err(hal_err(rc, context));
    }
    v.truncate(size as usize / size_of::<T>());
    Ok(v)
}

/// Total channels of the device's streams in `scope`.
fn channels(device: AudioObjectID, scope: AudioObjectPropertyScope) -> u32 {
    let a = addr(kAudioDevicePropertyStreamConfiguration, scope);
    // u64 backing keeps the AudioBufferList's 8-byte alignment.
    let Ok(raw) = get_array::<u64>(device, a, "stream configuration") else {
        return 0;
    };
    if raw.is_empty() {
        return 0;
    }
    let bytes = raw.len() * 8;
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
