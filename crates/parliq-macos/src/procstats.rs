//! This process's CPU time, wakeups and `phys_footprint` (`proc_pid_rusage`,
//! RUSAGE_INFO_V2), for spike measurements and later `xtask perf`.

use std::ffi::c_void;

#[repr(C)]
#[derive(Default)]
struct RusageInfoV2 {
    uuid: [u8; 16],
    user_time: u64,
    system_time: u64,
    pkg_idle_wkups: u64,
    interrupt_wkups: u64,
    pageins: u64,
    wired_size: u64,
    resident_size: u64,
    phys_footprint: u64,
    proc_start_abstime: u64,
    proc_exit_abstime: u64,
    child_user_time: u64,
    child_system_time: u64,
    child_pkg_idle_wkups: u64,
    child_interrupt_wkups: u64,
    child_pageins: u64,
    child_elapsed_abstime: u64,
    diskio_bytesread: u64,
    diskio_byteswritten: u64,
}

#[repr(C)]
#[derive(Default)]
struct MachTimebase {
    numer: u32,
    denom: u32,
}

const RUSAGE_INFO_V2: i32 = 2;

unsafe extern "C" {
    fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut c_void) -> i32;
    fn mach_timebase_info(info: *mut MachTimebase) -> i32;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcStats {
    /// User + system CPU time, nanoseconds.
    pub cpu_ns: u64,
    /// Package-idle plus interrupt wakeups.
    pub wakeups: u64,
    pub phys_footprint: u64,
}

/// Samples this process. `None` if the kernel call fails.
pub fn self_stats() -> Option<ProcStats> {
    let mut info = RusageInfoV2::default();
    let mut tb = MachTimebase::default();
    // SAFETY: both buffers are correctly sized, writable and outlive the calls.
    let (rc, tbrc) = unsafe {
        (
            proc_pid_rusage(
                std::process::id() as i32,
                RUSAGE_INFO_V2,
                (&raw mut info).cast(),
            ),
            mach_timebase_info(&raw mut tb),
        )
    };
    if rc != 0 || tbrc != 0 || tb.denom == 0 {
        return None;
    }
    // CPU times are in Mach absolute-time units on Apple silicon.
    let ticks = u128::from(info.user_time + info.system_time);
    let cpu_ns = (ticks * u128::from(tb.numer) / u128::from(tb.denom)) as u64;
    Some(ProcStats {
        cpu_ns,
        wakeups: info.pkg_idle_wkups + info.interrupt_wkups,
        phys_footprint: info.phys_footprint,
    })
}
