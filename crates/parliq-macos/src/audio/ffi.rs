//! Small libSystem bindings the capture code needs: mach time, thread identity
//! and `proc_pid_rusage` (10 §2.1). Everything here is callable from the HAL
//! thread except [`rusage_self`].

use std::ffi::{c_int, c_void};
use std::mem::MaybeUninit;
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
    fn proc_pid_rusage(pid: c_int, flavor: c_int, buffer: *mut c_void) -> c_int;
    fn getpid() -> c_int;
    fn gethostname(name: *mut u8, len: usize) -> c_int;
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

/// The 10 §2.1 subset of `struct rusage_info_v6` the S8 spike reads. The full
/// layout is declared so the size matches the SDK (464 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)] // full SDK layout; only some fields are read
struct RusageInfoV6 {
    ri_uuid: [u8; 16],
    ri_user_time: u64,
    ri_system_time: u64,
    ri_pkg_idle_wkups: u64,
    ri_interrupt_wkups: u64,
    ri_rest_a: [u64; 27], // ri_pageins ..= ri_cycles
    ri_billed_energy: u64,
    ri_serviced_energy: u64,
    ri_rest_b: [u64; 7], // ri_interval_max_phys_footprint ..= ri_pcycles
    ri_energy_nj: u64,
    ri_rest_c: [u64; 15], // ri_penergy_nj ..= ri_reserved
}

const _: () = assert!(std::mem::size_of::<RusageInfoV6>() == 464);

const RUSAGE_INFO_V6: c_int = 6;

/// CPU, wakeup and energy counters of this process at one instant.
#[derive(Clone, Copy, Debug, Default)]
pub struct Rusage {
    pub at_ns: u64,
    /// User + system CPU time, ns.
    pub cpu_ns: u64,
    pub pkg_idle_wkups: u64,
    pub interrupt_wkups: u64,
    /// Process-billed energy, nJ (10 §2.1: not SoC energy).
    pub energy_nj: u64,
}

pub fn rusage_self() -> Option<Rusage> {
    let mut info = MaybeUninit::<RusageInfoV6>::zeroed();
    // SAFETY: the buffer is a correctly sized, writable rusage_info_v6.
    let rc = unsafe { proc_pid_rusage(getpid(), RUSAGE_INFO_V6, info.as_mut_ptr().cast()) };
    if rc != 0 {
        return None;
    }
    // SAFETY: the kernel filled the struct (rc == 0); all fields are integers.
    let r = unsafe { info.assume_init() };
    let tb = timebase();
    Some(Rusage {
        at_ns: now_ns(),
        cpu_ns: tb.ticks_to_ns(r.ri_user_time + r.ri_system_time),
        pkg_idle_wkups: r.ri_pkg_idle_wkups,
        interrupt_wkups: r.ri_interrupt_wkups,
        energy_nj: r.ri_energy_nj,
    })
}
