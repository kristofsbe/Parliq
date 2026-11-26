//! Permissions, paths, status item, HUD and other system services.

use parliq_core::Profile;
use std::path::PathBuf;

/// One independently observed capability (08 · Permissions).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Capability {
    Microphone,
    ListenEvents,
    ActiveTap,
    Accessibility,
    PostEvents,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grant {
    Granted,
    Denied,
    NotDetermined,
    Restricted,
    Unknown,
}

/// Permission status and explicit, user-initiated requests. Only the agent calls this.
pub trait Permissions {
    fn status(&self, cap: Capability) -> Grant;
    /// Shows the OS prompt where one exists. Never called without a user action.
    fn request(&self, cap: Capability);
}

/// Per-profile owner-private locations.
pub trait Paths {
    fn store_root(&self, profile: Profile) -> PathBuf;
}

/// Memory pressure level delivered to the coordinator (coalesced).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PressureLevel {
    Normal,
    Warn,
    Critical,
}

pub trait PressureMonitor {
    fn start(&mut self, on_level: Box<dyn Fn(PressureLevel) + Send>);
}

/// Wakes a parked thread from any thread (native wakeup primitive).
pub trait Wakeup: Send + Sync {
    fn wake(&self);
}

/// Menu bar / tray item. **Thread:** main only.
pub trait StatusItem {
    fn set_listening(&mut self, listening: bool);
}

pub trait Autostart {
    fn enabled(&self) -> bool;
    fn set_enabled(&mut self, on: bool) -> Result<(), String>;
}

/// HUD bubble states (13 §3.1). Bubble-level: arming is outline only, listening is filled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HudPhase {
    Hidden,
    Arming,
    Listening,
    Processing,
    Done,
}

/// The HUD surface. Fed from any thread through owned messages; presents nothing
/// while hidden. Rune overlay by default, AppKit fallback only if S-UI2 trips.
pub trait HudSurface: Send {
    fn set_phase(&self, phase: HudPhase);
    /// Quantized meter level 0..=7; presents only on change.
    fn set_level(&self, level: u8);
}

/// Authenticated local IPC transport (Unix socket + peer credentials, named pipe
/// + token check). `parliq-ipc` is the codec over whatever this yields.
pub trait IpcTransport {
    type Conn: std::io::Read + std::io::Write + Send;
    fn accept(&mut self) -> std::io::Result<Self::Conn>;
}
