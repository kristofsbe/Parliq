//! The one-shot dispatch slot (02 · Dispatch; 06 · Clipboard transaction).
//!
//! The main owner claims the slot immediately before staging and marks a possible
//! post before the first native post call. A coordinator that gives up waiting can
//! only abandon a slot that main has not claimed, so "main is late" can never turn
//! into "posted twice" or "posted after we reported a draft".

use std::sync::atomic::{AtomicU8, Ordering};

const OPEN: u8 = 0;
const CLAIMED: u8 = 1;
const POST_MARKED: u8 = 2;
const ABANDONED: u8 = 3;

#[derive(Debug, Default)]
pub struct DispatchSlot(AtomicU8);

impl DispatchSlot {
    pub fn new() -> Self {
        Self(AtomicU8::new(OPEN))
    }

    fn swap(&self, from: u8, to: u8) -> bool {
        self.0
            .compare_exchange(from, to, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    /// Main, before staging. False if already claimed or abandoned.
    pub fn claim(&self) -> bool {
        self.swap(OPEN, CLAIMED)
    }

    /// Main, before the first native post call. False unless claimed and unmarked.
    pub fn mark_post(&self) -> bool {
        self.swap(CLAIMED, POST_MARKED)
    }

    /// Coordinator, on timeout. True only if main never claimed the slot.
    pub fn abandon(&self) -> bool {
        self.swap(OPEN, ABANDONED)
    }

    /// A post call may have started.
    pub fn possible_post(&self) -> bool {
        self.0.load(Ordering::SeqCst) == POST_MARKED
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects AGENTS.md · Never paste twice: one claim, one post mark, and a late
    // main cannot post into an abandoned slot.
    #[test]
    fn one_shot() {
        let s = DispatchSlot::new();
        assert!(s.claim());
        assert!(!s.claim());
        assert!(!s.abandon(), "claimed slots cannot be abandoned");
        assert!(s.mark_post());
        assert!(!s.mark_post());
        assert!(s.possible_post());

        let late = DispatchSlot::new();
        assert!(late.abandon());
        assert!(!late.claim(), "main arrives after the coordinator gave up");
        assert!(!late.mark_post());
        assert!(!late.possible_post());
    }
}
