//! `SIGSTOP` / `SIGCONT` for the agent's own Labs worker (02b §Worker protocol,
//! `parliq_platform::ProcessSuspend`).

use parliq_platform::ProcessSuspend;

/// Darwin's signal numbers (`<sys/signal.h>`); Linux numbers them differently.
const SIGSTOP: i32 = 17;
const SIGCONT: i32 = 19;

unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}

/// Signals an owned, unreaped child (the trait's contract keeps the PID from being reused).
#[derive(Clone, Copy, Debug, Default)]
pub struct Signals;

fn signal(pid: u32, sig: i32) -> std::io::Result<()> {
    let pid =
        i32::try_from(pid).map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    if pid <= 0 {
        // 0 and negatives address process groups; never signal more than the one child.
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    // SAFETY: `kill` takes plain integers and has no memory effects.
    if unsafe { kill(pid, sig) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

impl ProcessSuspend for Signals {
    fn suspend(&self, pid: u32) -> std::io::Result<()> {
        signal(pid, SIGSTOP)
    }

    fn resume(&self, pid: u32) -> std::io::Result<()> {
        signal(pid, SIGCONT)
    }

    /// Own process group: if the agent dies with the worker stopped, the orphaned group
    /// gets `SIGHUP` + `SIGCONT` from the kernel (checked on macOS 27 and Linux), so the
    /// worker exits instead of staying stopped. It still exits on stdin EOF when running.
    fn isolate_child(&self, cmd: &mut std::process::Command) {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
}
