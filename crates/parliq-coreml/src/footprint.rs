//! Process memory accounting through `proc_pid_rusage(RUSAGE_INFO_V6)` (10-performance.md).

use std::ffi::{c_int, c_void};

use crate::CoreMlError;

const RUSAGE_INFO_V6: c_int = 6;

/// `struct rusage_info_v6` from the macOS 27 SDK `<sys/resource.h>`: a 16-byte UUID followed by
/// 56 `uint64_t` fields (50 named, 6 reserved). Only the indices below are read.
#[repr(C)]
struct RusageInfoV6 {
    uuid: [u8; 16],
    fields: [u64; 56],
}

const _: () = assert!(std::mem::size_of::<RusageInfoV6>() == 16 + 56 * 8);

const PHYS_FOOTPRINT: usize = 7;
const LIFETIME_MAX_PHYS_FOOTPRINT: usize = 28;
const NEURAL_FOOTPRINT: usize = 44;
const LIFETIME_MAX_NEURAL_FOOTPRINT: usize = 45;

unsafe extern "C" {
    fn proc_pid_rusage(pid: c_int, flavor: c_int, buffer: *mut c_void) -> c_int;
}

/// A footprint sample of the current process, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Footprint {
    pub phys_footprint: u64,
    pub lifetime_max_phys_footprint: u64,
    /// Memory the kernel bills to this process for the Neural Engine (`ri_neural_footprint`).
    pub neural_footprint: u64,
    pub lifetime_max_neural_footprint: u64,
}

/// Samples the current process.
pub fn current() -> Result<Footprint, CoreMlError> {
    let mut info = RusageInfoV6 {
        uuid: [0; 16],
        fields: [0; 56],
    };
    let pid = c_int::try_from(std::process::id())
        .map_err(|_| CoreMlError::Rusage(std::io::Error::other("pid out of range")))?;
    // SAFETY: `info` is a correctly sized, writable `rusage_info_v6` for the V6 flavor.
    let rc = unsafe { proc_pid_rusage(pid, RUSAGE_INFO_V6, (&raw mut info).cast::<c_void>()) };
    if rc != 0 {
        return Err(CoreMlError::Rusage(std::io::Error::last_os_error()));
    }
    let _ = info.uuid;
    Ok(Footprint {
        phys_footprint: info.fields[PHYS_FOOTPRINT],
        lifetime_max_phys_footprint: info.fields[LIFETIME_MAX_PHYS_FOOTPRINT],
        neural_footprint: info.fields[NEURAL_FOOTPRINT],
        lifetime_max_neural_footprint: info.fields[LIFETIME_MAX_NEURAL_FOOTPRINT],
    })
}
