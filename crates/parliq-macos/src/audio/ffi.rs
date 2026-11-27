//! Small libSystem bindings the capture code needs: mach time and thread
//! identity (callable from the HAL thread), plus the host name.

use std::ffi::c_int;
use std::sync::OnceLock;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct MachTimebaseInfo {
    numer: u32,
    denom: u32,
}

unsafe extern "C" {
    fn mach_absolute_time() -> u64;
    fn mach_continuous_time() -> u64;
    fn mach_timebase_info(info: *mut MachTimebaseInfo) -> c_int;
    fn pthread_self() -> usize;
    fn gethostname(name: *mut u8, len: usize) -> c_int;
    fn pthread_set_qos_class_self_np(qos: u32, relative_priority: c_int) -> c_int;
}

/// `QOS_CLASS_USER_INTERACTIVE`.
const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;

/// Raises the calling thread to user-interactive QoS (the input and coordinator threads).
pub fn set_user_interactive_qos() {
    // SAFETY: no preconditions; affects only the calling thread.
    unsafe {
        pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
    }
}

/// `QOS_CLASS_BACKGROUND` (02b worker protocol: normal Labs runs).
const QOS_CLASS_BACKGROUND: u32 = 0x09;

/// Lowers the calling thread to background QoS; threads it creates afterwards inherit it.
pub fn set_background_qos() {
    // SAFETY: no preconditions; affects only the calling thread.
    unsafe {
        pthread_set_qos_class_self_np(QOS_CLASS_BACKGROUND, 0);
    }
}

/// `QOS_CLASS_UTILITY`.
const QOS_CLASS_UTILITY: u32 = 0x11;

/// Lowers the calling thread to utility QoS (08: retention).
pub fn set_utility_qos() {
    // SAFETY: no preconditions; affects only the calling thread.
    unsafe {
        pthread_set_qos_class_self_np(QOS_CLASS_UTILITY, 0);
    }
}

/// Short host name (`mini-m4.local` → `mini-m4`).
pub fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: writable buffer of the given length.
    if unsafe { gethostname(buf.as_mut_ptr(), buf.len()) } != 0 {
        return "unknown".into();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let name = String::from_utf8_lossy(&buf[..end]).into_owned();
    name.split('.').next().unwrap_or(&name).to_string()
}

/// Mach timebase (`numer/denom` converts ticks to ns). Read once, before any
/// callback runs, so the HAL thread only ever sees the cached copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timebase {
    pub numer: u32,
    pub denom: u32,
}

static TIMEBASE: OnceLock<Timebase> = OnceLock::new();

pub fn timebase() -> Timebase {
    *TIMEBASE.get_or_init(|| {
        let mut info = MachTimebaseInfo::default();
        // SAFETY: valid out-pointer; the call has no other preconditions.
        let rc = unsafe { mach_timebase_info(&mut info) };
        if rc != 0 || info.denom == 0 {
            Timebase { numer: 1, denom: 1 }
        } else {
            Timebase {
                numer: info.numer,
                denom: info.denom,
            }
        }
    })
}

impl Timebase {
    #[inline]
    pub fn ticks_to_ns(self, ticks: u64) -> u64 {
        (u128::from(ticks) * u128::from(self.numer) / u128::from(self.denom)) as u64
    }
}

/// Raw mach ticks (the `AudioTimeStamp.mHostTime` domain).
#[inline]
pub fn now_ticks() -> u64 {
    // SAFETY: no preconditions; reads the commpage clock.
    unsafe { mach_absolute_time() }
}

/// Mach ticks including time asleep (diagnostics only).
pub fn continuous_ticks() -> u64 {
    // SAFETY: no preconditions.
    unsafe { mach_continuous_time() }
}

/// Monotonic host nanoseconds, the domain every capture timestamp uses.
#[inline]
pub fn now_ns() -> u64 {
    timebase().ticks_to_ns(now_ticks())
}

/// Opaque id of the calling thread (a TSD register read; RT-safe).
#[inline]
pub fn thread_id() -> usize {
    // SAFETY: no preconditions.
    unsafe { pthread_self() }
}
