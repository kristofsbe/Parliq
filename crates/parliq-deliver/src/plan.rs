//! The portable delivery plan (06 · Plan preparation, context and validation).
//!
//! IDs are process-local. Native handles stay in tables owned by the platform crate;
//! the reducer only compares generations, revisions and evidence variants, and never
//! interprets [`PreparedOpId`].

use parliq_core::{GestureId, TakeId};
use serde::{Deserialize, Serialize};
use std::ops::Range;

/// Opaque key for the platform's prepared paste operation (on macOS: the layout
/// generation, Command-layer key code and event templates).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PreparedOpId(pub u64);

/// Names a clipboard snapshot and its ownership token in the platform clipboard owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ClipboardBaselineId(pub u64);

/// A generation-bound AX-worker focus identity with its owning PID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AxFocusId {
    pub generation: u64,
    pub pid: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ToplevelId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct UiaElementId(pub u64);

/// Process start identity, so PID reuse fails revalidation (macOS: launch date in
/// microseconds since the Unix epoch; Windows: process creation time).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ProcessLaunchIdentity(pub i64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryPlan {
    pub gesture: GestureId,
    /// Explicit draft/clipboard UI may have no capture.
    pub take: Option<TakeId>,
    pub output_seq: u64,
    pub plan_generation: u64,
    pub target: TargetIdentity,
    pub activity_revision: u64,
    pub validated_input_ordinal: u64,
    pub route: PasteRoute,
    pub op: PreparedOpId,
    /// `None` for clipboard-free routes (InputMethod).
    pub clipboard: Option<ClipboardBaseline>,
    pub caret: Option<CaretContext>,
    pub deadline_host_ns: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetIdentity {
    /// Bundle ID, process image path or Wayland app_id.
    pub app_id: Option<String>,
    /// Platform-specific; revalidated before any side effect.
    pub destination: DestinationIdentity,
    pub front_app_generation: u64,
    /// What this platform can prove about the target.
    pub evidence: TargetEvidence,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DestinationIdentity {
    /// macOS, Windows, X11.
    Process {
        pid: i32,
        launch_identity: ProcessLaunchIdentity,
    },
    /// No PID on Wayland.
    WaylandTextInput {
        toplevel: Option<ToplevelId>,
        text_input_serial: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetEvidence {
    MacAx {
        focus: Option<AxFocusId>,
    },
    WinUia {
        hwnd: u64,
        element: Option<UiaElementId>,
        elevated: bool,
    },
    WaylandToplevel {
        toplevel: Option<ToplevelId>,
        text_input_active: bool,
    },
    X11Window {
        window: u32,
    },
    /// Identity without field-level evidence.
    AppOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClipboardBaseline {
    pub id: ClipboardBaselineId,
    pub ownership: ClipboardOwnership,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipboardOwnership {
    MacChangeCount(i64),
    /// 0 = unavailable: never restore.
    WinSequence(u32),
    WaylandDataControl {
        serial: u64,
    },
    X11Selection {
        timestamp: u32,
    },
    /// Restore is skipped and History says so.
    Unavailable,
}

/// The route actually used, persisted in `delivery_attempts.route` (02b).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PasteRoute {
    ToPid,
    Hid,
    SendInput,
    VirtualKeyboard,
    InputMethod,
    Portal,
    /// snake_case alone would give "x_test".
    #[serde(rename = "xtest")]
    XTest,
}

/// Bounded caret context from the AX worker (06 step 2). 02 names it a core type;
/// it lives here until the coordinator needs it in `parliq-core`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaretContext {
    pub selected_utf16: Range<u64>,
    pub before: String,
    pub after: String,
    pub single_line: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects the 02b `delivery_attempts.route` wire values (06 · R2c: `xtest`).
    #[test]
    fn route_wire_names() {
        let cases = [
            (PasteRoute::ToPid, "to_pid"),
            (PasteRoute::Hid, "hid"),
            (PasteRoute::SendInput, "send_input"),
            (PasteRoute::VirtualKeyboard, "virtual_keyboard"),
            (PasteRoute::InputMethod, "input_method"),
            (PasteRoute::Portal, "portal"),
            (PasteRoute::XTest, "xtest"),
        ];
        for (route, name) in cases {
            let json = serde_json::to_string(&route).unwrap_or_default();
            assert_eq!(json, format!("\"{name}\""), "{route:?}");
        }
    }
}
