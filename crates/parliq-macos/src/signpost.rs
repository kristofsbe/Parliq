//! `os_signpost` sink for `parliq_platform::signpost` (10 §2.4): subsystem = the
//! profile's agent bundle id (`app.parliq.agent` / `app.parliq.agent.dev`, 08), category
//! `pipeline`. A small C shim (`csrc/signpost.c`) expands the signpost macros, which need
//! literal names; Rust passes the name index. Payload: `t_ns=<host ns> v=<value>`.
//!
//! Read back with `log show --signpost --style ndjson --predicate 'subsystem == "…"'`
//! (`xtask perf` does) or in Instruments' os_signpost / Points of Interest views.

use crate::audio::ffi::now_ns;
use parliq_platform::signpost::{Kind, Name, Signposter};
use std::ffi::{CString, c_char, c_void};

unsafe extern "C" {
    fn pq_signpost_log(subsystem: *const c_char) -> *mut c_void;
    fn pq_signpost_emit(log: *mut c_void, kind: u8, name: u8, id: u64, t_ns: u64, value: i64);
    #[cfg(test)]
    fn pq_signpost_name(name: u8) -> *const c_char;
}

/// One `os_log_t` for the process. **Thread:** any.
pub struct OsSignposter {
    log: *mut c_void,
}

// SAFETY: `os_log_t` objects are immutable after creation and documented thread-safe;
// the handle is never freed (one per process).
unsafe impl Send for OsSignposter {}
// SAFETY: as above.
unsafe impl Sync for OsSignposter {}

impl OsSignposter {
    /// `subsystem`: the profile's agent bundle id. `None` if it contains a NUL.
    pub fn new(subsystem: &str) -> Option<Self> {
        let sub = CString::new(subsystem).ok()?;
        // SAFETY: a valid C string; os_log_create copies it and never returns NULL
        // (it falls back to the default log).
        let log = unsafe { pq_signpost_log(sub.as_ptr()) };
        (!log.is_null()).then_some(Self { log })
    }

    /// Installs this process's sink under `subsystem`. Returns false if a sink was
    /// already installed or the subsystem is invalid.
    pub fn install(subsystem: &str) -> bool {
        Self::new(subsystem).is_some_and(|s| parliq_platform::signpost::install(Box::new(s)))
    }
}

impl Signposter for OsSignposter {
    #[inline]
    fn now_ns(&self) -> u64 {
        now_ns()
    }

    #[inline]
    fn emit(&self, kind: Kind, name: Name, id: u64, t_ns: u64, value: i64) {
        // SAFETY: `log` came from os_log_create and lives for the process; the shim
        // ignores unknown names. os_signpost is non-blocking (ring buffer).
        unsafe { pq_signpost_emit(self.log, kind as u8, name as u8, id, t_ns, value) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    // Protects 10 §2.4: the names Instruments and `xtask perf` see are the Rust names.
    #[test]
    fn shim_names_match_rust_names() {
        for (i, n) in Name::ALL.iter().enumerate() {
            assert_eq!(*n as usize, i, "Name::ALL out of order at {i}");
            // SAFETY: the shim returns a static C string for every index.
            let c = unsafe { CStr::from_ptr(pq_signpost_name(*n as u8)) };
            assert_eq!(c.to_str().ok(), Some(n.as_str()));
        }
    }
}
