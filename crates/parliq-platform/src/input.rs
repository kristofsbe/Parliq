//! Hotkey boundary (06 · Hotkey).

/// Which physical edge the hotkey source observed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Down,
    Up,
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
pub trait EdgeMailbox: Send {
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
    fn stop(&mut self);
}
