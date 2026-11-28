//! Studio › Onboarding (13 §2.10, §3.3.6): the eight-row checklist shown in place of the
//! tabs until every row is done or skipped. The last row offers "open at login" once
//! (ADR-106).
//!
//! The grants come from the agent's live probes (it is the one that asks, so TCC
//! attributes the prompts to it); Studio polls them at 1 Hz while the checklist is
//! visible. A row ticks only when its own probe passes. The model row reads the agent's
//! registry; "try it" ticks when a take commits while the checklist is up, and shows its
//! raw and final text side by side.

use crate::settings::SettingsPane;
use parliq_core::TakeId;
use parliq_ipc::{CapabilityView, GrantState, ModelAvailability, PermissionCapability};
use parliq_store::TakeDetail;
use rune::{TextEdit, Tx};
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// 13 §3.3.6: rows tick with a 120 ms inverse flash.
pub const FLASH: Duration = Duration::from_millis(120);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Row {
    Microphone,
    Accessibility,
    InputMonitoring,
    TalkKey,
    WarmMic,
    Model,
    TryIt,
    /// Open at login: offered once, at the end (ADR-106).
    Login,
}

impl Row {
    pub const ALL: [Row; 8] = [
        Row::Microphone,
        Row::Accessibility,
        Row::InputMonitoring,
        Row::TalkKey,
        Row::WarmMic,
        Row::Model,
        Row::TryIt,
        Row::Login,
    ];

    pub fn number(self) -> usize {
        Row::ALL.iter().position(|r| *r == self).unwrap_or(0) + 1
    }

    pub fn title(self) -> &'static str {
        match self {
            Row::Microphone => "microphone",
            Row::Accessibility => "accessibility",
            Row::InputMonitoring => "input monitoring",
            Row::TalkKey => "talk key",
            Row::WarmMic => "warm mic",
            Row::Model => "model",
            Row::TryIt => "try it",
            Row::Login => "open at login",
        }
    }

    /// The capability whose probe decides a permission row.
    pub fn capability(self) -> Option<PermissionCapability> {
        match self {
            Row::Microphone => Some(PermissionCapability::Microphone),
            Row::Accessibility => Some(PermissionCapability::Ax),
            Row::InputMonitoring => Some(PermissionCapability::Listen),
            _ => None,
        }
    }

    /// The short name the harness and the log use.
    pub fn slug(self) -> &'static str {
        match self {
            Row::Microphone => "mic",
            Row::Accessibility => "ax",
            Row::InputMonitoring => "listen",
            Row::TalkKey => "talk",
            Row::WarmMic => "warm",
            Row::Model => "model",
            Row::TryIt => "try",
            Row::Login => "login",
        }
    }

    #[cfg(feature = "dev-harness")]
    pub fn from_slug(s: &str) -> Option<Row> {
        Row::ALL.into_iter().find(|r| r.slug() == s)
    }
}

/// Raw and final text of the "try it" take, as stored (never animated).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TryText {
    pub raw: String,
    pub final_text: String,
    pub outcome: String,
}

pub struct Onboarding {
    pub poll_at: Option<Instant>,
    pub skipped: HashSet<Row>,
    /// The user kept the talk key (or chose another) after the conflict test.
    pub talk_ok: bool,
    /// The user chose a warm-mic option.
    pub warm_ok: bool,
    /// The user answered "open at login" (yes or not now).
    pub login_ok: bool,
    pub try_take: Option<TakeId>,
    pub try_text: Option<TryText>,
    /// Where the "try it" sentence is pasted (ordinary delivery from the agent).
    pub try_field: TextEdit,
    /// The conflict test field: type `{ [ |` the way you normally do.
    pub conflict_field: TextEdit,
    /// Rows seen done, for the log and the flash.
    ticked: HashSet<Row>,
    pub flash: Option<(Row, Instant)>,
    /// The "try it" field took focus once the rows above it were settled.
    focused_try: bool,
    /// The element last scrolled into view: the current step's row, or an open repair
    /// confirmation.
    revealed: Option<(String, bool)>,
}

impl Default for Onboarding {
    fn default() -> Self {
        Self {
            poll_at: None,
            skipped: HashSet::new(),
            talk_ok: false,
            warm_ok: false,
            login_ok: false,
            try_take: None,
            try_text: None,
            try_field: TextEdit::new(""),
            conflict_field: TextEdit::new(""),
            ticked: HashSet::new(),
            flash: None,
            focused_try: false,
            revealed: None,
        }
    }
}

/// A permission row's capability view, if the agent has answered.
pub fn cap(pane: &SettingsPane, c: PermissionCapability) -> Option<&CapabilityView> {
    pane.permissions.as_ref().and_then(|p| p.get(c))
}

impl Onboarding {
    pub fn done(&self, row: Row, pane: &SettingsPane) -> bool {
        match row {
            Row::Microphone | Row::Accessibility => row
                .capability()
                .and_then(|c| cap(pane, c))
                .is_some_and(CapabilityView::ok),
            // 13 §2.10 step 3: a working tap without the grant reads "not needed".
            Row::InputMonitoring => {
                cap(pane, PermissionCapability::Listen).is_some_and(CapabilityView::ok)
                    || (cap(pane, PermissionCapability::ActiveTap).is_some_and(|t| t.ok())
                        && cap(pane, PermissionCapability::Listen)
                            .is_some_and(|l| l.grant != GrantState::NotAsked))
            }
            Row::TalkKey => self.talk_ok,
            Row::WarmMic => self.warm_ok,
            Row::Model => pane
                .models
                .iter()
                .any(|m| m.daily && matches!(m.availability, ModelAvailability::Ready { .. })),
            // screen review 2026-11-28 #3: "try it" ticks only once its transcript has
            // actually landed, not while the take is still capturing or finishing.
            Row::TryIt => self
                .try_text
                .as_ref()
                .is_some_and(|t| !t.final_text.is_empty()),
            // Already on (an earlier setup, or System Settings) needs no answer.
            Row::Login => self.login_ok || pane.login == Some(parliq_ipc::LoginItemState::Enabled),
        }
    }

    pub fn settled(&self, row: Row, pane: &SettingsPane) -> bool {
        self.done(row, pane) || self.skipped.contains(&row)
    }

    /// `step N of 8`: the first row still open (8 when all are settled).
    pub fn step(&self, pane: &SettingsPane) -> usize {
        Row::ALL
            .iter()
            .position(|r| !self.settled(*r, pane))
            .map_or(Row::ALL.len() + 1, |i| i + 1)
    }

    pub fn complete(&self, pane: &SettingsPane) -> bool {
        self.step(pane) > Row::ALL.len()
    }

    /// The microphone row's live meter (13 §2.10 step 1) runs from the grant until the
    /// checklist reaches "try it", whose take then runs exactly as any other (ADR-103).
    pub fn meter_wanted(&self, pane: &SettingsPane) -> bool {
        cap(pane, PermissionCapability::Microphone).is_some_and(CapabilityView::ok)
            && self.step(pane) < Row::TryIt.number()
    }

    /// What the list keeps in view: an open repair confirmation, else the current step, and
    /// once every row is settled the last row so row 08 sits cleanly above the scroll fade
    /// (screen review 2026-11-28 #13).
    fn in_view(&self, pane: &SettingsPane) -> Option<(String, bool)> {
        match pane.confirm_repair {
            Some(c) => Some((format!("repair-confirm-{c:?}"), false)),
            None => match Row::ALL.get(self.step(pane).wrapping_sub(1)) {
                Some(r) => Some((format!("onb-{}", r.slug()), false)),
                None => Some(("onb-login".to_owned(), true)),
            },
        }
    }

    /// Logs rows as they turn done and starts their flash. True when the view changed.
    pub fn tick(&mut self, pane: &SettingsPane, tx: &mut Tx) -> bool {
        let mut changed = false;
        for row in Row::ALL {
            if self.done(row, pane) && self.ticked.insert(row) {
                tracing::info!(
                    row = row.slug(),
                    step = self.step(pane),
                    "onboarding row done"
                );
                self.flash = Some((row, Instant::now()));
                tx.wake_after(FLASH);
                changed = true;
            }
        }
        // The sentence is pasted into the "try it" field: focus it when it's next.
        if !self.focused_try && self.step(pane) == Row::TryIt.number() {
            self.focused_try = true;
            tx.focus("onb-try", true);
            changed = true;
        }
        // 13 §3.3.6: the list scrolls (the footer stays put); keep the current step, or
        // the repair being confirmed, on screen as it changes.
        let want = self.in_view(pane);
        if want != self.revealed {
            if let Some((key, _)) = &want {
                tx.scroll_into_view_in("onboarding", key.clone());
            }
            self.revealed = want;
            changed = true;
        }
        if let Some((_, at)) = self.flash
            && at.elapsed() >= FLASH
        {
            self.flash = None;
            changed = true;
        }
        changed
    }

    pub fn flashing(&self, row: Row) -> bool {
        self.flash
            .is_some_and(|(r, at)| r == row && at.elapsed() < FLASH)
    }

    /// The first take committed while the checklist is visible is the "try it" take.
    /// True when Studio should (re-)read it: it commits again as its text settles.
    pub fn take_committed(&mut self, take: TakeId) -> bool {
        match self.try_take {
            Some(t) => t == take,
            None => {
                tracing::info!(%take, "onboarding: first take");
                self.try_take = Some(take);
                true
            }
        }
    }

    pub fn try_detail(&mut self, d: Box<TakeDetail>) {
        if Some(d.summary.take) != self.try_take {
            return;
        }
        let latest = d.latest();
        let text = TryText {
            raw: latest.map(|v| v.raw_text.clone()).unwrap_or_default(),
            final_text: latest
                .map(|v| v.final_text().to_owned())
                .unwrap_or_default(),
            outcome: crate::present::outcome_line(&d),
        };
        // Counts only: dictated text never goes to the log.
        tracing::info!(
            words = text.final_text.split_whitespace().count(),
            outcome = %text.outcome,
            "onboarding: try it shown"
        );
        self.try_text = Some(text);
    }
}

/// What a grant state reads as in a row (13 §3.3.6: `granted`, `needed`).
pub fn grant_word(v: Option<&CapabilityView>) -> &'static str {
    match v.map(|v| v.grant) {
        None => "checking…",
        Some(GrantState::Granted) if v.is_some_and(|v| v.working == Some(false)) => "not working",
        Some(GrantState::Granted) => "granted",
        Some(GrantState::NotAsked) => "needed",
        Some(GrantState::Denied) => "denied",
        Some(GrantState::Restricted) => "restricted",
        Some(GrantState::Unknown) => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // screen review 2026-11-28 #3 & #13: Row::TryIt stays undone until final_text lands,
    // and completing the checklist keeps row 08 (onb-login) scrolled into view.
    #[test]
    fn try_it_waits_for_final_text_and_complete_reveals_login() {
        let mut o = Onboarding::default();
        let pane = SettingsPane::default();
        let take = TakeId::new();
        assert!(o.take_committed(take));
        assert!(!o.done(Row::TryIt, &pane));
        o.try_text = Some(TryText {
            raw: String::new(),
            final_text: String::new(),
            outcome: "pending".into(),
        });
        assert!(!o.done(Row::TryIt, &pane));
        o.try_text = Some(TryText {
            raw: "omarchy runs".into(),
            final_text: "Omarchy runs.".into(),
            outcome: "pasted ✓".into(),
        });
        assert!(o.done(Row::TryIt, &pane));

        for r in [
            Row::Microphone,
            Row::Accessibility,
            Row::InputMonitoring,
            Row::TalkKey,
            Row::WarmMic,
            Row::Model,
            Row::Login,
        ] {
            o.skipped.insert(r);
        }
        assert!(o.complete(&pane));
        assert_eq!(o.in_view(&pane), Some(("onb-login".to_owned(), true)));
    }
}
