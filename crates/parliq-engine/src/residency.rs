//! The residency state machine (04 §7.1, 02 · Residency and failure policy) as a pure
//! reducer: events in, at most one action out. The engine thread owns one and performs
//! the actions (load, drop the model handles); nothing here touches a clock or a model.

use parliq_core::{PressureLevel, ResidencyState};
use std::time::Duration;

/// How long the model stays `Warm` after the last accepted take (02b `warm_dwell`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dwell {
    After(Duration),
    /// Never park on a timer; memory pressure still parks (04 §7.1).
    KeepHot,
}

impl Dwell {
    /// The 3 min default (04 §7.1, 02b).
    pub const DEFAULT: Dwell = Dwell::After(Duration::from_secs(180));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidencyEvent {
    /// The selected model is verified on disk (`Unloaded → Parked`).
    ModelVerified,
    /// The selected model was deleted.
    ModelRemoved,
    /// The daily model changed (Settings › Model `[use]`): a loaded model is dropped as soon
    /// as no take holds it, and the next lease or warm request loads the new one. A take in
    /// flight keeps the model it began with.
    ModelSwitched,
    /// A take's session starts at key-down and holds a lease until it is released.
    Lease,
    /// An explicit warm request without a take.
    WarmRequest,
    /// The load the reducer asked for has finished.
    LoadFinished {
        ok: bool,
    },
    /// An accepted take finished or was cancelled: its lease ends and the dwell restarts.
    Release,
    /// A press abandoned below the intent threshold: its lease ends, and it never starts
    /// or extends the dwell (04 §7.1, R2b).
    Abandon,
    Pressure(PressureLevel),
    /// Time passed; parks a `Warm` model whose dwell has run out.
    Tick,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidencyAction {
    /// Load the model (the engine thread blocks; commands queue behind it).
    Load,
    /// Drop every model handle.
    Unload,
    /// The lease was refused: no verified model, or critical pressure blocks loading.
    /// The take keeps its spooled audio and is retried later (04 §7.2).
    Deferred,
}

#[derive(Debug)]
pub struct Residency {
    state: ResidencyState,
    dwell: Dwell,
    pressure: PressureLevel,
    leases: usize,
    /// When a `Warm` model parks; kept while `Active` so an abandoned press can return to
    /// the dwell it interrupted without extending it.
    deadline: Option<u64>,
    /// The loaded model is warm by right: an accepted take or a warm request needed it.
    /// A model loaded only for abandoned presses goes straight back to `Parked`.
    earned: bool,
    /// Park as soon as the last lease ends (Warn during a take, 04 §7.2).
    park_after: bool,
    /// The model was removed while in use: go to `Unloaded` when the last lease ends.
    removed: bool,
    /// The daily model changed while in use: park when the last lease ends.
    switched: bool,
}

impl Residency {
    /// `verified`: a model is on disk, so the agent launches into `Parked` with 0 weights.
    pub fn new(dwell: Dwell, verified: bool) -> Self {
        Self {
            state: if verified {
                ResidencyState::Parked
            } else {
                ResidencyState::Unloaded
            },
            dwell,
            pressure: PressureLevel::Normal,
            leases: 0,
            deadline: None,
            earned: false,
            park_after: false,
            removed: false,
            switched: false,
        }
    }

    pub fn state(&self) -> ResidencyState {
        self.state
    }

    pub fn pressure(&self) -> PressureLevel {
        self.pressure
    }

    pub fn leases(&self) -> usize {
        self.leases
    }

    /// When to deliver the next `Tick`, if a timer is running (`Warm` with a finite dwell).
    pub fn next_deadline(&self) -> Option<u64> {
        (self.state == ResidencyState::Warm)
            .then_some(self.deadline)
            .flatten()
    }

    pub fn set_dwell(&mut self, dwell: Dwell) {
        self.dwell = dwell;
    }

    /// Applies one event at `now_ns` (any monotonic clock, the same for every call).
    pub fn on_event(&mut self, event: ResidencyEvent, now_ns: u64) -> Option<ResidencyAction> {
        use ResidencyAction as A;
        use ResidencyEvent as E;
        use ResidencyState as S;
        match (self.state, event) {
            (S::Unloaded, E::ModelVerified) => {
                self.state = S::Parked;
                None
            }
            (S::Unloaded, E::Lease) => Some(A::Deferred),

            (S::Parked, E::Lease) => {
                if self.pressure == PressureLevel::Critical {
                    return Some(A::Deferred);
                }
                self.leases = 1;
                self.state = S::Loading;
                Some(A::Load)
            }
            (S::Parked, E::WarmRequest) => {
                // Under pressure a warm request would park again at once.
                if self.pressure >= PressureLevel::Warn {
                    return None;
                }
                self.earned = true;
                self.state = S::Loading;
                Some(A::Load)
            }
            (S::Unloaded, E::ModelSwitched) => {
                self.state = S::Parked;
                None
            }
            (S::Parked, E::ModelSwitched) => None,
            (S::Warm, E::ModelSwitched) => self.park(),
            (S::Active | S::Loading, E::ModelSwitched) => {
                self.switched = true;
                None
            }
            (S::Parked | S::Warm, E::ModelRemoved) => {
                let was_warm = self.state == S::Warm;
                self.reset(S::Unloaded);
                was_warm.then_some(A::Unload)
            }

            (S::Loading, E::Lease) => {
                self.leases += 1;
                None
            }
            (S::Loading, E::WarmRequest) => {
                self.earned = true;
                None
            }
            (S::Loading, E::Release) => {
                self.leases = self.leases.saturating_sub(1);
                self.earned = true;
                None
            }
            (S::Loading, E::Abandon) => {
                self.leases = self.leases.saturating_sub(1);
                None
            }
            (S::Loading, E::LoadFinished { ok: false }) => {
                // Takes that asked for this load fail their sessions; their releases
                // arrive in `Parked` and change nothing.
                self.reset(if self.removed { S::Unloaded } else { S::Parked });
                None
            }
            (S::Loading, E::LoadFinished { ok: true }) => {
                if self.leases > 0 {
                    self.state = S::Active;
                    None
                } else {
                    self.idle(now_ns, true)
                }
            }

            (S::Warm, E::Lease) => {
                self.leases = 1;
                self.state = S::Active;
                None
            }
            (S::Warm, E::WarmRequest) => None,
            (S::Warm, E::Tick) => match self.deadline {
                Some(d) if now_ns >= d => self.park(),
                _ => None,
            },

            (S::Active, E::Lease) => {
                self.leases += 1;
                None
            }
            (S::Active, E::Release) => {
                self.earned = true;
                self.end_lease(now_ns, true)
            }
            (S::Active, E::Abandon) => self.end_lease(now_ns, false),

            (S::Active | S::Loading, E::ModelRemoved) => {
                self.removed = true;
                None
            }

            (_, E::Pressure(level)) => self.on_pressure(level),

            // Releases of takes whose sessions never started, stray ticks, repeats.
            _ => None,
        }
    }

    fn on_pressure(&mut self, level: PressureLevel) -> Option<ResidencyAction> {
        self.pressure = level;
        match level {
            PressureLevel::Normal => {
                self.park_after = false;
                None
            }
            PressureLevel::Warn | PressureLevel::Critical => match self.state {
                ResidencyState::Warm => self.park(),
                ResidencyState::Active | ResidencyState::Loading => {
                    self.park_after = true;
                    None
                }
                _ => None,
            },
        }
    }

    fn end_lease(&mut self, now_ns: u64, accepted: bool) -> Option<ResidencyAction> {
        self.leases = self.leases.saturating_sub(1);
        if self.leases > 0 {
            return None;
        }
        self.idle(now_ns, accepted)
    }

    /// No lease left on a loaded model: `Warm` or `Parked`. `restart`: this moment starts
    /// a new dwell (an accepted release or a finished warm-up), else the old one stands.
    fn idle(&mut self, now_ns: u64, restart: bool) -> Option<ResidencyAction> {
        if self.removed {
            self.reset(ResidencyState::Unloaded);
            return Some(ResidencyAction::Unload);
        }
        if self.switched || self.park_after || self.pressure >= PressureLevel::Warn || !self.earned
        {
            return self.park();
        }
        if restart {
            self.deadline = match self.dwell {
                Dwell::After(d) => Some(now_ns.saturating_add(d.as_nanos() as u64)),
                Dwell::KeepHot => None,
            };
        }
        self.state = ResidencyState::Warm;
        match self.deadline {
            Some(d) if now_ns >= d => self.park(),
            _ => None,
        }
    }

    fn park(&mut self) -> Option<ResidencyAction> {
        self.reset(ResidencyState::Parked);
        Some(ResidencyAction::Unload)
    }

    fn reset(&mut self, state: ResidencyState) {
        self.state = state;
        self.leases = 0;
        self.deadline = None;
        self.earned = false;
        self.park_after = false;
        self.switched = false;
        if state == ResidencyState::Unloaded {
            self.removed = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PressureLevel::*;
    use ResidencyAction::*;
    use ResidencyEvent as E;
    use ResidencyState::*;

    const S: u64 = 1_000_000_000;

    /// One step: event at time (s), the action, the state after it.
    type Step = (E, u64, Option<ResidencyAction>, ResidencyState);

    fn run(name: &str, dwell: Dwell, steps: &[Step]) {
        let mut r = Residency::new(dwell, true);
        for (i, (ev, t, action, state)) in steps.iter().enumerate() {
            let got = r.on_event(*ev, t * S);
            assert_eq!(
                (got, r.state()),
                (*action, *state),
                "{name}: step {i} ({ev:?} at {t}s)"
            );
        }
    }

    // Protects 04 §7.1's residency diagram, the R2b abandoned-press rule and 04 §7.2's
    // pressure rules (S5); one row per named path.
    #[test]
    fn residency_paths() {
        let d = Dwell::After(Duration::from_secs(180));
        let table: &[(&str, Dwell, &[Step])] = &[
            (
                "press from Parked loads, release warms, dwell parks",
                d,
                &[
                    (E::Lease, 0, Some(Load), Loading),
                    (E::LoadFinished { ok: true }, 0, None, Active),
                    (E::Release, 5, None, Warm),
                    (E::Tick, 184, None, Warm),
                    (E::Tick, 185, Some(Unload), Parked),
                ],
            ),
            (
                "a second take inside the dwell is a 0 ms reload and restarts the dwell",
                d,
                &[
                    (E::Lease, 0, Some(Load), Loading),
                    (E::LoadFinished { ok: true }, 0, None, Active),
                    (E::Release, 5, None, Warm),
                    (E::Lease, 100, None, Active),
                    (E::Release, 110, None, Warm),
                    (E::Tick, 185, None, Warm),
                    (E::Tick, 290, Some(Unload), Parked),
                ],
            ),
            (
                "abandoned press from Parked returns to Parked once the load finishes",
                d,
                &[
                    (E::Lease, 0, Some(Load), Loading),
                    (E::Abandon, 0, None, Loading),
                    (E::LoadFinished { ok: true }, 0, Some(Unload), Parked),
                ],
            ),
            (
                "abandoned press after the load parks without starting a dwell",
                d,
                &[
                    (E::Lease, 0, Some(Load), Loading),
                    (E::LoadFinished { ok: true }, 0, None, Active),
                    (E::Abandon, 0, Some(Unload), Parked),
                ],
            ),
            (
                "abandoned press while Warm neither extends nor restarts the dwell",
                d,
                &[
                    (E::Lease, 0, Some(Load), Loading),
                    (E::LoadFinished { ok: true }, 0, None, Active),
                    (E::Release, 0, None, Warm),
                    (E::Lease, 170, None, Active),
                    (E::Abandon, 171, None, Warm),
                    (E::Tick, 180, Some(Unload), Parked),
                ],
            ),
            (
                "abandoned press that outlives the dwell parks at once",
                d,
                &[
                    (E::Lease, 0, Some(Load), Loading),
                    (E::LoadFinished { ok: true }, 0, None, Active),
                    (E::Release, 0, None, Warm),
                    (E::Lease, 179, None, Active),
                    (E::Abandon, 181, Some(Unload), Parked),
                ],
            ),
            (
                "overlapping takes: the dwell starts at the last release",
                d,
                &[
                    (E::Lease, 0, Some(Load), Loading),
                    (E::Lease, 0, None, Loading),
                    (E::LoadFinished { ok: true }, 0, None, Active),
                    (E::Release, 2, None, Active),
                    (E::Release, 10, None, Warm),
                    (E::Tick, 189, None, Warm),
                    (E::Tick, 190, Some(Unload), Parked),
                ],
            ),
            (
                "failed load returns to Parked and the next press retries",
                d,
                &[
                    (E::Lease, 0, Some(Load), Loading),
                    (E::LoadFinished { ok: false }, 0, None, Parked),
                    (E::Release, 1, None, Parked),
                    (E::Lease, 2, Some(Load), Loading),
                ],
            ),
            (
                "Keep hot never parks on the timer",
                Dwell::KeepHot,
                &[
                    (E::Lease, 0, Some(Load), Loading),
                    (E::LoadFinished { ok: true }, 0, None, Active),
                    (E::Release, 0, None, Warm),
                    (E::Tick, 100_000, None, Warm),
                ],
            ),
            (
                "Warn parks a Warm model, even with Keep hot",
                Dwell::KeepHot,
                &[
                    (E::Lease, 0, Some(Load), Loading),
                    (E::LoadFinished { ok: true }, 0, None, Active),
                    (E::Release, 0, None, Warm),
                    (E::Pressure(Warn), 1, Some(Unload), Parked),
                ],
            ),
            (
                "Warn during a take parks right after its release",
                d,
                &[
                    (E::Lease, 0, Some(Load), Loading),
                    (E::LoadFinished { ok: true }, 0, None, Active),
                    (E::Pressure(Warn), 1, None, Active),
                    (E::Release, 2, Some(Unload), Parked),
                ],
            ),
            (
                "Normal before the release restores the dwell",
                d,
                &[
                    (E::Lease, 0, Some(Load), Loading),
                    (E::LoadFinished { ok: true }, 0, None, Active),
                    (E::Pressure(Warn), 1, None, Active),
                    (E::Pressure(Normal), 2, None, Active),
                    (E::Release, 3, None, Warm),
                ],
            ),
            (
                "Warn during the load: the take runs, then parks",
                d,
                &[
                    (E::Lease, 0, Some(Load), Loading),
                    (E::Pressure(Warn), 0, None, Loading),
                    (E::LoadFinished { ok: true }, 0, None, Active),
                    (E::Release, 1, Some(Unload), Parked),
                ],
            ),
            (
                "a press under Warn still loads (the take must not be lost) and parks after",
                d,
                &[
                    (E::Pressure(Warn), 0, None, Parked),
                    (E::Lease, 1, Some(Load), Loading),
                    (E::LoadFinished { ok: true }, 1, None, Active),
                    (E::Release, 2, Some(Unload), Parked),
                ],
            ),
            (
                "Critical defers a press from Parked; Normal allows loads again",
                d,
                &[
                    (E::Pressure(Critical), 0, None, Parked),
                    (E::Lease, 1, Some(Deferred), Parked),
                    (E::Release, 2, None, Parked),
                    (E::Pressure(Normal), 3, None, Parked),
                    (E::Lease, 4, Some(Load), Loading),
                ],
            ),
            (
                "Critical while Warm parks; it never eagerly loads on Normal",
                d,
                &[
                    (E::Lease, 0, Some(Load), Loading),
                    (E::LoadFinished { ok: true }, 0, None, Active),
                    (E::Release, 0, None, Warm),
                    (E::Pressure(Critical), 1, Some(Unload), Parked),
                    (E::Pressure(Normal), 2, None, Parked),
                ],
            ),
            (
                "warm request loads into Warm and starts the dwell",
                d,
                &[
                    (E::WarmRequest, 0, Some(Load), Loading),
                    (E::LoadFinished { ok: true }, 1, None, Warm),
                    (E::Tick, 181, Some(Unload), Parked),
                ],
            ),
            (
                "warm request under Warn is ignored",
                d,
                &[
                    (E::Pressure(Warn), 0, None, Parked),
                    (E::WarmRequest, 0, None, Parked),
                ],
            ),
            (
                "model removed while Warm unloads; removed during a take waits for it",
                d,
                &[
                    (E::Lease, 0, Some(Load), Loading),
                    (E::LoadFinished { ok: true }, 0, None, Active),
                    (E::ModelRemoved, 1, None, Active),
                    (E::Release, 2, Some(Unload), Unloaded),
                    (E::Lease, 3, Some(Deferred), Unloaded),
                    (E::ModelVerified, 4, None, Parked),
                ],
            ),
            (
                // ADR-0XX (daily model switch): the take in flight keeps its model; the
                // old one is dropped after it, and the next press loads the new one.
                "model switched during a take parks after it; while Warm parks at once",
                d,
                &[
                    (E::Lease, 0, Some(Load), Loading),
                    (E::LoadFinished { ok: true }, 0, None, Active),
                    (E::ModelSwitched, 1, None, Active),
                    (E::Release, 2, Some(Unload), Parked),
                    (E::Lease, 3, Some(Load), Loading),
                    (E::LoadFinished { ok: true }, 3, None, Active),
                    (E::Release, 4, None, Warm),
                    (E::ModelSwitched, 5, Some(Unload), Parked),
                    (E::ModelSwitched, 6, None, Parked),
                ],
            ),
            (
                "a switch to an installed model makes an unloaded engine loadable",
                d,
                &[
                    (E::ModelRemoved, 0, None, Unloaded),
                    (E::ModelSwitched, 1, None, Parked),
                    (E::Lease, 2, Some(Load), Loading),
                ],
            ),
        ];
        for (name, dwell, steps) in table {
            run(name, *dwell, steps);
        }
    }

    // Protects the engine thread's timer: it waits only while Warm with a finite dwell.
    #[test]
    fn deadline_only_while_warm() {
        let mut r = Residency::new(Dwell::After(Duration::from_secs(3)), true);
        assert_eq!(r.next_deadline(), None);
        r.on_event(E::Lease, 0);
        r.on_event(E::LoadFinished { ok: true }, 0);
        r.on_event(E::Release, S);
        assert_eq!(r.next_deadline(), Some(4 * S));
        r.on_event(E::Lease, 2 * S);
        assert_eq!(r.next_deadline(), None);
    }
}
