//! Outcomes, receipts and the attempt reducer (06 · Clipboard transaction,
//! Verification and outcome).
//!
//! ```text
//! BaselineReady → SlotConsumed → Stage → Posted → Observe → RestoreOrYield → Receipt
//!                     │               └→ stage fault → RestoreOrYield → Failed
//!                     └→ validation fault → Draft
//! ```
//!
//! The reducer is pure: the platform owner feeds it the steps it took, in order, and
//! it refuses any sequence that could paste twice or turn an `Unconfirmed` post into
//! a draft.

pub use parliq_core::{ClipboardDisposition, DeliveryEvidence, DeliveryOutcome, PasteRoute};
use parliq_core::{DeliveryAttemptId, GestureId};
use serde::{Deserialize, Serialize};
use std::ops::Range;

/// Why an attempt kept a draft or failed. Persisted with the attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryReason {
    // Validation faults → Draft.
    SecureField,
    SecureInput,
    TargetChanged,
    TargetGone,
    FocusChanged,
    NoBaseline,
    BaselineSaturated,
    ClipboardChanged,
    ModifiersHeld,
    LayoutUnavailable,
    PostNotPermitted,
    DeadlineElapsed,
    EditorRequested,
    Interrupted,
    /// Main did not run the dispatch step in time; the slot was abandoned unposted.
    MainUnavailable,
    // Stage or dispatch-precondition faults → Failed (+ Draft when text is kept).
    ClearLost,
    WriteFailed,
    MarkerMismatch,
    EventUnavailable,
}

/// Monotonic milestones of one attempt, in µs from the attempt's start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptTimes {
    pub slot_us: Option<u64>,
    pub staged_us: Option<u64>,
    pub posted_us: Option<u64>,
    pub observed_us: Option<u64>,
    pub clipboard_us: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryReceipt {
    pub attempt: DeliveryAttemptId,
    pub gesture: GestureId,
    pub outcome: DeliveryOutcome,
    pub evidence: DeliveryEvidence,
    pub clipboard: ClipboardDisposition,
    /// The route actually used; `None` when nothing was dispatched.
    pub route: Option<PasteRoute>,
    pub reason: Option<DeliveryReason>,
    /// The text is retained as a draft (Draft, or Failed recovered to Draft).
    pub draft: bool,
    pub times: AttemptTimes,
}

/// One step the platform owner took, fed to [`Attempt::apply`] in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// A pre-post check failed. Before staging this settles at once; after staging
    /// the clipboard still has to settle.
    ValidationFault(DeliveryReason),
    /// The one-shot attempt grant was consumed.
    SlotConsumed,
    Staged,
    /// Staging or a dispatch precondition failed before any post call.
    Fault(DeliveryReason),
    /// Marked before the first native post call: from here a post may have happened.
    PostStarted(PasteRoute),
    Observed(DeliveryEvidence),
    ClipboardSettled(ClipboardDisposition),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Preparing,
    SlotConsumed,
    Staged,
    /// Staged, then a validation fault or fault: waiting for the clipboard to settle.
    Unwinding,
    Posted,
    Done,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("delivery step {step:?} is not allowed in phase {phase}")]
pub struct TransitionError {
    pub phase: &'static str,
    pub step: Step,
}

/// The attempt reducer. Feed it [`Step`]s; [`Attempt::receipt`] returns the receipt
/// once the attempt has settled.
#[derive(Clone, Debug)]
pub struct Attempt {
    id: DeliveryAttemptId,
    gesture: GestureId,
    text_available: bool,
    phase: Phase,
    route: Option<PasteRoute>,
    reason: Option<DeliveryReason>,
    /// Draft (validation fault) vs Failed (fault), for pre-post endings.
    failed: bool,
    evidence: Option<DeliveryEvidence>,
    clipboard: Option<ClipboardDisposition>,
    pub times: AttemptTimes,
}

impl Attempt {
    pub fn new(id: DeliveryAttemptId, gesture: GestureId, text_available: bool) -> Self {
        Self {
            id,
            gesture,
            text_available,
            phase: Phase::Preparing,
            route: None,
            reason: None,
            failed: false,
            evidence: None,
            clipboard: None,
            times: AttemptTimes::default(),
        }
    }

    pub fn id(&self) -> DeliveryAttemptId {
        self.id
    }

    pub fn gesture(&self) -> GestureId {
        self.gesture
    }

    /// Whether a post call may have started (recovery must treat it as possible-post).
    pub fn possible_post(&self) -> bool {
        self.route.is_some()
    }

    pub fn apply(&mut self, step: Step) -> Result<(), TransitionError> {
        use Phase as P;
        use Step as S;
        let next = match (self.phase, step) {
            (P::Preparing | P::SlotConsumed, S::ValidationFault(r)) => {
                self.reason = Some(r);
                self.clipboard = Some(ClipboardDisposition::Unchanged);
                P::Done
            }
            (P::Preparing, S::SlotConsumed) => P::SlotConsumed,
            (P::SlotConsumed, S::Staged) => P::Staged,
            (P::SlotConsumed | P::Staged, S::Fault(r)) => {
                // The owner reports the board's fate next: Unchanged if it never
                // cleared, otherwise restored or superseded.
                self.reason = Some(r);
                self.failed = true;
                P::Unwinding
            }
            (P::Staged, S::ValidationFault(r)) => {
                self.reason = Some(r);
                P::Unwinding
            }
            (P::Staged, S::PostStarted(route)) => {
                self.route = Some(route);
                P::Posted
            }
            (P::Unwinding, S::ClipboardSettled(d)) => {
                self.clipboard = Some(d);
                P::Done
            }
            (P::Posted, S::Observed(e))
                if self.evidence.is_none()
                    && !matches!(
                        e,
                        DeliveryEvidence::NotDispatched | DeliveryEvidence::CrashUncertain
                    ) =>
            {
                self.evidence = Some(e);
                self.settle_posted()
            }
            (P::Posted, S::ClipboardSettled(d)) if self.clipboard.is_none() => {
                self.clipboard = Some(d);
                self.settle_posted()
            }
            (phase, step) => {
                return Err(TransitionError {
                    phase: phase_name(phase),
                    step,
                });
            }
        };
        self.phase = next;
        Ok(())
    }

    fn settle_posted(&self) -> Phase {
        if self.evidence.is_some() && self.clipboard.is_some() {
            Phase::Done
        } else {
            Phase::Posted
        }
    }

    /// The receipt, once the attempt has settled.
    pub fn receipt(&self) -> Option<DeliveryReceipt> {
        if self.phase != Phase::Done {
            return None;
        }
        let clipboard = self.clipboard.unwrap_or(ClipboardDisposition::Unchanged);
        let (outcome, evidence, draft) = match (self.route, self.evidence) {
            (Some(_), Some(e)) => {
                let outcome = match e {
                    DeliveryEvidence::ExactText | DeliveryEvidence::CaretAndSelection => {
                        DeliveryOutcome::Inserted
                    }
                    _ => DeliveryOutcome::Unconfirmed,
                };
                // Unconfirmed is never converted to a draft (AGENTS.md · Delivery safety).
                (outcome, e, false)
            }
            _ if self.failed => (
                DeliveryOutcome::Failed,
                DeliveryEvidence::NotDispatched,
                self.text_available,
            ),
            _ => (
                DeliveryOutcome::Draft,
                DeliveryEvidence::NotDispatched,
                self.text_available,
            ),
        };
        Some(DeliveryReceipt {
            attempt: self.id,
            gesture: self.gesture,
            outcome,
            evidence,
            clipboard,
            route: self.route,
            reason: self.reason,
            draft,
            times: self.times,
        })
    }
}

fn phase_name(p: Phase) -> &'static str {
    match p {
        Phase::Preparing => "preparing",
        Phase::SlotConsumed => "slot_consumed",
        Phase::Staged => "staged",
        Phase::Unwinding => "unwinding",
        Phase::Posted => "posted",
        Phase::Done => "done",
    }
}

/// The receipt for an unfinished attempt found at restart (06 · Verification):
/// a marked possible post is `Unconfirmed`/`CrashUncertain`, never re-posted and
/// never a draft; a known no-post recovers to a draft.
pub fn recovered_receipt(
    attempt: DeliveryAttemptId,
    gesture: GestureId,
    possible_post: bool,
    text_available: bool,
) -> DeliveryReceipt {
    let (outcome, evidence, draft) = if possible_post {
        (
            DeliveryOutcome::Unconfirmed,
            DeliveryEvidence::CrashUncertain,
            false,
        )
    } else {
        (
            DeliveryOutcome::Draft,
            DeliveryEvidence::NotDispatched,
            text_available,
        )
    };
    DeliveryReceipt {
        attempt,
        gesture,
        outcome,
        evidence,
        clipboard: ClipboardDisposition::Unchanged,
        route: None,
        reason: Some(DeliveryReason::Interrupted),
        draft,
        times: AttemptTimes::default(),
    }
}

/// One bounded post-dispatch read of the target (06 · Verification and outcome).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observation {
    /// The focused element is still the one prepared before dispatch.
    pub same_element: bool,
    /// The selection after the post, in UTF-16 code units, if readable.
    pub selection: Option<Range<u64>>,
    /// The text at `[start, start + payload_utf16)` after the post, if readable.
    pub inserted: Option<String>,
}

/// What one observation proves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Inserted, with this evidence.
    Confirmed(DeliveryEvidence),
    /// The focus moved: no later read can confirm.
    Lost,
    /// Keep polling until the observation deadline.
    Pending,
}

/// The caret a same-field paste over `pre` must leave: collapsed after the payload.
pub fn expected_caret(pre: &Range<u64>, payload: &str) -> u64 {
    pre.start + payload.encode_utf16().count() as u64
}

/// Judges one observation against the pre-dispatch selection. Only a same-field
/// observation may confirm. Text alone never confirms (identical text may already
/// follow the caret); text plus the expected collapsed caret is exact, the caret
/// transition alone is weaker.
pub fn judge(pre: Option<&Range<u64>>, payload: &str, obs: &Observation) -> Verdict {
    if !obs.same_element {
        return Verdict::Lost;
    }
    let Some(pre) = pre else {
        return Verdict::Pending;
    };
    let collapsed_at = |c: u64| obs.selection.as_ref() == Some(&(c..c));
    match &obs.inserted {
        // The caret must sit right after the text that actually landed, so a field that
        // stores the composed (NFC) form of the same text still proves the insertion.
        Some(text)
            if same_text(text, payload)
                && collapsed_at(pre.start + text.encode_utf16().count() as u64) =>
        {
            Verdict::Confirmed(DeliveryEvidence::ExactText)
        }
        None if collapsed_at(expected_caret(pre, payload)) => {
            Verdict::Confirmed(DeliveryEvidence::CaretAndSelection)
        }
        _ => Verdict::Pending,
    }
}

/// Byte-exact, or canonically equivalent (Unicode NFC): some fields (WebKit) compose
/// combining marks on insertion. The same characters either way; never a looser match.
pub fn same_text(observed: &str, payload: &str) -> bool {
    use unicode_normalization::UnicodeNormalization;
    observed == payload || observed.nfc().eq(payload.nfc())
}

/// Evidence when the observation deadline passes without confirmation: a read that
/// contradicts the paste is `ObservedMismatch`; no usable read is `DispatchOnly`.
pub fn unconfirmed_evidence(
    pre: Option<&Range<u64>>,
    payload: &str,
    last: Option<&Observation>,
) -> DeliveryEvidence {
    let (Some(pre), Some(obs)) = (pre, last) else {
        return DeliveryEvidence::DispatchOnly;
    };
    let caret = match obs.inserted.as_deref() {
        Some(t) if same_text(t, payload) => pre.start + t.encode_utf16().count() as u64,
        _ => expected_caret(pre, payload),
    };
    let contradicts = !obs.same_element
        || obs
            .inserted
            .as_deref()
            .is_some_and(|t| !same_text(t, payload))
        || obs.selection.as_ref().is_some_and(|s| *s != (caret..caret));
    if contradicts {
        DeliveryEvidence::ObservedMismatch
    } else {
        DeliveryEvidence::DispatchOnly
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ClipboardDisposition as C;
    use DeliveryEvidence as E;
    use DeliveryOutcome as O;
    use DeliveryReason as R;
    use Step as S;

    fn run(steps: &[Step], text: bool) -> Result<Option<DeliveryReceipt>, TransitionError> {
        let mut a = Attempt::new(DeliveryAttemptId::new(), GestureId(1), text);
        for s in steps {
            a.apply(*s)?;
        }
        Ok(a.receipt())
    }

    // Protects 06's transaction diagram and outcome table (M1 exit: outcomes
    // Inserted/Unconfirmed/Failed/Draft; AGENTS.md · Delivery safety).
    #[test]
    fn transaction_paths() {
        let posted = [
            S::SlotConsumed,
            S::Staged,
            S::PostStarted(PasteRoute::ToPid),
        ];
        let with = |tail: &[Step]| -> Vec<Step> { posted.iter().chain(tail).copied().collect() };
        type Case = (&'static str, Vec<Step>, (O, E, C, bool));
        let cases: Vec<Case> = vec![
            (
                "exact text, restored",
                with(&[S::Observed(E::ExactText), S::ClipboardSettled(C::Restored)]),
                (O::Inserted, E::ExactText, C::Restored, false),
            ),
            (
                "caret only, restore first then observe",
                with(&[
                    S::ClipboardSettled(C::Restored),
                    S::Observed(E::CaretAndSelection),
                ]),
                (O::Inserted, E::CaretAndSelection, C::Restored, false),
            ),
            (
                "opaque target: dispatch only, user copied since",
                with(&[
                    S::Observed(E::DispatchOnly),
                    S::ClipboardSettled(C::Superseded),
                ]),
                (O::Unconfirmed, E::DispatchOnly, C::Superseded, false),
            ),
            (
                "mismatch stays unconfirmed, never a draft",
                with(&[
                    S::Observed(E::ObservedMismatch),
                    S::ClipboardSettled(C::Restored),
                ]),
                (O::Unconfirmed, E::ObservedMismatch, C::Restored, false),
            ),
            (
                "restore failure after dispatch does not change the outcome",
                with(&[
                    S::Observed(E::ExactText),
                    S::ClipboardSettled(C::RestoreFailed),
                ]),
                (O::Inserted, E::ExactText, C::RestoreFailed, false),
            ),
            (
                "validation fault before the slot → draft, board untouched",
                vec![S::ValidationFault(R::SecureField)],
                (O::Draft, E::NotDispatched, C::Unchanged, true),
            ),
            (
                "validation fault after the slot, before staging → draft",
                vec![S::SlotConsumed, S::ValidationFault(R::ClipboardChanged)],
                (O::Draft, E::NotDispatched, C::Unchanged, true),
            ),
            (
                "final check fails after staging → draft once the board is restored",
                vec![
                    S::SlotConsumed,
                    S::Staged,
                    S::ValidationFault(R::ModifiersHeld),
                    S::ClipboardSettled(C::Restored),
                ],
                (O::Draft, E::NotDispatched, C::Restored, true),
            ),
            (
                "stage fault → failed, recovered to draft",
                vec![
                    S::SlotConsumed,
                    S::Staged,
                    S::Fault(R::MarkerMismatch),
                    S::ClipboardSettled(C::Superseded),
                ],
                (O::Failed, E::NotDispatched, C::Superseded, true),
            ),
            (
                "clear lost before writing → failed, the newer board wins",
                vec![
                    S::SlotConsumed,
                    S::Fault(R::ClearLost),
                    S::ClipboardSettled(C::Superseded),
                ],
                (O::Failed, E::NotDispatched, C::Superseded, true),
            ),
        ];
        for (name, steps, (o, e, c, draft)) in cases {
            let r = run(&steps, true)
                .unwrap_or_else(|err| panic!("{name}: {err}"))
                .unwrap_or_else(|| panic!("{name}: not settled"));
            assert_eq!(
                (r.outcome, r.evidence, r.clipboard, r.draft),
                (o, e, c, draft),
                "{name}"
            );
            assert_eq!(
                r.route.is_some(),
                o == O::Inserted || o == O::Unconfirmed,
                "{name}"
            );
        }
    }

    // Protects AGENTS.md · Delivery safety: never paste twice; a possible post never
    // reopens or becomes a draft; nothing settles before its clipboard does.
    #[test]
    fn refused_sequences() {
        let posted = [
            S::SlotConsumed,
            S::Staged,
            S::PostStarted(PasteRoute::ToPid),
        ];
        let cases: &[(&str, &[Step], Step)] = &[
            ("second post", &posted, S::PostStarted(PasteRoute::ToPid)),
            (
                "post without staging",
                &[S::SlotConsumed],
                S::PostStarted(PasteRoute::ToPid),
            ),
            (
                "post without the slot",
                &[],
                S::PostStarted(PasteRoute::ToPid),
            ),
            (
                "draft after a post",
                &posted,
                S::ValidationFault(R::FocusChanged),
            ),
            ("fault after a post", &posted, S::Fault(R::WriteFailed)),
            ("second slot", &[S::SlotConsumed], S::SlotConsumed),
            (
                "not-dispatched evidence after a post",
                &posted,
                S::Observed(E::NotDispatched),
            ),
            (
                "second observation",
                &[
                    S::SlotConsumed,
                    S::Staged,
                    S::PostStarted(PasteRoute::ToPid),
                    S::Observed(E::DispatchOnly),
                ],
                S::Observed(E::ExactText),
            ),
            (
                "post after a draft",
                &[S::ValidationFault(R::SecureInput)],
                S::PostStarted(PasteRoute::ToPid),
            ),
        ];
        for (name, prefix, bad) in cases {
            let mut a = Attempt::new(DeliveryAttemptId::new(), GestureId(1), true);
            for s in *prefix {
                a.apply(*s).unwrap_or_else(|e| panic!("{name}: prefix {e}"));
            }
            assert!(a.apply(*bad).is_err(), "{name}: accepted {bad:?}");
        }
        // Staged-and-posted but the clipboard has not settled: no receipt yet.
        let r = run(
            &[
                S::SlotConsumed,
                S::Staged,
                S::PostStarted(PasteRoute::ToPid),
                S::Observed(E::ExactText),
            ],
            true,
        );
        assert_eq!(r, Ok(None));
        let r = run(
            &[S::SlotConsumed, S::Staged, S::Fault(R::WriteFailed)],
            true,
        );
        assert_eq!(r, Ok(None));
    }

    // Protects 06 · Verification: restart with a possible post is CrashUncertain and
    // never a draft; a known no-post recovers to a draft.
    #[test]
    fn restart_recovery() {
        let id = DeliveryAttemptId::new();
        let r = recovered_receipt(id, GestureId(3), true, true);
        assert_eq!(
            (r.outcome, r.evidence, r.draft),
            (O::Unconfirmed, E::CrashUncertain, false)
        );
        let r = recovered_receipt(id, GestureId(3), false, true);
        assert_eq!(
            (r.outcome, r.evidence, r.draft),
            (O::Draft, E::NotDispatched, true)
        );
    }

    // Protects 06 · Verification and acceptance 3 (surrogate pairs, combining marks,
    // existing identical text, same-field-only confirmation).
    #[test]
    fn observation_verdicts() {
        let obs = |same, sel: Option<Range<u64>>, text: Option<&str>| Observation {
            same_element: same,
            selection: sel,
            inserted: text.map(str::to_string),
        };
        let pre = 4..4;
        type Case = (
            &'static str,
            Option<Range<u64>>,
            &'static str,
            Observation,
            Verdict,
            E,
        );
        let cases: &[Case] = &[
            (
                "exact ascii",
                Some(pre.clone()),
                "hello",
                obs(true, Some(9..9), Some("hello")),
                Verdict::Confirmed(E::ExactText),
                E::DispatchOnly,
            ),
            // 😀 is two UTF-16 units; é as e + U+0301 is two.
            (
                "surrogate pair",
                Some(pre.clone()),
                "a😀",
                obs(true, Some(7..7), Some("a😀")),
                Verdict::Confirmed(E::ExactText),
                E::DispatchOnly,
            ),
            (
                "combining mark",
                Some(pre.clone()),
                "e\u{301}",
                obs(true, Some(6..6), Some("e\u{301}")),
                Verdict::Confirmed(E::ExactText),
                E::DispatchOnly,
            ),
            (
                "selection replaced",
                Some(2..8),
                "ok",
                obs(true, Some(4..4), Some("ok")),
                Verdict::Confirmed(E::ExactText),
                E::DispatchOnly,
            ),
            (
                "caret only",
                Some(pre.clone()),
                "hello",
                obs(true, Some(9..9), None),
                Verdict::Confirmed(E::CaretAndSelection),
                E::DispatchOnly,
            ),
            (
                "identical text already there, caret unmoved",
                Some(pre.clone()),
                "hello",
                obs(true, Some(4..4), Some("hello")),
                Verdict::Pending,
                E::ObservedMismatch,
            ),
            (
                "text matches, caret unreadable",
                Some(pre.clone()),
                "hello",
                obs(true, None, Some("hello")),
                Verdict::Pending,
                E::DispatchOnly,
            ),
            (
                "different text",
                Some(pre.clone()),
                "hello",
                obs(true, Some(9..9), Some("help!")),
                Verdict::Pending,
                E::ObservedMismatch,
            ),
            (
                "focus moved",
                Some(pre.clone()),
                "hello",
                obs(false, Some(9..9), Some("hello")),
                Verdict::Lost,
                E::ObservedMismatch,
            ),
            (
                "no pre-dispatch selection",
                None,
                "hello",
                obs(true, Some(9..9), Some("hello")),
                Verdict::Pending,
                E::DispatchOnly,
            ),
            (
                "nothing readable",
                Some(pre.clone()),
                "hello",
                obs(true, None, None),
                Verdict::Pending,
                E::DispatchOnly,
            ),
            // S10 (ADR-048): Safari stores the composed form of a decomposed accent.
            (
                "canonically equal text with the caret after it",
                Some(pre.clone()),
                "cafe\u{301}",
                obs(true, Some(8..8), Some("caf\u{e9}")),
                Verdict::Confirmed(E::ExactText),
                E::DispatchOnly,
            ),
            (
                "canonically equal text but caret at the payload's length",
                Some(pre.clone()),
                "cafe\u{301}",
                obs(true, Some(9..9), Some("caf\u{e9}")),
                Verdict::Pending,
                E::ObservedMismatch,
            ),
        ];
        for (name, pre, payload, o, verdict, at_deadline) in cases {
            assert_eq!(judge(pre.as_ref(), payload, o), *verdict, "{name}");
            if *verdict == Verdict::Pending || *verdict == Verdict::Lost {
                assert_eq!(
                    unconfirmed_evidence(pre.as_ref(), payload, Some(o)),
                    *at_deadline,
                    "{name}"
                );
            }
        }
        assert_eq!(unconfirmed_evidence(Some(&pre), "x", None), E::DispatchOnly);
    }
}
