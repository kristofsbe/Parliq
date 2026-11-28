//! The hold/latch reducer (06 · Hotkey state machine). Pure: edges and clock ticks in,
//! capture-gesture actions out. Timestamps are the original event times (host ns).
//!
//! Hold is the default; a double tap latches. Toggle-default mode and the configurable
//! spare chord come later (06).

use parliq_core::GestureId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HoldConfig {
    /// Arming → Held after this long with the key still down (06: initial 300 ms).
    pub intent_ns: u64,
    /// A second bare press this soon after the first press latches (06: initial 350 ms).
    pub double_tap_ns: u64,
    /// A latched take auto-stops after this long (06: initial 15 min).
    pub latch_max_ns: u64,
}

impl Default for HoldConfig {
    fn default() -> Self {
        Self {
            intent_ns: 300_000_000,
            double_tap_ns: 350_000_000,
            latch_max_ns: 15 * 60 * 1_000_000_000,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyInput {
    TalkDown(u64),
    TalkUp(u64),
    Chord(u64),
    Esc(u64),
    /// Tap disabled, lock, sleep or secure input: close with no auto-paste.
    Invalidated(u64),
    /// The coordinator's clock, for the intent and latch timers.
    Tick(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldAction {
    /// Start a provisional take at the physical press.
    Arm { gesture: GestureId, press_ns: u64 },
    /// The gesture is accepted (held past the intent threshold, or latched).
    Accept { gesture: GestureId },
    /// Close the take at this physical release time.
    Release { gesture: GestureId, key_up_ns: u64 },
    /// Discard: short press or chord before acceptance. No History, no warm window.
    Abandon { gesture: GestureId },
    /// Esc on an accepted take: mark it cancelled.
    Cancel { gesture: GestureId },
    /// A chord or invalidation interrupted an accepted take: keep the audio up to `at_ns`
    /// and close it as a draft, never auto-pasted.
    Interrupt { gesture: GestureId, at_ns: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    Arming {
        g: GestureId,
        down: u64,
    },
    Held {
        g: GestureId,
    },
    Latched {
        g: GestureId,
        since: u64,
    },
    /// The stop tap of a latch is down.
    LatchStop {
        g: GestureId,
        since: u64,
        down: u64,
    },
    /// Wait for the talk key to come up before anything can start again.
    WaitUp,
}

pub struct HoldReducer {
    cfg: HoldConfig,
    state: State,
    next_gesture: u64,
    /// A clean short tap: (press, release), for double-tap latch.
    candidate: Option<u64>,
}

impl HoldReducer {
    pub fn new(cfg: HoldConfig) -> Self {
        Self {
            cfg,
            state: State::Idle,
            next_gesture: 1,
            candidate: None,
        }
    }

    /// New thresholds (02b `input` settings). The caller applies them between gestures,
    /// so a running gesture keeps the thresholds it started with.
    pub fn set_config(&mut self, cfg: HoldConfig) {
        self.cfg = cfg;
    }

    pub fn active(&self) -> Option<GestureId> {
        match self.state {
            State::Arming { g, .. }
            | State::Held { g }
            | State::Latched { g, .. }
            | State::LatchStop { g, .. } => Some(g),
            State::Idle | State::WaitUp => None,
        }
    }

    /// When the next `Tick` matters.
    pub fn deadline(&self) -> Option<u64> {
        match self.state {
            State::Arming { down, .. } => Some(down + self.cfg.intent_ns),
            State::Latched { since, .. } | State::LatchStop { since, .. } => {
                Some(since + self.cfg.latch_max_ns)
            }
            _ => None,
        }
    }

    fn new_gesture(&mut self) -> GestureId {
        let g = GestureId(self.next_gesture);
        self.next_gesture += 1;
        g
    }

    pub fn on(&mut self, input: KeyInput, out: &mut Vec<HoldAction>) {
        use HoldAction as A;
        use KeyInput as K;
        // A chord, Esc or invalidation breaks a double-tap candidate.
        if matches!(input, K::Chord(_) | K::Esc(_) | K::Invalidated(_)) {
            self.candidate = None;
        }
        self.state = match (self.state, input) {
            (State::Idle, K::TalkDown(t)) => {
                let g = self.new_gesture();
                out.push(A::Arm {
                    gesture: g,
                    press_ns: t,
                });
                match self.candidate.take() {
                    Some(first) if t.saturating_sub(first) <= self.cfg.double_tap_ns => {
                        out.push(A::Accept { gesture: g });
                        State::Latched { g, since: t }
                    }
                    _ => State::Arming { g, down: t },
                }
            }
            (State::Arming { g, down }, K::Tick(now)) if now >= down + self.cfg.intent_ns => {
                out.push(A::Accept { gesture: g });
                State::Held { g }
            }
            (State::Arming { g, down }, K::TalkUp(t)) => {
                if t >= down + self.cfg.intent_ns {
                    // The timer was late: same hold decision from the physical times.
                    out.push(A::Accept { gesture: g });
                    out.push(A::Release {
                        gesture: g,
                        key_up_ns: t,
                    });
                } else {
                    out.push(A::Abandon { gesture: g });
                    self.candidate = Some(down);
                }
                State::Idle
            }
            (State::Arming { g, .. }, K::Chord(_) | K::Invalidated(_)) => {
                out.push(A::Abandon { gesture: g });
                State::WaitUp
            }
            (State::Arming { g, .. }, K::Esc(_)) => {
                out.push(A::Abandon { gesture: g });
                State::WaitUp
            }
            (State::Held { g }, K::TalkUp(t)) => {
                out.push(A::Release {
                    gesture: g,
                    key_up_ns: t,
                });
                State::Idle
            }
            (State::Held { g }, K::Chord(t) | K::Invalidated(t)) => {
                out.push(A::Interrupt {
                    gesture: g,
                    at_ns: t,
                });
                State::WaitUp
            }
            (State::Held { g }, K::Esc(_)) => {
                out.push(A::Cancel { gesture: g });
                State::WaitUp
            }
            (State::Latched { g, since }, K::TalkDown(t)) => State::LatchStop { g, since, down: t },
            (State::LatchStop { g, down, .. }, K::TalkUp(_)) => {
                // The stop tap's first down is the release time, once its up shows no chord.
                out.push(A::Release {
                    gesture: g,
                    key_up_ns: down,
                });
                State::Idle
            }
            // A non-bare sequence does not stop a latch.
            (State::LatchStop { g, since, .. }, K::Chord(_)) => State::Latched { g, since },
            (State::Latched { g, .. } | State::LatchStop { g, .. }, K::Esc(_)) => {
                out.push(A::Cancel { gesture: g });
                State::Idle
            }
            (State::Latched { g, .. } | State::LatchStop { g, .. }, K::Invalidated(t)) => {
                out.push(A::Interrupt {
                    gesture: g,
                    at_ns: t,
                });
                // In latch mode the talk key is not held down (or a stop tap's up may never
                // arrive after tap disable/sleep); returning to Idle avoids swallowing the next
                // press (review 2026-11-28 B7/X1).
                State::Idle
            }
            (State::Latched { g, since } | State::LatchStop { g, since, .. }, K::Tick(now))
                if now >= since + self.cfg.latch_max_ns =>
            {
                out.push(A::Release {
                    gesture: g,
                    key_up_ns: since + self.cfg.latch_max_ns,
                });
                State::Idle
            }
            (State::WaitUp, K::TalkUp(_)) => State::Idle,
            (s, _) => s,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use HoldAction as A;
    use KeyInput as K;

    const MS: u64 = 1_000_000;

    fn run(inputs: &[KeyInput]) -> Vec<HoldAction> {
        let mut r = HoldReducer::new(HoldConfig::default());
        let mut out = Vec::new();
        for i in inputs {
            r.on(*i, &mut out);
        }
        out
    }

    fn g(n: u64) -> GestureId {
        GestureId(n)
    }

    // Protects 06's state table, one named case per row that M1 implements.
    #[test]
    fn hold_latch_table() {
        let cases: &[(&str, &[KeyInput], &[HoldAction])] = &[
            (
                "hold past intent then release",
                &[K::TalkDown(0), K::Tick(300 * MS), K::TalkUp(2_000 * MS)],
                &[
                    A::Arm {
                        gesture: g(1),
                        press_ns: 0,
                    },
                    A::Accept { gesture: g(1) },
                    A::Release {
                        gesture: g(1),
                        key_up_ns: 2_000 * MS,
                    },
                ],
            ),
            (
                "short press is abandoned",
                &[K::TalkDown(0), K::Tick(100 * MS), K::TalkUp(120 * MS)],
                &[
                    A::Arm {
                        gesture: g(1),
                        press_ns: 0,
                    },
                    A::Abandon { gesture: g(1) },
                ],
            ),
            (
                "late timer: physical times decide the hold",
                &[K::TalkDown(0), K::TalkUp(450 * MS)],
                &[
                    A::Arm {
                        gesture: g(1),
                        press_ns: 0,
                    },
                    A::Accept { gesture: g(1) },
                    A::Release {
                        gesture: g(1),
                        key_up_ns: 450 * MS,
                    },
                ],
            ),
            (
                "chord while arming abandons and waits for the up",
                &[
                    K::TalkDown(0),
                    K::Chord(50 * MS),
                    K::TalkUp(80 * MS),
                    K::Tick(400 * MS),
                ],
                &[
                    A::Arm {
                        gesture: g(1),
                        press_ns: 0,
                    },
                    A::Abandon { gesture: g(1) },
                ],
            ),
            (
                "chord while held interrupts at the chord time",
                &[
                    K::TalkDown(0),
                    K::Tick(300 * MS),
                    K::Chord(900 * MS),
                    K::TalkUp(1_000 * MS),
                ],
                &[
                    A::Arm {
                        gesture: g(1),
                        press_ns: 0,
                    },
                    A::Accept { gesture: g(1) },
                    A::Interrupt {
                        gesture: g(1),
                        at_ns: 900 * MS,
                    },
                ],
            ),
            (
                "double tap latches at the second press; the next tap stops at its down",
                &[
                    K::TalkDown(0),
                    K::TalkUp(80 * MS),
                    K::TalkDown(250 * MS),
                    K::TalkUp(330 * MS),
                    K::TalkDown(5_000 * MS),
                    K::TalkUp(5_090 * MS),
                ],
                &[
                    A::Arm {
                        gesture: g(1),
                        press_ns: 0,
                    },
                    A::Abandon { gesture: g(1) },
                    A::Arm {
                        gesture: g(2),
                        press_ns: 250 * MS,
                    },
                    A::Accept { gesture: g(2) },
                    A::Release {
                        gesture: g(2),
                        key_up_ns: 5_000 * MS,
                    },
                ],
            ),
            (
                "second press too late is a fresh arming, not a latch",
                &[K::TalkDown(0), K::TalkUp(80 * MS), K::TalkDown(500 * MS)],
                &[
                    A::Arm {
                        gesture: g(1),
                        press_ns: 0,
                    },
                    A::Abandon { gesture: g(1) },
                    A::Arm {
                        gesture: g(2),
                        press_ns: 500 * MS,
                    },
                ],
            ),
            (
                "a chord between taps breaks the double tap",
                &[
                    K::TalkDown(0),
                    K::TalkUp(80 * MS),
                    K::Chord(100 * MS),
                    K::TalkDown(200 * MS),
                ],
                &[
                    A::Arm {
                        gesture: g(1),
                        press_ns: 0,
                    },
                    A::Abandon { gesture: g(1) },
                    A::Arm {
                        gesture: g(2),
                        press_ns: 200 * MS,
                    },
                ],
            ),
            (
                "a chorded stop tap does not stop the latch",
                &[
                    K::TalkDown(0),
                    K::TalkUp(80 * MS),
                    K::TalkDown(200 * MS),
                    K::TalkUp(260 * MS),
                    K::TalkDown(3_000 * MS),
                    K::Chord(3_050 * MS),
                    K::TalkUp(3_100 * MS),
                ],
                &[
                    A::Arm {
                        gesture: g(1),
                        press_ns: 0,
                    },
                    A::Abandon { gesture: g(1) },
                    A::Arm {
                        gesture: g(2),
                        press_ns: 200 * MS,
                    },
                    A::Accept { gesture: g(2) },
                ],
            ),
            (
                "esc cancels a held take; esc while arming discards",
                &[
                    K::TalkDown(0),
                    K::Tick(300 * MS),
                    K::Esc(500 * MS),
                    K::TalkUp(600 * MS),
                    K::TalkDown(2_000 * MS),
                    K::Esc(2_100 * MS),
                ],
                &[
                    A::Arm {
                        gesture: g(1),
                        press_ns: 0,
                    },
                    A::Accept { gesture: g(1) },
                    A::Cancel { gesture: g(1) },
                    A::Arm {
                        gesture: g(2),
                        press_ns: 2_000 * MS,
                    },
                    A::Abandon { gesture: g(2) },
                ],
            ),
            (
                "latch auto-stops at 15 min with a synthetic release",
                &[
                    K::TalkDown(0),
                    K::TalkUp(50 * MS),
                    K::TalkDown(100 * MS),
                    K::TalkUp(150 * MS),
                    K::Tick(901_000 * MS),
                ],
                &[
                    A::Arm {
                        gesture: g(1),
                        press_ns: 0,
                    },
                    A::Abandon { gesture: g(1) },
                    A::Arm {
                        gesture: g(2),
                        press_ns: 100 * MS,
                    },
                    A::Accept { gesture: g(2) },
                    A::Release {
                        gesture: g(2),
                        key_up_ns: 100 * MS + 900_000 * MS,
                    },
                ],
            ),
            (
                "invalidation interrupts a held take and needs a key-up before re-arming",
                &[
                    K::TalkDown(0),
                    K::Tick(300 * MS),
                    K::Invalidated(700 * MS),
                    K::TalkDown(800 * MS),
                ],
                &[
                    A::Arm {
                        gesture: g(1),
                        press_ns: 0,
                    },
                    A::Accept { gesture: g(1) },
                    A::Interrupt {
                        gesture: g(1),
                        at_ns: 700 * MS,
                    },
                ],
            ),
            // review 2026-11-28 B7: a reconciled key-up after invalidation clears WaitUp so
            // the next press is not dropped.
            (
                "reconciled key-up after invalidation clears wait-up",
                &[
                    K::TalkDown(0),
                    K::Tick(300 * MS),
                    K::Invalidated(700 * MS),
                    K::TalkUp(700 * MS),
                    K::TalkDown(800 * MS),
                ],
                &[
                    A::Arm {
                        gesture: g(1),
                        press_ns: 0,
                    },
                    A::Accept { gesture: g(1) },
                    A::Interrupt {
                        gesture: g(1),
                        at_ns: 700 * MS,
                    },
                    A::Arm {
                        gesture: g(2),
                        press_ns: 800 * MS,
                    },
                ],
            ),
            // review 2026-11-28 X1: in latch mode the key is not held, so Invalidated returns
            // Idle instead of WaitUp and the next press arms immediately.
            (
                "invalidation in latched returns idle so the next press arms",
                &[
                    K::TalkDown(0),
                    K::TalkUp(50 * MS),
                    K::TalkDown(120 * MS),
                    K::TalkUp(170 * MS),
                    K::Invalidated(900 * MS),
                    K::TalkDown(1_200 * MS),
                ],
                &[
                    A::Arm {
                        gesture: g(1),
                        press_ns: 0,
                    },
                    A::Abandon { gesture: g(1) },
                    A::Arm {
                        gesture: g(2),
                        press_ns: 120 * MS,
                    },
                    A::Accept { gesture: g(2) },
                    A::Interrupt {
                        gesture: g(2),
                        at_ns: 900 * MS,
                    },
                    A::Arm {
                        gesture: g(3),
                        press_ns: 1_200 * MS,
                    },
                ],
            ),
            // review 2026-11-28 X1: invalidation during latch stop also returns Idle.
            (
                "invalidation during latch stop returns idle so the next press arms",
                &[
                    K::TalkDown(0),
                    K::TalkUp(50 * MS),
                    K::TalkDown(120 * MS),
                    K::TalkUp(170 * MS),
                    K::TalkDown(2_000 * MS),
                    K::Invalidated(2_050 * MS),
                    K::TalkDown(2_500 * MS),
                ],
                &[
                    A::Arm {
                        gesture: g(1),
                        press_ns: 0,
                    },
                    A::Abandon { gesture: g(1) },
                    A::Arm {
                        gesture: g(2),
                        press_ns: 120 * MS,
                    },
                    A::Accept { gesture: g(2) },
                    A::Interrupt {
                        gesture: g(2),
                        at_ns: 2_050 * MS,
                    },
                    A::Arm {
                        gesture: g(3),
                        press_ns: 2_500 * MS,
                    },
                ],
            ),
        ];
        for (name, inputs, want) in cases {
            assert_eq!(run(inputs), *want, "{name}");
        }
    }
}
