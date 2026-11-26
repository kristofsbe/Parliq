//! Driving the dev bundle's Studio from `e2e studio-history` and `perf studio-open-close`
//! (13 §3.3.1: Studio is its own process and quits when its window closes).

use std::process::Command;
use std::time::{Duration, Instant};

/// The Studio executable inside the installed dev bundle.
pub const STUDIO_PATTERN: &str = "Parliq Studio Dev.app/Contents/MacOS/parliq-studio";
const STUDIO_ID: &str = "app.parliq.studio.dev";

pub fn pid() -> Option<i32> {
    let out = Command::new("pgrep")
        .args(["-f", STUDIO_PATTERN])
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .and_then(|l| l.trim().parse().ok())
}

/// Waits up to `limit` for Studio to be running; returns its pid and how long it took.
pub fn wait_running(limit: Duration) -> Option<(i32, Duration)> {
    let t0 = Instant::now();
    while t0.elapsed() < limit {
        if let Some(p) = pid() {
            return Some((p, t0.elapsed()));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

/// Waits up to `limit` for Studio to exit; returns how long it took.
pub fn wait_gone(limit: Duration) -> Option<Duration> {
    let t0 = Instant::now();
    while t0.elapsed() < limit {
        if pid().is_none() {
            return Some(t0.elapsed());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

/// Closes Studio's window the way a person does (⌘W to the frontmost Studio, through
/// System Events), falling back to a Quit Apple event when System Events can't post keys
/// (no Accessibility grant for the ssh session). Returns which one ran.
pub fn close() -> &'static str {
    let script = format!(
        "tell application id \"{STUDIO_ID}\" to activate\n\
         delay 0.5\n\
         tell application \"System Events\" to keystroke \"w\" using command down"
    );
    let keyed = Command::new("osascript")
        .args(["-e", &script])
        .output()
        .is_ok_and(|o| o.status.success());
    if keyed && wait_gone(Duration::from_secs(5)).is_some() {
        return "cmd-w";
    }
    let _ = Command::new("osascript")
        .args([
            "-e",
            &format!("tell application id \"{STUDIO_ID}\" to quit"),
        ])
        .output();
    "quit-event"
}

/// `~/Library/Logs/Parliq Dev/studio.log`, from byte `from` on.
pub fn log_since(from: u64) -> String {
    let path = log_path();
    let text = std::fs::read(&path).unwrap_or_default();
    String::from_utf8_lossy(text.get(from as usize..).unwrap_or_default()).into_owned()
}

pub fn log_len() -> u64 {
    std::fs::metadata(log_path()).map_or(0, |m| m.len())
}

fn log_path() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
        .join("Library/Logs/Parliq Dev/studio.log")
}
