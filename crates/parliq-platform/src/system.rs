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
///
/// `status` must be cheap (a preflight query, no prompt, no IPC to other apps): the agent
/// probes at most once a second while onboarding is visible (08 · Permissions). Every
/// method runs off the main thread and off the release path.
pub trait Permissions: Send + Sync {
    fn status(&self, cap: Capability) -> Grant;
    /// Shows the OS prompt where one exists. Never called without a user action.
    fn request(&self, cap: Capability);
    /// Opens the OS settings pane where the user grants `cap` (13 §2.10 deep link).
    fn open_settings(&self, cap: Capability) -> Result<(), String>;
    /// The running app's code identity, compared with the one stored at the last
    /// successful probe to tell a possibly stale grant (08 · Permissions). `None` where
    /// grants aren't tied to a code identity.
    fn identity(&self) -> Option<AppIdentity> {
        None
    }
    /// What an explicit repair of `cap` resets: the OS service name and the app it's
    /// scoped to, or `None` when `cap` has no bundle-scoped reset (the UI then points to
    /// the settings pane).
    fn repair_target(&self, _cap: Capability) -> Option<RepairTarget> {
        None
    }
    /// The bundle-scoped reset of `cap` alone (08: `tccutil reset <service> <bundle>`),
    /// run only on the user's explicit repair. `Ok` names the command that ran.
    fn reset(&self, _cap: Capability) -> Result<String, String> {
        Err("no permission reset on this platform".into())
    }
}

/// Bundle path and designated requirement of the running app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppIdentity {
    pub path: String,
    pub requirement: String,
}

/// The one service and app an explicit repair resets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepairTarget {
    pub service: String,
    pub bundle_id: String,
}

/// Per-profile owner-private locations.
pub trait Paths {
    fn store_root(&self, profile: Profile) -> PathBuf;
}

/// Memory pressure level, coalesced to the highest level present (defined in core).
pub use parliq_core::PressureLevel;

/// System memory pressure notifications (04 §7.2, 08 · memory pressure).
/// `on_level` runs on a utility queue owned by the monitor, never on main; it only
/// posts (no model or file destruction in the handler). Dropping the monitor stops it.
pub trait PressureMonitor {
    fn start(&mut self, on_level: Box<dyn Fn(PressureLevel) + Send + Sync>);
}

/// Wakes a parked thread from any thread (native wakeup primitive).
pub trait Wakeup: Send + Sync {
    fn wake(&self);
}

/// Menu bar / tray item. **Thread:** main only.
pub trait StatusItem {
    fn set_listening(&mut self, listening: bool);
}

/// What the OS says about Parliq opening at login (macOS `SMAppService.mainAppService`,
/// later the Windows Run key or an XDG autostart entry).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutostartState {
    /// Registered: Parliq opens at login.
    Enabled,
    /// Not registered (the default).
    Off,
    /// Registered, but the user has to allow it in the OS's login-items settings.
    RequiresApproval,
    /// The OS can't find this app (an unsigned or moved bundle).
    NotFound,
}

/// Open at login (13 §3.3.4 Settings › General). The agent owns it; Studio asks over IPC.
/// The OS keeps the state, so there is nothing to store: the user can also change it in
/// the OS's own settings. **Thread:** any (no main-thread objects).
pub trait Autostart: Send + Sync {
    fn state(&self) -> AutostartState;
    /// Registers (`true`) or unregisters (`false`) and returns the state that follows.
    fn set_enabled(&self, on: bool) -> Result<AutostartState, String>;
}

/// HUD bubble states (13 §3.1). Bubble-level: arming is outline only, listening is filled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HudPhase {
    Hidden,
    Arming,
    Listening,
    Processing,
    /// `processing` while the model is still loading: "warming model" (13 §2.1 edge states).
    /// The take's audio keeps flowing to the engine's queue.
    Warming,
    /// The outcome line (13 §2.5), never more than the evidence supports.
    Outcome {
        kind: HudOutcome,
        /// Words in the delivered or kept text.
        words: u32,
        /// Partial start coverage: the ash `✂?` glyph (03, 13 §3.1.2).
        partial: bool,
        /// Onset evidence: `◆ start may be cut` (13 marker priority: it wins the `◆` slot).
        onset: bool,
        /// Held-back cleanup edits: `◆ N kept as said` (07 §6.6, 13 §2.6 `done_held`).
        held: u8,
    },
}

/// Why a take was kept as a draft rather than pasted (13 §2.1 edge states, §2.7 step 2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DraftWhy {
    #[default]
    Generic,
    SecureField,
    FocusMoved,
    AppClosed,
}

/// What the outcome line says (06 outcomes in 13's words).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HudOutcome {
    /// `Inserted`.
    Pasted,
    /// `Unconfirmed`, dispatch only.
    Sent,
    /// `Unconfirmed` with an observed mismatch or crash-uncertain.
    SentUnverified,
    /// `Draft` / `Failed` with the text kept.
    Draft(DraftWhy),
    /// `Draft` / `Failed` with the text kept and shown in the floating editor (13 §2.7).
    DraftInEditor(DraftWhy),
    /// Editor mode: the take went to the editor's caret, nothing was posted (13 §2.8).
    InEditor,
    /// Released before the intent threshold after `listening` was shown.
    TooShort,
    /// Silence, or nothing usable.
    HeardNothing,
    /// The take could not be transcribed.
    Error,
    /// Esc during the take (13 §2.5), without a recoverable spool (no History).
    Cancelled,
    /// Esc during the take, recoverable with ⌃⌥Z for 60 s (13 §2.5, M6b).
    CancelledRecoverable,
}

/// The current input level, published by audio ingress as f32 dBFS bits and read
/// by the HUD's meter tick. Lock-free; writing never wakes the UI.
#[derive(Debug, Default)]
pub struct MeterLevel(std::sync::atomic::AtomicU32);

impl MeterLevel {
    pub fn publish(&self, dbfs: f32) {
        self.0
            .store(dbfs.to_bits(), std::sync::atomic::Ordering::Relaxed);
    }
    pub fn load(&self) -> f32 {
        f32::from_bits(self.0.load(std::sync::atomic::Ordering::Relaxed))
    }
}

/// The HUD surface. Fed from any thread through owned messages; presents nothing
/// while hidden. Rune overlay by default, AppKit fallback only if S-UI2 trips.
pub trait HudSurface: Send + Sync {
    /// Changes the bubble state. `generation` is the take's gesture generation, so a
    /// stale `listening` never flips a newer take (02 acceptance 1).
    fn set_phase(&self, phase: HudPhase, generation: u64);
    /// Where ingress publishes the meter level.
    fn meter(&self) -> std::sync::Arc<MeterLevel>;
    /// When the first frame showing `listening` for `generation` was drawn, if it
    /// has been: the source of `ready_cue_us`.
    fn listening_presented(&self, generation: u64) -> Option<std::time::Instant>;
    /// Onset evidence during the take (03): an ember `◆` replaces the ready dot and the
    /// status reads `start may be cut` for 2 s (13 §2 edge states).
    fn onset_warning(&self, _generation: u64) {}
    /// Realtime text while `listening` (13 §2.9, display only): the bubble grows to two lines
    /// of stable (paper) and tentative (ash) preview. `None` clears it. Renderers apply at
    /// most one update per `motion::RT_MIN_INTERVAL_MS`.
    fn preview(&self, _preview: Option<crate::Preview>) {}
    /// 13 §2.9 step 4: the take's final text, shown in place of the live preview for the
    /// 600 ms beat before the outcome line when it differs from what was on screen. Never
    /// rate-limited (it's the last update), drawn without the live caret. Display only.
    fn final_text(&self, preview: crate::Preview) {
        self.preview(Some(preview));
    }
    /// Whether this bubble draws realtime text at all. Only then is there live text the
    /// final text can differ from, so only then does the beat run.
    fn shows_preview(&self) -> bool {
        false
    }
}

/// What the transport verified about an accepted peer (02b: the current UID).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerCredentials {
    pub uid: u32,
    pub pid: Option<i32>,
}

/// One authenticated connection: a byte stream `parliq-ipc` frames.
pub trait IpcConn: std::io::Read + std::io::Write + Send + 'static {
    /// A second handle on the same connection, so one thread reads while another writes.
    fn try_clone_conn(&self) -> std::io::Result<Self>
    where
        Self: Sized;
    /// Closes both directions; a blocked reader on another handle returns.
    fn shutdown(&self);
    /// Bounds a blocking read (the 02b handshake timeout); `None` = no bound.
    fn set_read_timeout(&self, timeout: Option<std::time::Duration>) -> std::io::Result<()>;
    /// Bounds a blocking write, so a client that stops reading is disconnected (02b).
    fn set_write_timeout(&self, timeout: Option<std::time::Duration>) -> std::io::Result<()>;
}

/// Authenticated local IPC endpoint (02b §Studio IPC): a Unix socket checked with
/// `getpeereid` (macOS) or `SO_PEERCRED` (M8), a named pipe with a token check (M7).
/// `parliq-ipc` is the codec over the connections this yields.
/// **Thread:** `accept` blocks; call it on the agent's IPC thread, never main.
pub trait IpcTransport: Send {
    type Conn: IpcConn;
    /// The next connection whose peer passed the credential check. A refused peer is
    /// closed and logged by the transport and never returned.
    fn accept(&mut self) -> std::io::Result<(Self::Conn, PeerCredentials)>;
}

/// Freezes and thaws an owned child process: the Labs worker when a pause misses its
/// grace (02b §Worker protocol, ADR "bench freeze"). macOS and Linux (M8) send `SIGSTOP`
/// and `SIGCONT`; Windows (M7) can use `NtSuspendProcess` / `NtResumeProcess`.
///
/// The caller passes only the PID of its own child that it has not yet reaped, and calls
/// under the same lock that guards the reap, so the PID can't have been reused. Both calls
/// are one non-blocking system call: no allocation, lock or I/O.
/// **Thread:** any.
pub trait ProcessSuspend: Send + Sync {
    fn suspend(&self, pid: u32) -> std::io::Result<()>;
    fn resume(&self, pid: u32) -> std::io::Result<()>;
    /// Configures a child before it is spawned so that, suspended, it can't outlive the
    /// parent: on Unix its own process group, which the kernel hangs up and continues
    /// (`SIGHUP` + `SIGCONT`) once the parent dies and the group is orphaned. A stopped
    /// child in the parent's group would stay stopped, holding its memory, forever.
    fn isolate_child(&self, _cmd: &mut std::process::Command) {}
}
