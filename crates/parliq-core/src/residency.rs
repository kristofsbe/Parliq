//! Residency states and memory pressure levels (02 · Residency and failure policy,
//! 04 §7), defined once: `parliq-engine` drives them, the platform crates report pressure,
//! the HUD, status snapshots and perf traces read them.

use serde::{Deserialize, Serialize};

/// Where the daily model's weights are (04 §7.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum ResidencyState {
    /// No usable verified model.
    Unloaded = 0,
    /// A verified model on disk, no weights loaded.
    Parked = 1,
    /// Weights loading on the engine thread; commands queue behind it.
    Loading = 2,
    /// Model handles loaded, no take holds a lease.
    Warm = 3,
    /// At least one take holds a session lease.
    Active = 4,
}

impl ResidencyState {
    /// The inverse of `as u8`, for lock-free publication.
    pub fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0 => Self::Unloaded,
            1 => Self::Parked,
            2 => Self::Loading,
            3 => Self::Warm,
            4 => Self::Active,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Unloaded => "unloaded",
            Self::Parked => "parked",
            Self::Loading => "loading",
            Self::Warm => "warm",
            Self::Active => "active",
        }
    }
}

/// System memory pressure (08 · `DISPATCH_MEMORYPRESSURE_*`), coalesced to the highest
/// level present.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum PressureLevel {
    Normal = 0,
    Warn = 1,
    Critical = 2,
}

impl PressureLevel {
    pub fn from_u8(v: u8) -> Option<Self> {
        Some(match v {
            0 => Self::Normal,
            1 => Self::Warn,
            2 => Self::Critical,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Warn => "warn",
            Self::Critical => "critical",
        }
    }
}
