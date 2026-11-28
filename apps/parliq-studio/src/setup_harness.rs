//! Dev-harness steps for Settings and onboarding (`e2e studio-settings`, `e2e
//! onboarding`), run through the same functions the controls call. Steps the History
//! harness doesn't know come here (see [`crate::harness`]).
//!
//! Actions: `tab settings`, `style <bundle> <light|as_i_type|verbatim>`, `add-app <id>`,
//! `warm <off|120s|always>`, `stale` (the next write uses an older revision), `allow
//! <mic|ax|listen>`, `keep talk`, `choose warm <off|120s|always>`, `finish`.
//! Waits: `wait settings`, `wait saved N`, `wait refused`, `wait conflict`, `wait app
//! <bundle> <style>`, `wait warm <value>`, `wait onboarding`, `wait unasked <row>`,
//! `wait row <row>`, `wait text`, `wait finished`.
//! Models (13 §2.11, `e2e studio-models`): `model <get|pause|resume|verify> <id>`,
//! `model ask-delete <id>` (shows the confirmation), `model delete <id>` (confirms);
//! waits `wait model <id> downloading <MB>` (at least that much on disk), `wait model <id>
//! <paused|missing|ready>`, `wait deleted N`, `wait refused N`.
//! Daily model and adds (ADR-110, ADR-111, `e2e studio-model-switch`, `studio-model-hf`):
//! `model use <id>`, `details <id>`, `language <code|auto>`, `hf-link <url>` (types it and
//! looks it up), `hf-add <path>`, `disk-add <path>`; waits `wait daily <id>`, `wait language
//! <code|auto>`, `wait listing`, `wait added N`, `wait add-refused N`, `wait no-model <id>`
//! (gone from the list).
//! Permissions repair (13 §2.10, `e2e stale-grant`): `ask-repair <mic|ax|listen>` (shows
//! the confirmation), `repair <row>` (confirms); waits `wait stale <row>`, `wait repairs N`.
//! Per-app rules: `add-frontmost`, `remove-app <bundle>`, `wait no-app <bundle>`.
//! Open at login (13 §3.3.4 General, ADR-106): `login <on|off>`, `choose login <yes|no>`
//! (onboarding's last row); `wait login <on|off|known>`.
//! Mic meter (13 §3.3.4): `wait meter <peak>` (levels arrived, the loudest at least that
//! PCM16 magnitude), `wait meter-off`.

use crate::app::{Studio, Tab};
use crate::onboarding::{Row, cap};
use crate::settings;
use parliq_core::settings::{OutputStyle, WarmWindow};
use parliq_ipc::{GrantState, ModelAction, ModelAvailability, ModelStage, PermissionAction};
use rune::{TextEdit, Tx};

fn style(s: &str) -> Option<OutputStyle> {
    serde_json::from_value(serde_json::Value::from(s)).ok()
}

fn warm(s: &str) -> Option<WarmWindow> {
    serde_json::from_value(serde_json::Value::from(s)).ok()
}

/// Starts an action step. Unknown steps do nothing (their wait decides).
pub fn start(step: &str, s: &mut Studio, _tx: &mut Tx) {
    let w: Vec<&str> = step.split_whitespace().collect();
    match w.as_slice() {
        ["tab", "settings"] => s.tab = Tab::Settings,
        ["style", bundle, st] => match style(st) {
            Some(v) => settings::set_app_style(s, bundle, v),
            None => tracing::error!(step, "harness: unknown style"),
        },
        ["add-app", id] => {
            s.settings.new_app = TextEdit::new(*id);
            settings::add_app(s);
        }
        ["warm", v] => match warm(v) {
            Some(v) => settings::set_warm(s, v),
            None => tracing::error!(step, "harness: unknown warm window"),
        },
        ["stale"] => s.settings.stale_next = true,
        ["add-frontmost"] => settings::add_frontmost(s),
        ["ask-repair", row] => {
            if let Some(c) = Row::from_slug(row).and_then(Row::capability) {
                settings::ask_repair(s, Some(c));
            }
        }
        ["repair", row] => {
            if let Some(c) = Row::from_slug(row).and_then(Row::capability) {
                settings::repair(s, c);
            }
        }
        ["remove-app", bundle] => settings::remove_app(s, bundle),
        ["allow", row] => {
            if let Some(c) = Row::from_slug(row).and_then(Row::capability) {
                settings::permission(s, c, PermissionAction::Request);
            }
        }
        ["keep", "talk"] => {
            if let Some(o) = s.onboarding.as_mut() {
                o.talk_ok = true;
            }
        }
        ["choose", "warm", v] => {
            if let Some(v) = warm(v) {
                settings::set_warm(s, v);
                if let Some(o) = s.onboarding.as_mut() {
                    o.warm_ok = true;
                }
            }
        }
        ["finish"] => crate::onboarding_view::finish(s),
        ["login", v] => settings::set_login(s, *v == "on"),
        ["choose", "login", v] => {
            if *v == "yes" {
                settings::set_login(s, true);
            }
            if let Some(o) = s.onboarding.as_mut() {
                o.login_ok = true;
            }
        }
        ["details", id] => {
            if let Ok(id) = parliq_core::ModelId::new(*id) {
                settings::toggle_details(s, id);
            }
        }
        ["language", l] => {
            settings::set_language(s, (*l != "auto").then(|| (*l).to_owned()));
        }
        ["hf-link", url] => {
            s.settings.hf_link = TextEdit::new(*url);
            settings::resolve_hf(s);
        }
        ["hf-add", path] => settings::add_hf(s, path),
        ["disk-add", path] => {
            s.settings.disk_path = TextEdit::new(*path);
            settings::import_file(s);
        }
        ["model", what, id] => {
            let Some(v) = s
                .settings
                .models
                .iter()
                .find(|m| m.model.id.as_str() == *id)
                .cloned()
            else {
                tracing::error!(step, "harness: no such model in the list");
                return;
            };
            if *what == "use" {
                settings::use_model(s, v.model.clone());
                return;
            }
            let action = match *what {
                "get" => Some(ModelAction::Download),
                "pause" => Some(ModelAction::Pause),
                "resume" => Some(ModelAction::Resume),
                "verify" => Some(ModelAction::Verify),
                "delete" => Some(ModelAction::Delete),
                "ask-delete" => {
                    settings::ask_delete(s, Some(v.model.id.clone()));
                    None
                }
                _ => None,
            };
            if let Some(a) = action {
                settings::model_action(s, &v, a);
            }
        }
        _ => {}
    }
}

/// A model's state for the `wait model` steps.
fn model_is(s: &Studio, id: &str, what: &str, mb: u64) -> bool {
    let Some(m) = s.settings.models.iter().find(|m| m.model.id.as_str() == id) else {
        return false;
    };
    let progress = s.settings.progress.get(&m.model.id);
    match what {
        "downloading" => progress.is_some_and(|p| {
            p.stage == ModelStage::Downloading && p.completed_bytes.unwrap_or(0) >= mb * 1_000_000
        }),
        "paused" => {
            progress.is_none_or(|p| p.stage == ModelStage::Paused)
                && matches!(m.availability, ModelAvailability::Partial { .. })
        }
        "missing" => progress.is_none() && m.availability == ModelAvailability::Missing,
        "ready" => {
            progress.is_none_or(|p| p.stage == ModelStage::Ready)
                && matches!(m.availability, ModelAvailability::Ready { .. })
        }
        _ => false,
    }
}

/// Whether a step has completed. Action steps complete at once, except writes, which
/// complete when the agent answered (saved or refused).
pub fn done(step: &str, s: &mut Studio) -> bool {
    let w: Vec<&str> = step.split_whitespace().collect();
    let n = |i: usize| w.get(i).and_then(|v| v.parse::<u32>().ok()).unwrap_or(1);
    let p = &s.settings;
    let cur = p.current.as_ref().map(|c| &c.1);
    match w.as_slice() {
        ["style", ..]
        | ["add-app", _]
        | ["warm", _]
        | ["choose", "warm", _]
        | ["remove-app", _] => p.pending.is_none(),
        ["login", _] | ["choose", "login", _] => !p.login_pending,
        ["wait", "login", v] => match *v {
            "on" => p.login == Some(parliq_ipc::LoginItemState::Enabled),
            "off" => p.login == Some(parliq_ipc::LoginItemState::Off),
            _ => p.login.is_some(),
        },
        ["wait", "no-app", bundle] => {
            cur.is_some_and(|c| !c.cleanup.per_app_style.contains_key(*bundle))
        }
        ["wait", "settings"] => cur.is_some(),
        ["wait", "saved", ..] => p.saved >= n(2),
        ["wait", "refused"] => p.refused >= 1,
        ["wait", "conflict"] => p.conflicts >= 1 && p.pending.is_none(),
        ["wait", "app", bundle, st] => {
            cur.is_some_and(|c| c.cleanup.per_app_style.get(*bundle).copied() == style(st))
        }
        ["wait", "warm", v] => cur.is_some_and(|c| Some(c.audio.warm_window) == warm(v)),
        ["wait", "onboarding"] => s.onboarding.is_some() && p.permissions.is_some(),
        ["wait", "unasked", row] => Row::from_slug(row)
            .and_then(Row::capability)
            .and_then(|c| cap(p, c))
            .is_some_and(|v| v.grant == GrantState::NotAsked),
        ["wait", "row", row] => match (Row::from_slug(row), s.onboarding.as_ref()) {
            (Some(r), Some(o)) => o.done(r, p),
            _ => false,
        },
        ["wait", "finished"] => s.onboarding.is_none(),
        ["model", "use", _] => p.pending.is_none(),
        ["language", _] => p.pending.is_none(),
        ["model", ..] => p.confirm_delete.is_some() || !w.contains(&"ask-delete"),
        ["wait", "daily", id] => p
            .models
            .iter()
            .any(|m| m.daily && m.model.id.as_str() == *id),
        ["wait", "language", l] => {
            cur.is_some_and(|c| c.engine.language.as_deref().unwrap_or("auto") == *l)
        }
        ["wait", "listing"] => p.hf_listing.is_some(),
        ["wait", "no-model", id] => {
            !p.models.is_empty() && !p.models.iter().any(|m| m.model.id.as_str() == *id)
        }
        ["wait", "added", ..] => p.added >= n(2),
        ["wait", "add-refused", ..] => p.add_refused >= n(2),
        ["wait", "model", id, what, ..] => model_is(s, id, what, n(4) as u64),
        ["wait", "deleted", ..] => p.deleted >= n(2),
        ["wait", "stale", row] => Row::from_slug(row)
            .and_then(Row::capability)
            .and_then(|c| cap(p, c))
            .is_some_and(|v| v.possibly_stale && v.repair.is_some()),
        ["wait", "repairs", ..] => p.repairs >= n(2),
        ["wait", "meter", ..] => {
            matches!(p.meter.state, crate::settings::MeterState::On(_))
                && p.meter.reports >= 3
                && u32::from(p.meter.max_peak) >= n(2)
        }
        ["wait", "meter-off"] => p.meter.state == crate::settings::MeterState::Off,
        ["wait", "refused", _] => p.refused >= n(2),
        // "try it" shows the take's final text (not its pending first commit).
        ["wait", "text"] => s
            .onboarding
            .as_ref()
            .and_then(|o| o.try_text.as_ref())
            .is_some_and(|t| !t.final_text.is_empty()),
        _ => true,
    }
}
