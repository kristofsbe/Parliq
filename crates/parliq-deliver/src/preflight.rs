//! Pre-dispatch validation (06 · Plan preparation steps 3–5): the facts the platform
//! owner gathered at its final boundary, checked in one fixed order, and the
//! physical-modifier grace.

use crate::outcome::DeliveryReason;
use std::time::Duration;

/// Grace for the talk key or other held modifiers to clear before posting
/// (06: initial 60 ms, event-driven), then draft.
pub const MODIFIER_GRACE: Duration = Duration::from_millis(60);

/// The prepared field compared with the field focused now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusCheck {
    Same,
    Changed,
    /// No field-level evidence (AX-opaque target): app-level identity only.
    Opaque,
}

/// The clipboard baseline at the final boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BaselineCheck {
    /// A safe snapshot at `generation`.
    Ready { generation: i64 },
    /// No reader could start: a stalled read is outstanding.
    Saturated,
    /// Missed its deadline, or the board was unsnapshotable (promised, oversized,
    /// count-racy).
    Missing,
}

/// Facts at the final pre-post boundary. Every field is a fresh observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preflight {
    pub editor_requested: bool,
    pub deadline_elapsed: bool,
    /// The frozen target process still exists with the same launch identity.
    pub target_alive: bool,
    /// The frozen target is still frontmost.
    pub target_front: bool,
    pub focus: FocusCheck,
    /// The focused element is a protected (secure) text field.
    pub secure_field: bool,
    /// System-wide secure event input is on.
    pub secure_input: bool,
    pub post_permitted: bool,
    pub layout_ready: bool,
    pub baseline: BaselineCheck,
    /// The board's generation now; checked against the baseline's.
    pub clipboard_generation: i64,
    pub modifiers_held: bool,
}

/// Checks the facts in 06's order. Protected state comes first, so a secure field is
/// always reported as such; the clipboard comes after the target, so a draft caused
/// by a focus move is not misreported as a clipboard change.
pub fn validate(p: &Preflight) -> Result<(), DeliveryReason> {
    use DeliveryReason as R;
    let checks = [
        (p.editor_requested, R::EditorRequested),
        (p.secure_field, R::SecureField),
        (p.secure_input, R::SecureInput),
        (!p.target_alive, R::TargetGone),
        (!p.target_front, R::TargetChanged),
        (p.focus == FocusCheck::Changed, R::FocusChanged),
        (p.deadline_elapsed, R::DeadlineElapsed),
        (!p.post_permitted, R::PostNotPermitted),
        (!p.layout_ready, R::LayoutUnavailable),
    ];
    if let Some((_, r)) = checks.into_iter().find(|(bad, _)| *bad) {
        return Err(r);
    }
    match p.baseline {
        BaselineCheck::Saturated => return Err(R::BaselineSaturated),
        BaselineCheck::Missing => return Err(R::NoBaseline),
        BaselineCheck::Ready { generation } if generation != p.clipboard_generation => {
            return Err(R::ClipboardChanged);
        }
        BaselineCheck::Ready { .. } => {}
    }
    if p.modifiers_held {
        return Err(R::ModifiersHeld);
    }
    Ok(())
}

/// The modifier grace, polled by the owner while it waits for held keys to clear.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grace {
    Clear,
    Wait,
    /// Still held after the grace: draft.
    Expired,
}

pub fn modifier_grace(held: bool, waited: Duration) -> Grace {
    match (held, waited >= MODIFIER_GRACE) {
        (false, _) => Grace::Clear,
        (true, false) => Grace::Wait,
        (true, true) => Grace::Expired,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use DeliveryReason as R;

    fn ok() -> Preflight {
        Preflight {
            editor_requested: false,
            deadline_elapsed: false,
            target_alive: true,
            target_front: true,
            focus: FocusCheck::Same,
            secure_field: false,
            secure_input: false,
            post_permitted: true,
            layout_ready: true,
            baseline: BaselineCheck::Ready { generation: 7 },
            clipboard_generation: 7,
            modifiers_held: false,
        }
    }

    // Protects 06 steps 3–5 (validation fault → Draft) and the M1 exit "a
    // secure-field take is retrievable" (secure wins over every other fault).
    #[test]
    fn validation_order() {
        type Edit = fn(&mut Preflight);
        let cases: &[(&str, Edit, Result<(), R>)] = &[
            ("eligible", |_| {}, Ok(())),
            (
                "opaque target is eligible",
                |p| p.focus = FocusCheck::Opaque,
                Ok(()),
            ),
            (
                "secure field",
                |p| p.secure_field = true,
                Err(R::SecureField),
            ),
            (
                "secure field beats focus move and clipboard change",
                |p| {
                    p.secure_field = true;
                    p.focus = FocusCheck::Changed;
                    p.clipboard_generation = 8;
                },
                Err(R::SecureField),
            ),
            (
                "secure input",
                |p| p.secure_input = true,
                Err(R::SecureInput),
            ),
            (
                "target quit",
                |p| p.target_alive = false,
                Err(R::TargetGone),
            ),
            (
                "other app in front",
                |p| p.target_front = false,
                Err(R::TargetChanged),
            ),
            (
                "focus moved in the same app",
                |p| p.focus = FocusCheck::Changed,
                Err(R::FocusChanged),
            ),
            (
                "focus move beats clipboard change",
                |p| {
                    p.focus = FocusCheck::Changed;
                    p.clipboard_generation = 9;
                },
                Err(R::FocusChanged),
            ),
            (
                "output deadline",
                |p| p.deadline_elapsed = true,
                Err(R::DeadlineElapsed),
            ),
            (
                "posting not permitted",
                |p| p.post_permitted = false,
                Err(R::PostNotPermitted),
            ),
            (
                "no layout mapping",
                |p| p.layout_ready = false,
                Err(R::LayoutUnavailable),
            ),
            (
                "stalled reader outstanding",
                |p| p.baseline = BaselineCheck::Saturated,
                Err(R::BaselineSaturated),
            ),
            (
                "no safe snapshot",
                |p| p.baseline = BaselineCheck::Missing,
                Err(R::NoBaseline),
            ),
            (
                "board changed after the baseline",
                |p| p.clipboard_generation = 8,
                Err(R::ClipboardChanged),
            ),
            (
                "modifier still held",
                |p| p.modifiers_held = true,
                Err(R::ModifiersHeld),
            ),
            (
                "editor requested",
                |p| p.editor_requested = true,
                Err(R::EditorRequested),
            ),
        ];
        for (name, edit, want) in cases {
            let mut p = ok();
            edit(&mut p);
            assert_eq!(validate(&p), *want, "{name}");
        }
    }

    // Protects 06 step 3: at most 60 ms grace for held modifiers, then draft.
    #[test]
    fn grace() {
        let ms = Duration::from_millis;
        assert_eq!(modifier_grace(false, ms(0)), Grace::Clear);
        assert_eq!(modifier_grace(false, ms(500)), Grace::Clear);
        assert_eq!(modifier_grace(true, ms(59)), Grace::Wait);
        assert_eq!(modifier_grace(true, ms(60)), Grace::Expired);
    }
}
