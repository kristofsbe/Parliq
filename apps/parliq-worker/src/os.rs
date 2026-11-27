//! The two OS touches the worker needs, chosen at this composition root: the job thread's
//! QoS and the process footprint. Native calls stay in the platform crates.

use parliq_ipc::worker::Footprint;

/// Sets the calling (job) thread's QoS before the backend creates its pools, and names
/// what took effect.
pub fn set_job_qos(interactive: bool) -> &'static str {
    #[cfg(target_os = "macos")]
    {
        // 08 §QoS: an explicit timing run clears an inherited background process policy;
        // a normal Labs run keeps it.
        if interactive {
            let p = parliq_macos::residency::clear_background_policy();
            tracing::info!(?p, "process policy for the timing run");
        }
        parliq_macos::residency::worker_thread_qos(interactive);
        if interactive {
            "user_interactive"
        } else {
            "background"
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = interactive;
        // parliq-linux / parliq-windows (M7/M8) bring the background policy here.
        "default (not lowered on this OS yet)"
    }
}

/// `phys_footprint`, its lifetime peak, CPU time and billed energy on macOS; VmRSS, VmHWM
/// and CPU time (`/proc/self/stat`) on Linux, which has no per-process energy.
pub fn footprint() -> Footprint {
    #[cfg(target_os = "macos")]
    {
        parliq_macos::procstats::self_stats()
            .map(|s| Footprint {
                current: Some(s.phys_footprint),
                peak: Some(s.lifetime_max_phys_footprint),
                cpu_ns: Some(s.cpu_ns),
                energy_nj: Some(s.energy_nj),
            })
            .unwrap_or_default()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
            return Footprint::default();
        };
        let kib = |key: &str| {
            status
                .lines()
                .find_map(|l| l.strip_prefix(key))
                .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
                .map(|k| k * 1024)
        };
        // utime + stime of the whole process (fields 14 and 15 after the `comm` field), in
        // clock ticks: USER_HZ is 100 on every Linux ABI Parliq targets.
        let cpu_ns = std::fs::read_to_string("/proc/self/stat")
            .ok()
            .and_then(|t| {
                let rest = t.rsplit_once(')')?.1;
                let f: Vec<&str> = rest.split_whitespace().collect();
                let ticks = f.get(11)?.parse::<u64>().ok()? + f.get(12)?.parse::<u64>().ok()?;
                Some(ticks * 10_000_000)
            });
        Footprint {
            current: kib("VmRSS:"),
            peak: kib("VmHWM:"),
            cpu_ns,
            energy_nj: None,
        }
    }
}
