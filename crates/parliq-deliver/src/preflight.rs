//! Pre-dispatch validation (06 · Plan preparation steps 3–5): the facts the platform
//! owner gathered at its final boundary, checked in one fixed order, and the
//! physical-modifier grace.

use crate::outcome::DeliveryReason;
use std::ops::Range;
use std::sync::Mutex;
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

/// Checks whether the target frozen for delivery still matches an explicit Send destination
/// (review 2026-11-28 B1: switching apps after activation must not paste into the new app).
pub fn target_bundle_matches(expected: Option<&str>, actual: Option<&str>) -> bool {
    match expected {
        Some(want) => actual == Some(want),
        None => true,
    }
}

/// Compares the prepared focus/selection with the near-dispatch AX recheck (06 step 4,
/// review 2026-11-28 B2). Moving to another element or mutating the caret/selection forces
/// `FocusCheck::Changed` → Draft.
pub fn compare_focus(
    same_element: bool,
    prepared_selection: Option<&Range<u64>>,
    current_selection: Option<&Range<u64>>,
) -> FocusCheck {
    if !same_element {
        return FocusCheck::Changed;
    }
    if let Some(prep) = prepared_selection
        && current_selection != Some(prep)
    {
        return FocusCheck::Changed;
    }
    FocusCheck::Same
}

/// Monotonic frontmost-application generation tracker (06 step 1, review 2026-11-28 B2).
///
/// Tracks the last observed frontmost PID so a delayed OS activation notification for the
/// already-frontmost target app does not falsely invalidate a plan frozen right after
/// activation, while any switch away (including A → B → A) bumps the generation.
#[derive(Debug, Default)]
pub struct FrontAppTracker {
    state: Mutex<(u64, Option<i32>)>,
}

impl FrontAppTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Called by the OS activation observer when `pid` became frontmost.
    pub fn note_activated(&self, pid: i32) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.1 != Some(pid) {
            st.0 = st.0.saturating_add(1);
            st.1 = Some(pid);
        }
    }

    /// Freezes the current generation for a target with `pid` at preparation time.
    /// Synchronizes `last_pid` if `pid` is already frontmost before its notification lands.
    pub fn freeze_for(&self, pid: i32) -> u64 {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.1 != Some(pid) {
            st.0 = st.0.saturating_add(1);
            st.1 = Some(pid);
        }
        st.0
    }

    /// Current generation at the final pre-post boundary.
    pub fn generation(&self) -> u64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).0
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

    // review 2026-11-28 B1: explicit Editor Send rejects a different frontmost bundle.
    #[test]
    fn bundle_match_guards_explicit_send() {
        assert!(target_bundle_matches(None, Some("com.apple.TextEdit")));
        assert!(target_bundle_matches(None, None));
        assert!(target_bundle_matches(
            Some("com.apple.TextEdit"),
            Some("com.apple.TextEdit")
        ));
        assert!(!target_bundle_matches(
            Some("com.apple.TextEdit"),
            Some("com.apple.Notes")
        ));
        assert!(!target_bundle_matches(Some("com.apple.TextEdit"), None));
    }

    // review 2026-11-28 B2: AX recheck detects caret/selection movement in the same element,
    // and FrontAppTracker catches A → B → A switches without tripping on delayed self-notices.
    #[test]
    fn focus_selection_and_generation_checks() {
        assert_eq!(
            compare_focus(true, Some(&(4..4)), Some(&(4..4))),
            FocusCheck::Same
        );
        assert_eq!(
            compare_focus(true, Some(&(4..4)), Some(&(9..9))),
            FocusCheck::Changed
        );
        assert_eq!(
            compare_focus(true, Some(&(4..8)), None),
            FocusCheck::Changed
        );
        assert_eq!(
            compare_focus(false, Some(&(4..4)), Some(&(4..4))),
            FocusCheck::Changed
        );
        // No prepared selection (e.g. opaque container): same element stays Same.
        assert_eq!(compare_focus(true, None, None), FocusCheck::Same);
        assert_eq!(compare_focus(true, None, Some(&(0..0))), FocusCheck::Same);

        let tracker = FrontAppTracker::new();
        let g = tracker.freeze_for(100);
        // Delayed activation notification for the already-frontmost target does not bump.
        tracker.note_activated(100);
        assert_eq!(tracker.generation(), g);
        // Switching away and back (100 → 200 → 100) advances the generation.
        tracker.note_activated(200);
        assert_ne!(tracker.generation(), g);
        tracker.note_activated(100);
        assert_ne!(tracker.generation(), g);
    }
}
