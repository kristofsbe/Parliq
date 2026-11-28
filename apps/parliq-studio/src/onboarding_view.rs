//! Studio › Onboarding elements (13 §3.3.6): `PARLIQ · setup  [step N of 8]` and eight
//! rows `[✓] 01  microphone  granted  …`. A row ticks with a 120 ms inverse flash; no
//! confetti. The dithered hatching scene is the ui-assets work; until it lands the header
//! keeps its place with the mono `░▒▓` band.

use crate::app::{Studio, Tab};
use crate::onboarding::{Onboarding, Row, cap, grant_word};
use crate::settings::{self, Notice, SettingsPane};
use crate::settings_view::{SCROLL_FADE, choices, key_choices, model_name, model_state};
use crate::view::{BODY, Ink, UI, button, mono};
use parliq_core::settings::{KeyName, WarmWindow};
use parliq_ipc::{GrantState, ModelAction, ModelAvailability, PermissionAction};
use rune::{El, ScrollSpec, col, el, row, rule, text, text_input};

/// Display: Space Grotesk 28/32, 600 (13 §5.4).
const DISPLAY: rune::TextStyle = rune::TextStyle::new(28.0, 600.0)
    .family(rune::Family::Named(parliq_core::design::fonts::SANS))
    .lh(32.0);

pub fn onboarding(s: &Studio, ink: Ink) -> El {
    let Some(o) = &s.onboarding else {
        return el();
    };
    let p = &s.settings;
    let step = o.step(p);
    let step_line = if step > Row::ALL.len() {
        "[all set]".to_owned()
    } else {
        format!("[step {step} of {}]", Row::ALL.len())
    };
    let mut c = col().w_full().max_w(720.0).gap(10.0).pb(32.0);
    // screen review 2026-11-28 #18: real Piq egg pixel sprite instead of `░▒▓` placeholder.
    let egg_frame = egg_stage(s);
    let mut head_left = row().gap(10.0).center_y();
    if let Some(px) = crate::polly::egg_sprite(egg_frame) {
        head_left = head_left.child(el().key("onb-piq-egg").size(36.0, 36.0).pixels(px));
    }
    head_left = head_left.child(
        text("PARLIQ · setup")
            .font(DISPLAY)
            .color(ink.fg)
            .single_line(),
    );
    c = c.child(
        row()
            .w_full()
            .center_y()
            .justify_between()
            .child(head_left)
            .child(mono(step_line, ink.fg).key("onboarding-step")),
    );
    c = c.child(rule(1.0, ink.rule));
    if s.link.setup().is_none() {
        c = c.child(mono(
            "! the agent isn't connected: permissions and the model come from Parliq itself",
            ink.fg,
        ));
    }
    for r in Row::ALL {
        c = c.child(row_el(s, o, p, r, ink));
    }
    // The footer stays below the scrolling list, so `finish later` and `something stuck?`
    // are reachable however tall the rows grow (a repair confirmation, the try-it text).
    let mut foot = col().w_full().max_w(720.0).gap(10.0).pt(8.0);
    if let Some(Notice::Err(t)) = &p.notice {
        foot = foot.child(mono(t.clone(), ink.fg).wrap().key("onboarding-notice"));
    }
    let complete = o.complete(p);
    if !complete {
        // 13 §3.3.6: `something stuck? → [fix stale permissions]`.
        foot = foot.child(
            row()
                .gap(8.0)
                .center_y()
                .child(mono("something stuck? →", ink.muted))
                .child(
                    button("onb-fix-stale", "?", "fix stale permissions", ink).on_press(
                        |s: &mut Studio| s.settings.reveal_repair = !s.settings.reveal_repair,
                    ),
                ),
        );
    }
    foot = foot.child(rule(1.0, ink.rule));
    foot = foot.child(
        row()
            .gap(8.0)
            .center_y()
            .child(
                button(
                    "onboarding-done",
                    "↵",
                    if complete { "done" } else { "finish later" },
                    ink,
                )
                .on_press(finish),
            )
            .child(mono(
                if complete {
                    "everything is set: hold your talk key in any app"
                } else {
                    "rows left open stay in Settings › Permissions and Model"
                },
                ink.muted,
            )),
    );
    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(16.0)
        .child(
            col()
                .key("onboarding")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .scroll_edge_fade(SCROLL_FADE)
                .scroll_margin(SCROLL_FADE)
                .child(c),
        )
        .child(foot.key("onboarding-foot"))
}

/// `done` / `finish later`: back to the tabs (History).
pub fn finish(s: &mut Studio) {
    let complete = s
        .onboarding
        .as_ref()
        .is_some_and(|o| o.complete(&s.settings));
    tracing::info!(complete, "onboarding finished");
    s.onboarding = None;
    s.tab = Tab::History;
}

fn row_el(s: &Studio, o: &Onboarding, p: &SettingsPane, r: Row, ink: Ink) -> El {
    let done = o.done(r, p);
    let flash = o.flashing(r);
    let (fg, muted) = if flash {
        (ink.bg, ink.bg)
    } else {
        (ink.fg, ink.muted)
    };
    let tick = if done {
        "[✓]"
    } else if o.skipped.contains(&r) {
        "[–]"
    } else {
        "[ ]"
    };
    let (state, actions, help) = detail(s, o, p, r, ink);
    // screen review 2026-11-28 #3: invert only the left status strip during the 120 ms tick
    // flash so action buttons and the prompt/input field beneath stay legible.
    let strip = row()
        .gap(10.0)
        .center_y()
        .px(4.0)
        .py(2.0)
        .child(mono(tick, fg).w(28.0).key(format!("onb-tick-{}", r.slug())))
        .child(mono(format!("{:02}", r.number()), muted).w(20.0))
        .child(text(r.title()).font(UI).color(fg).single_line().w(140.0))
        .child(
            mono(state, fg)
                .w(120.0)
                .key(format!("onb-state-{}", r.slug())),
        );
    let strip = if flash { strip.fill(ink.fg) } else { strip };
    let head = row()
        .w_full()
        .gap(10.0)
        .center_y()
        .child(strip)
        .child(actions.grow(1.0).min_w(0.0));
    let mut c = col()
        .key(format!("onb-{}", r.slug()))
        .w_full()
        .gap(4.0)
        .py(4.0)
        .child(head);
    // 13 §5.5: wrapped notes keep the pane's padding; nothing runs past the edge.
    for h in help {
        c = c.child(
            row()
                .w_full()
                .pl(28.0 + 20.0 + 20.0)
                .pr(16.0)
                .child(h.grow(1.0).min_w(0.0)),
        );
    }
    c
}

/// A row's state word, its controls and the lines under it.
fn detail(s: &Studio, o: &Onboarding, p: &SettingsPane, r: Row, ink: Ink) -> (String, El, Vec<El>) {
    let skip = |r: Row| {
        button(&format!("onb-skip-{}", r.slug()), "→", "skip", ink).on_press(
            move |s: &mut Studio| {
                if let Some(o) = s.onboarding.as_mut() {
                    o.skipped.insert(r);
                }
            },
        )
    };
    let mut actions = row().gap(8.0).center_y();
    let mut help = Vec::new();
    let state = match r {
        Row::Microphone | Row::Accessibility | Row::InputMonitoring => {
            let c = r
                .capability()
                .unwrap_or(parliq_ipc::PermissionCapability::Microphone);
            let v = cap(p, c);
            let repair = crate::settings_view::repair_button(s, c, "onb", ink);
            if let Some(b) = repair.filter(|_| !o.done(r, p)) {
                // 13 §2.10: a possibly stale grant offers `[repair…]` instead.
                actions = actions.child(b).child(skip(r));
            } else if p.confirm_repair == Some(c) {
                // The confirmation below holds the choice.
            } else if !o.done(r, p) {
                match v.map(|v| v.grant) {
                    Some(GrantState::Denied | GrantState::Restricted) => {
                        actions = actions.child(
                            button(&format!("onb-open-{}", r.slug()), "↗", "open settings", ink)
                                .on_press(move |s: &mut Studio| {
                                    settings::permission(s, c, PermissionAction::OpenSettings)
                                }),
                        );
                    }
                    _ => {
                        actions = actions.child(
                            button(&format!("onb-allow-{}", r.slug()), "↵", "allow", ink).on_press(
                                move |s: &mut Studio| {
                                    settings::permission(s, c, PermissionAction::Request)
                                },
                            ),
                        );
                    }
                }
                actions = actions.child(skip(r));
            }
            // 13 §2.10 step 1: a level meter for the chosen device once the mic is granted.
            let metering = r == Row::Microphone && o.meter_wanted(p);
            if metering {
                actions = actions.child(crate::settings_view::meter(&p.meter, ink));
            }
            let line = match r {
                Row::Microphone => "parliq hears you only while you hold the key",
                Row::Accessibility => "lets parliq paste and read the caret context",
                _ => "lets parliq hear the talk key in every app",
            };
            help.push(mono(line, ink.muted));
            if metering {
                help.push(
                    mono(
                        "the meter opens the mic only during setup, until try it · it never starts the warm window",
                        ink.muted,
                    )
                    .wrap(),
                );
            }
            if r == Row::InputMonitoring {
                let tap = cap(p, parliq_ipc::PermissionCapability::ActiveTap);
                let unasked = cap(p, c).is_some_and(|v| v.grant == GrantState::NotAsked);
                if o.done(r, p) && !cap(p, c).is_some_and(|v| v.ok()) {
                    help.push(mono(
                        "not needed on this macOS: the talk-key tap works",
                        ink.muted,
                    ));
                } else if !unasked
                    && let Some(t) = tap.filter(|t| !t.ok())
                    && let Some(reason) = t.reason.as_deref().filter(|s| !s.is_empty())
                {
                    help.push(mono(format!("talk-key tap: {reason}"), ink.muted));
                }
            }
            if let Some(v) = v.filter(|v| {
                v.possibly_stale
                    || v.reason
                        .as_deref()
                        .is_some_and(|r| r.starts_with("reset ("))
            }) {
                help.push(mono(v.reason.clone().unwrap_or_default(), ink.fg).wrap());
            } else if v.is_some_and(|v| v.grant == GrantState::Denied) {
                help.push(mono(
                    "turn parliq on in System Settings › Privacy & Security, then come back",
                    ink.muted,
                ));
            }
            if let Some(confirm) = crate::settings_view::repair_confirm(s, c, ink) {
                help.push(confirm);
            }
            grant_word(v).to_owned()
        }
        Row::TalkKey => {
            let key = p.shown().input.talk_key.key;
            let field = text_input(&o.conflict_field, UI)
                .key("onb-conflict")
                .single_line()
                .on_edit(|s: &mut Studio| match s.onboarding.as_mut() {
                    Some(o) => &mut o.conflict_field,
                    // Never shown without onboarding; the settings field is a harmless sink.
                    None => &mut s.settings.new_app,
                })
                .w(90.0)
                .px(6.0)
                .py(3.0)
                .border(1.0, ink.border)
                .color(ink.fg)
                .caret(ink.accent, ink.fg.alpha(0.22))
                .placeholder("{ [ |", ink.muted)
                .label("Type { [ | here");
            if !o.talk_ok {
                actions =
                    actions
                        .child(field)
                        .child(button("onb-talk-keep", "↵", "keep", ink).on_press(
                            |s: &mut Studio| {
                                if let Some(o) = s.onboarding.as_mut() {
                                    o.talk_ok = true;
                                }
                            },
                        ));
            }
            actions = actions.child(key_choices(
                "onb-key",
                &[
                    (KeyName::RightOption, "right", "⌥"),
                    (KeyName::RightCommand, "right", "⌘"),
                    (KeyName::RightCtrl, "right", "⌃"),
                ],
                key,
                ink,
                |s, k| {
                    settings::set_talk_key(s, k);
                    if let Some(o) = s.onboarding.as_mut() {
                        o.talk_ok = true;
                    }
                },
            ));
            help.push(mono(
                "type { [ | the way you normally do. if that takes right ⌥, pick another key",
                ink.muted,
            ));
            key_name(key).to_owned()
        }
        Row::WarmMic => {
            let w = p.shown().audio.warm_window;
            actions = actions.child(choices(
                "onb-warm",
                &[
                    (WarmWindow::Secs120, "2 min after dictating"),
                    (WarmWindow::Always, "always"),
                    (WarmWindow::Off, "off"),
                ],
                w,
                ink,
                |s, v| {
                    settings::set_warm(s, v);
                    if let Some(o) = s.onboarding.as_mut() {
                        o.warm_ok = true;
                    }
                },
            ));
            help.push(mono(
                "keeps the mic open after you dictate, so your first word is never cut.",
                ink.muted,
            ));
            help.push(mono(
                "macOS shows the orange mic dot while it's open. nothing is recorded or saved until you hold the key. skipped while a bluetooth mic is the input.",
                ink.muted,
            ).wrap());
            if o.warm_ok { "chosen" } else { "choose" }.to_owned()
        }
        Row::Model => {
            let daily = p.models.iter().find(|m| m.daily);
            match daily {
                None => "checking…".to_owned(),
                Some(m) => {
                    let ready = matches!(m.availability, ModelAvailability::Ready { .. });
                    let working = p.progress.contains_key(&m.model.id)
                        || matches!(m.availability, ModelAvailability::Busy);
                    if !ready && !working {
                        let v = m.clone();
                        actions = actions
                            .child(button("onb-model-get", "↓", "get", ink).on_press(
                                move |s: &mut Studio| {
                                    settings::model_action(s, &v, ModelAction::Download)
                                },
                            ))
                            .child(skip(r));
                    }
                    help.push(mono(
                        format!(
                            "{} · {} MB · pinned download, every file SHA-256 checked",
                            model_name(m),
                            m.bytes / 1_000_000
                        ),
                        ink.muted,
                    ));
                    if working {
                        help.push(mono(egg(s, m), ink.fg).key("onb-egg"));
                    }
                    model_state(s, m)
                }
            }
        }
        Row::Login => {
            let (state, a) = login_detail(o, p, actions, &mut help, ink);
            actions = a;
            state
        }
        Row::TryIt => {
            let key = key_name(p.shown().input.talk_key.key);
            help.push(mono(
                format!("hold {key}, wait for the bubble to fill, and say:"),
                ink.muted,
            ));
            help.push(
                text("“omarchy runs on the mbp-m1, not the mini”")
                    .font(BODY)
                    .color(ink.fg)
                    .wrap(),
            );
            help.push(
                text_input(&o.try_field, BODY)
                    .key("onb-try")
                    .on_edit(|s: &mut Studio| match s.onboarding.as_mut() {
                        Some(o) => &mut o.try_field,
                        None => &mut s.settings.new_app,
                    })
                    .w(520.0)
                    .min_h(44.0)
                    .px(8.0)
                    .py(6.0)
                    .border(1.0, ink.border)
                    .color(ink.fg)
                    .caret(ink.accent, ink.fg.alpha(0.22))
                    .placeholder("hold the talk key and speak here", ink.muted)
                    .label("Try it here"),
            );
            if let Some(t) = o.try_text.as_ref().filter(|t| !t.final_text.is_empty()) {
                help.push(
                    row()
                        .gap(16.0)
                        .items_start()
                        .key("onb-try-text")
                        .child(
                            col()
                                .gap(2.0)
                                .w(250.0)
                                .child(mono("RAW", ink.muted))
                                .child(text(t.raw.clone()).font(BODY).color(ink.fg).wrap()),
                        )
                        .child(
                            col()
                                .gap(2.0)
                                .w(250.0)
                                .child(mono("FINAL", ink.muted))
                                .child(text(t.final_text.clone()).font(BODY).color(ink.fg).wrap()),
                        ),
                );
                help.push(mono(t.outcome.clone(), ink.muted));
                if !t.final_text.to_lowercase().contains("omarchy") {
                    let take = o.try_take;
                    let mut hint = row()
                        .gap(8.0)
                        .center_y()
                        .flex_wrap()
                        .child(mono("\"omarchy\" came out different:", ink.muted));
                    if let Some(take) = take {
                        hint = hint.child(
                            button("onb-teach-omarchy", "T", "teach this", ink).on_press_tx(
                                move |s: &mut Studio, tx| {
                                    s.open_teach_with(take, "", "Omarchy");
                                    tx.focus("vocab-heard", true);
                                },
                            ),
                        );
                    }
                    help.push(hint);
                }
            } else if !o.done(r, p) {
                actions = actions.child(skip(r));
            }
            if o.done(r, p) {
                "done"
            } else if o.try_take.is_some() {
                "finishing…"
            } else {
                "waiting"
            }
            .to_owned()
        }
    };
    (state, actions, help)
}

/// The last row (ADR-106): open Parliq at login, asked once. Either answer settles it.
fn login_detail(
    o: &Onboarding,
    p: &SettingsPane,
    actions: El,
    help: &mut Vec<El>,
    ink: Ink,
) -> (String, El) {
    let on = p.login == Some(parliq_ipc::LoginItemState::Enabled);
    let current = if o.login_ok || on { Some(on) } else { None };
    let actions = actions.child(choices(
        "onb-login",
        &[(Some(true), "yes, open at login"), (Some(false), "not now")],
        current,
        ink,
        |s, v| {
            if let Some(on) = v {
                settings::set_login(s, on);
            }
            if let Some(o) = s.onboarding.as_mut() {
                o.login_ok = true;
            }
        },
    ));
    help.push(mono(
        "parliq starts in the menu bar when you log in, so the talk key always works. change it any time in settings › general",
        ink.muted,
    ).wrap());
    if p.login.is_some_and(|l| {
        l != parliq_ipc::LoginItemState::Off && l != parliq_ipc::LoginItemState::Enabled
    }) {
        help.push(mono(settings::login_word(p.login), ink.fg).wrap());
    }
    let state = match (current, p.login_pending) {
        (_, true) => "saving…",
        (Some(true), _) => "on",
        (Some(false), _) => "not now",
        (None, _) => "choose",
    };
    (state.to_owned(), actions)
}

fn key_name(k: KeyName) -> &'static str {
    match k {
        KeyName::RightOption => "right ⌥",
        KeyName::RightCommand => "right ⌘",
        KeyName::RightCtrl => "right ⌃",
        KeyName::RightShift => "right ⇧",
    }
}

/// Which frame of Piq's `EGG` sprite (`0..4`: whole, hairline crack, wider crack, hatched)
/// to show in the onboarding header (13 §2.10 step 5).
fn egg_stage(s: &Studio) -> usize {
    let Some(m) = s.settings.models.iter().find(|m| m.daily) else {
        return 0;
    };
    if matches!(m.availability, ModelAvailability::Ready { .. }) {
        return 3;
    }
    let pct = s
        .settings
        .progress
        .get(&m.model.id)
        .and_then(|p| Some(p.completed_bytes? * 100 / p.total_bytes.filter(|t| *t > 0)?))
        .unwrap_or(0);
    match pct {
        0..33 => 0,
        33..66 => 1,
        66..100 => 2,
        _ => 3,
    }
}

/// The egg cracks at 33/66/100 % (13 §2.10 step 5).
fn egg(s: &Studio, m: &parliq_ipc::ModelView) -> String {
    let pct = s
        .settings
        .progress
        .get(&m.model.id)
        .and_then(|p| Some(p.completed_bytes? * 100 / p.total_bytes.filter(|t| *t > 0)?))
        .unwrap_or(0);
    let shell = match pct {
        0..33 => "( )",
        33..66 => "(\\)",
        66..100 => "(\\/)",
        _ => "<·>",
    };
    let filled = (pct as usize).min(100) / 4;
    format!(
        "{shell} [{}{}] {pct}%",
        "█".repeat(filled),
        "░".repeat(25 - filled)
    )
}
