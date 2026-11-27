//! Hotkey boundary (06 · Hotkey).

/// What the hotkey source observed, reduced in constant time inside the native callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    /// The configured bare talk key went down (repeats are dropped at the source).
    TalkDown,
    TalkUp,
    /// Another key or modifier while the talk key is down: the press is a chord.
    Chord,
    /// Esc while a gesture is active (consumed by the active tap).
    Esc,
    /// The tap was disabled or invalidated, or secure input / lock took the keyboard.
    Invalidated,
    /// ⌃⌥V, consumed only while Paste Last has an eligible payload (06).
    PasteLast,
    /// ⌃⌥E: editor mode on/off (13 §4.1), always consumed when bound.
    ToggleEditor,
    /// ⌃⌥R: realtime text on/off (13 §4.1), always consumed when bound.
    ToggleRealtime,
    /// ⌃⌥Z: recover the cancelled take (13 §2.5), consumed only within 60 s of a cancel.
    RecoverCancelled,
}

/// Where an edge came from. `Harness` edges are injected (`xtask e2e`) and never
/// count as physical key timing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdgeSource {
    Physical,
    Harness,
}

/// A timestamped edge, copied out of the native callback in constant time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEdge {
    pub edge: Edge,
    pub source: EdgeSource,
    /// The original event timestamp in host-clock nanoseconds.
    pub host_ns: u64,
    /// Monotonic per-source ordinal.
    pub ordinal: u64,
}

/// Bounded, non-blocking outlet for edges. The callback offers and never waits.
pub trait EdgeMailbox: Send + Sync {
    /// Returns `false` when full; the source then signals overload.
    fn offer(&self, edge: KeyEdge) -> bool;
}

#[derive(Debug, thiserror::Error)]
pub enum HotkeyError {
    #[error("input monitoring not granted")]
    NotGranted,
    #[error("event tap could not be created: {0}")]
    TapFailed(String),
}

/// Global talk-key source (event tap on macOS).
///
/// **Thread:** `start` spawns and owns a dedicated input thread (its own run
/// loop, user-interactive QoS). The native callback only does constant-time
/// bookkeeping and `offer`s to the mailbox.
pub trait HotkeySource {
    fn start(&mut self, mailbox: Box<dyn EdgeMailbox>) -> Result<(), HotkeyError>;
    /// Tells the source whether a gesture is active, so Esc is consumed only then.
    fn set_gesture_active(&self, active: bool);
    /// Tells the source whether Paste Last has an eligible payload, so ⌃⌥V is consumed
    /// only then (otherwise it reaches the focused app).
    fn set_paste_last_eligible(&self, eligible: bool);
    /// Tells the source whether a cancelled take can be recovered, so ⌃⌥Z is consumed only
    /// within 60 s of a cancel (13 §4.1).
    fn set_recover_eligible(&self, _eligible: bool) {}
    fn stop(&mut self);
}
