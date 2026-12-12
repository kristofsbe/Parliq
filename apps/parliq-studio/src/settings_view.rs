//! Studio › Settings elements (13 §3.3.4): plain forms, mono rule headers, one control per
//! line, labels in Departure Mono 11 and values in Space Grotesk 13. Only settings the
//! agent honours today are editable; every change goes through `settings::edit`.

use crate::app::Studio;
use crate::onboarding::grant_word;
use crate::settings::{self, Notice};
use crate::view::{Ink, LABEL_W, UI, button, label, mono, section};
use parliq_core::settings::{
    Destination, DeviceSelection, KeyName, ListsSetting, OutputStyle, RetentionPeriod, Sounds,
    WarmDwell, WarmWindow,
};
use parliq_ipc::{
    LoginItemState, ModelAction, ModelAvailability, ModelStage, ModelView, PermissionAction,
    PermissionCapability,
};
use rune::{El, ScrollSpec, col, row, text, text_input};
use std::rc::Rc;

/// One choice in a row of options: the chosen one is inverse (13 §3.3.1 selection).
pub(crate) fn chip(key: String, text_: &str, on: bool, ink: Ink) -> El {
    let el = row()
        .key(key)
        .h(22.0)
        .px(8.0)
        .center_y()
        .border(1.0, ink.border)
        .role("radio")
        .label(text_)
        .child(
            text(text_.to_owned())
                .font(UI)
                .color(if on { ink.bg } else { ink.fg })
                .single_line(),
        );
    if on {
        el.fill(ink.fg)
    } else {
        el.hover(ink.hover)
    }
}

/// `label  (•) a  ( ) b  ( ) c`: a row of exclusive options.
pub(crate) fn choices<T: Copy + PartialEq + 'static>(
    key: &str,
    options: &[(T, &str)],
    current: T,
    ink: Ink,
    on: impl Fn(&mut Studio, T) + 'static,
) -> El {
    let on = Rc::new(on);
    let mut r = row().gap(6.0).center_y().flex_wrap();
    for (i, (v, name)) in options.iter().enumerate() {
        let (v, f) = (*v, on.clone());
        r = r.child(
            chip(format!("{key}-{i}"), name, v == current, ink)
                .on_press(move |s: &mut Studio| f(s, v)),
        );
    }
    r
}

/// Exclusive key-name chips with the modifier glyph rendered in `MONO_11` (`Parliq Glyphs`)
/// so `⌃` draws as U+2303 instead of Space Grotesk's caret fallback (screen review 2026-11-28 #18).
pub(crate) fn key_choices<T: Copy + PartialEq + 'static>(
    key: &str,
    options: &[(T, &str, &str)],
    current: T,
    ink: Ink,
    on: impl Fn(&mut Studio, T) + 'static,
) -> El {
    let on = Rc::new(on);
    let mut r = row().gap(6.0).center_y().flex_wrap();
    for (i, (v, prefix, glyph)) in options.iter().enumerate() {
        let (v, f) = (*v, on.clone());
        let active = v == current;
        let fg = if active { ink.bg } else { ink.fg };
        let el = row()
            .key(format!("{key}-{i}"))
            .h(22.0)
            .px(8.0)
            .gap(4.0)
            .center_y()
            .border(1.0, ink.border)
            .role("radio")
            .label(format!("{prefix} {glyph}"))
            .child(text((*prefix).to_owned()).font(UI).color(fg).single_line())
            .child(mono(*glyph, fg))
            .on_press(move |s: &mut Studio| f(s, v));
        r = r.child(if active {
            el.fill(ink.fg)
        } else {
            el.hover(ink.hover)
        });
    }
    r
}

fn line(name: &str, content: El, ink: Ink) -> El {
    row()
        .w_full()
        .gap(8.0)
        .items_start()
        .child(label(name, ink).pt(4.0))
        .child(content.grow(1.0).min_w(0.0))
}

pub(crate) const WARM_MIC_NOTE: &str = "a warm mic buffers audio in memory. macOS shows an orange dot. your next take can include up to 300 ms before you press the key.";

fn note(s: impl Into<String>, ink: Ink) -> El {
    mono(s, ink.muted).wrap().pl(LABEL_W + 8.0)
}

pub fn settings(s: &Studio, ink: Ink) -> El {
    let p = &s.settings;
    let cur = p.shown();
    let mut c = col().w_full().gap(10.0).pb(32.0);
    let status = match (&p.current, s.link.setup().is_some()) {
        (Some((rev, _)), _) => format!("settings r{}", rev.get()),
        (None, true) => "loading settings…".into(),
        (None, false) => {
            "read-only: settings change through the agent, which isn't connected".into()
        }
    };
    // screen review 2026-11-28 #6: keep the header, section jump links and notice pinned
    // above the scroll viewport so action feedback is visible from any section (e.g. Model).
    let mut head = col().w_full().gap(6.0).pb(8.0).child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(section("settings", ink).grow(1.0))
            .child(mono(status, ink.muted).key("settings-status")),
    );
    let mut jumps = row().w_full().gap(6.0).center_y().flex_wrap();
    for (slug, label_) in [
        ("general", "general"),
        ("talk-key", "talk key"),
        ("microphone", "microphone"),
        ("model", "model"),
        ("output", "output"),
        ("cleanup", "cleanup"),
        ("retention", "retention"),
        ("permissions", "permissions"),
        ("advanced", "advanced"),
    ] {
        let target = format!("sec-{slug}");
        jumps = jumps.child(
            row()
                .key(format!("jump-{slug}"))
                .h(20.0)
                .px(6.0)
                .center_y()
                .border(1.0, ink.rule)
                .hover(ink.hover)
                .role("button")
                .label(format!("Jump to {label_}"))
                .child(mono(label_, ink.muted))
                .on_press_tx(move |_s: &mut Studio, tx| {
                    tx.scroll_into_view_in("settings", target.clone());
                }),
        );
    }
    head = head.child(jumps);
    if let Some(n) = &p.notice {
        let (t, color) = match n {
            Notice::Ok(t) => (t.clone(), ink.muted),
            Notice::Err(t) => (t.clone(), ink.fg),
        };
        head = head.child(mono(t, color).wrap().key("settings-notice"));
    } else if let Some(w) = &p.pending {
        head = head.child(mono(format!("{w}: saving…"), ink.muted).key("settings-notice"));
    }

    // ── general
    c = c.child(section("general", ink).key("sec-general"));
    let login_on = matches!(
        p.login,
        Some(LoginItemState::Enabled | LoginItemState::RequiresApproval)
    );
    c = c.child(line(
        "OPEN AT LOGIN",
        choices(
            "login",
            &[(false, "off"), (true, "on")],
            login_on,
            ink,
            settings::set_login,
        ),
        ink,
    ));
    c = c.child(
        note(
            if p.login_pending {
                "saving…"
            } else {
                settings::login_word(p.login)
            },
            ink,
        )
        .key("login-state"),
    );

    // ── talk key
    c = c.child(section("talk key", ink).key("sec-talk-key"));
    c = c.child(line(
        "KEY",
        key_choices(
            "key",
            &[
                (KeyName::RightOption, "right", "⌥"),
                (KeyName::RightCommand, "right", "⌘"),
                (KeyName::RightCtrl, "right", "⌃"),
                (KeyName::RightShift, "right", "⇧"),
            ],
            cur.input.talk_key.key,
            ink,
            settings::set_talk_key,
        ),
        ink,
    ));
    c = c.child(line(
        "HOLD",
        choices(
            "hold",
            &[
                (200u32, "200 ms"),
                (300, "300 ms"),
                (400, "400 ms"),
                (500, "500 ms"),
            ],
            cur.input.hold_ms,
            ink,
            |s, v| settings::set_input(s, "hold threshold", |i| i.hold_ms = v),
        ),
        ink,
    ));
    c = c.child(line(
        "DOUBLE TAP",
        choices(
            "dtap",
            &[(250u32, "250 ms"), (350, "350 ms"), (500, "500 ms")],
            cur.input.double_tap_ms,
            ink,
            |s, v| settings::set_input(s, "latch double-tap window", |i| i.double_tap_ms = v),
        ),
        ink,
    ));

    // ── microphone
    c = c.child(section("microphone", ink).key("sec-microphone"));
    let chosen = match &cur.audio.device {
        DeviceSelection::Explicit { uid } => Some(uid.clone()),
        DeviceSelection::SystemDefault { .. } => None,
    };
    let mut devs = col().gap(4.0).items_start().key("devices");
    devs = devs.child(
        chip(
            "dev-default".into(),
            "system default",
            chosen.is_none(),
            ink,
        )
        .on_press(|s: &mut Studio| settings::set_device(s, None)),
    );
    for (i, d) in p.devices.iter().enumerate() {
        let uid = d.uid.clone();
        let bt = if d.bluetooth { " · bluetooth" } else { "" };
        let name = format!("{}{bt}", d.name);
        devs = devs.child(
            chip(
                format!("dev-{i}"),
                &name,
                chosen.as_deref() == Some(&d.uid),
                ink,
            )
            .on_press(move |s: &mut Studio| settings::set_device(s, Some(uid.clone()))),
        );
    }
    c = c.child(line("DEVICE", devs, ink));
    c = c.child(line("LEVEL", meter(&p.meter, ink), ink));
    c = c.child(note(
        "the meter opens the mic only while settings is open · it never starts the warm window",
        ink,
    ));
    c = c.child(line(
        "WARM MIC",
        choices(
            "warm",
            &[
                (WarmWindow::Off, "off"),
                (WarmWindow::Secs120, "2 min"),
                (WarmWindow::Always, "always"),
            ],
            cur.audio.warm_window,
            ink,
            settings::set_warm,
        ),
        ink,
    ));
    let warm_note = if p.device().is_some_and(|d| d.bluetooth) {
        "skipped: bluetooth mic"
    } else {
        WARM_MIC_NOTE
    };
    c = c.child(note(warm_note, ink).key("warm-note"));

    // ── model
    c = c.child(section("model", ink).key("sec-model"));
    c = model_head(s, &cur, c, ink);
    c = c.child(add_panel(s, ink));
    if p.models.is_empty() {
        c = c.child(note("no catalogue yet", ink));
    }
    // The model in use, then what's on disk (installed, partial, working) and the user's
    // adds, then the rest of the catalogue: an add or a download stays in view at the top
    // of a long list (ADR-111). Agent order within each group.
    let rank = |m: &ModelView| {
        let on_disk = !matches!(m.availability, ModelAvailability::Missing)
            || s.settings.progress.contains_key(&m.model.id);
        if m.daily {
            0
        } else if on_disk || m.added.is_some() {
            1
        } else {
            2
        }
    };
    let mut order: Vec<&ModelView> = p.models.iter().collect();
    order.sort_by_key(|m| rank(m));
    for (i, m) in order.into_iter().enumerate() {
        c = c.child(model_row(s, i, m, ink));
    }
    let dwell: Option<u32> = match cur.engine.warm_dwell {
        WarmDwell::Ms(ms) => Some(ms),
        WarmDwell::KeepHot => None,
    };
    c = c.child(line(
        "UNLOAD AFTER",
        choices(
            "dwell",
            &[
                (Some(60_000u32), "1 min"),
                (Some(180_000), "3 min"),
                (Some(300_000), "5 min"),
                (Some(600_000), "10 min"),
                (Some(1_800_000), "30 min"),
                (None, "keep hot"),
            ],
            dwell,
            ink,
            |s, v| {
                settings::edit_engine(s, "unload after idle", |e| {
                    e.warm_dwell = v.map_or(WarmDwell::KeepHot, WarmDwell::Ms);
                })
            },
        ),
        ink,
    ));

    // ── output
    c = c.child(section("output", ink).key("sec-output"));
    c = c.child(line(
        "DEFAULT",
        choices(
            "dest",
            &[
                (Destination::Paste, "paste"),
                (Destination::Editor, "editor"),
            ],
            cur.output.destination,
            ink,
            |s, v| settings::edit_output(s, "output", |o| o.destination = v),
        ),
        ink,
    ));
    c = c.child(line(
        "SOUNDS",
        choices(
            "sounds",
            &[
                (Sounds::Off, "off"),
                (Sounds::StopAndCancel, "stop + cancel"),
            ],
            cur.output.sounds,
            ink,
            |s, v| settings::edit_output(s, "sounds", |o| o.sounds = v),
        ),
        ink,
    ));

    // ── cleanup
    c = c.child(section("cleanup", ink).key("sec-cleanup"));
    let styles = [
        (OutputStyle::Light, "light"),
        (OutputStyle::AsIType, "as I type"),
        (OutputStyle::Verbatim, "verbatim"),
    ];
    c = c.child(line(
        "STYLE",
        choices("style", &styles, cur.cleanup.default_style, ink, |s, v| {
            settings::set_cleanup(s, "default style", |c| c.default_style = v)
        }),
        ink,
    ));
    let auto = format!(
        "by style ({})",
        lists_name(ListsSetting::default_for(cur.cleanup.default_style))
    );
    c = c.child(line(
        "LISTS",
        choices(
            "lists",
            &[
                (None, auto.as_str()),
                (Some(ListsSetting::Off), "off"),
                (Some(ListsSetting::Labels), "labels"),
                (Some(ListsSetting::LabelsCommands), "labels+commands"),
            ],
            cur.cleanup.lists,
            ink,
            |s, v| settings::set_cleanup(s, "lists", |c| c.lists = v),
        ),
        ink,
    ));
    c = c.child(line(
        "HELD BADGE",
        choices(
            "held",
            &[(true, "show"), (false, "hide")],
            cur.cleanup.show_held_badge,
            ink,
            |s, v| settings::set_cleanup(s, "held-back badge", |c| c.show_held_badge = v),
        ),
        ink,
    ));
    let mut apps = col().gap(4.0).key("apps");
    for (i, (bundle, style)) in cur.cleanup.per_app_style.iter().enumerate() {
        let b = bundle.clone();
        let rm = bundle.clone();
        apps = apps.child(
            row()
                .key(format!("app-{bundle}"))
                .gap(8.0)
                .center_y()
                .child(
                    text(bundle.clone())
                        .font(UI)
                        .color(ink.fg)
                        .single_line()
                        .truncate()
                        .w(260.0),
                )
                .child(choices(
                    &format!("app{i}"),
                    &styles,
                    *style,
                    ink,
                    move |s, v| settings::set_app_style(s, &b, v),
                ))
                .child(
                    button(&format!("app-rm-{i}"), "−", "remove", ink)
                        .on_press(move |s: &mut Studio| settings::remove_app(s, &rm)),
                ),
        );
    }
    let add = text_input(&p.new_app, UI)
        .key("new-app")
        .single_line()
        .on_edit(|s: &mut Studio| &mut s.settings.new_app)
        .w(260.0)
        .px(8.0)
        .py(4.0)
        .border(1.0, ink.border)
        .color(ink.fg)
        .caret(ink.accent, ink.fg.alpha(0.22))
        .placeholder("com.example.App", ink.muted)
        .label("Bundle ID to add");
    apps = apps.child(
        row()
            .gap(8.0)
            .center_y()
            .child(add)
            .child(button("app-add", "+", "add as I type", ink).on_press(settings::add_app))
            .child(
                button("app-front", "+", "frontmost app", ink).on_press(settings::add_frontmost),
            ),
    );
    c = c.child(line("PER APP", apps, ink));
    c = c.child(note(
        "exact bundle IDs only · frontmost app = the app you were in before studio · read at key-down into the take's settings",
        ink,
    ));

    // ── retention
    c = c.child(section("retention", ink).key("sec-retention"));
    let periods = |extra_week: bool| {
        let mut v = Vec::new();
        if extra_week {
            v.push((RetentionPeriod::Days(7), "7 d"));
        }
        v.extend([
            (RetentionPeriod::Days(30), "30 d"),
            (RetentionPeriod::Days(90), "90 d"),
            (RetentionPeriod::Days(180), "180 d"),
            (RetentionPeriod::Days(365), "365 d"),
            (RetentionPeriod::Forever, "forever"),
        ]);
        v
    };
    c = c.child(line(
        "TEXT",
        choices(
            "ret-text",
            &periods(false),
            cur.retention.text,
            ink,
            |s, v| settings::edit_retention(s, "text retention", |r| r.text = v),
        ),
        ink,
    ));
    c = c.child(line(
        "AUDIO",
        choices(
            "ret-audio",
            &periods(true),
            cur.retention.audio,
            ink,
            |s, v| settings::edit_retention(s, "audio retention", |r| r.audio = v),
        ),
        ink,
    ));
    c = c.child(note(
        "bench-pinned takes keep text and audio · cancelled takes go after 24 h",
        ink,
    ));

    // ── permissions
    c = c.child(section("permissions", ink).key("sec-permissions"));
    for cap in PermissionCapability::ALL {
        let v = p.permissions.as_ref().and_then(|x| x.get(cap));
        let name = match cap {
            PermissionCapability::Microphone => "MICROPHONE",
            PermissionCapability::Ax => "ACCESSIBILITY",
            PermissionCapability::Listen => "INPUT MON.",
            PermissionCapability::ActiveTap => "ACTIVE TAP",
            PermissionCapability::Post => "POST EVENTS",
        };
        let mut r = row().gap(8.0).center_y().flex_wrap().child(
            mono(grant_word(v), ink.fg)
                .w(90.0)
                .key(format!("perm-{cap:?}")),
        );
        if let Some(reason) = v.and_then(|v| v.reason.clone()) {
            r = r.child(mono(reason, ink.muted).wrap().min_w(0.0));
        }
        let failing = !v.is_some_and(|v| v.ok());
        if let Some(b) = repair_button(s, cap, "perm", ink) {
            r = r.child(b);
        } else if cap != PermissionCapability::ActiveTap && failing {
            r = r.child(
                button(&format!("perm-open-{cap:?}"), "↗", "open settings", ink).on_press(
                    move |s: &mut Studio| {
                        settings::permission(s, cap, PermissionAction::OpenSettings)
                    },
                ),
            );
        }
        c = c.child(line(name, r, ink));
        if let Some(confirm) = repair_confirm(s, cap, ink) {
            c = c.child(
                row()
                    .w_full()
                    .pl(LABEL_W + 8.0)
                    .pr(12.0)
                    .child(confirm.grow(1.0).min_w(0.0)),
            );
        }
    }
    c = c.child(
        row()
            .pl(LABEL_W + 8.0)
            .gap(8.0)
            .center_y()
            .child(
                button("perm-fix-stale", "?", "fix stale grant", ink).on_press(|s: &mut Studio| {
                    s.settings.reveal_repair = !s.settings.reveal_repair;
                }),
            )
            .child(mono(
                "for a grant system settings shows on that still fails, e.g. after a rebuild",
                ink.muted,
            )),
    );

    // ── advanced
    c = c.child(section("advanced", ink).key("sec-advanced"));
    c = c.child(line(
        "LOGS",
        mono("~/Library/Logs/Parliq/agent.log · studio.log", ink.muted),
        ink,
    ));

    col()
        .grow(1.0)
        .h_full()
        .min_h(0.0)
        .padding(12.0)
        .child(head)
        .child(
            col()
                .key("settings")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                // 13 §5.5: a row the viewport's edge cuts fades out instead of losing glyph
                // parts at a hard line; at either end the edge is hard and the content's own
                // bottom padding shows.
                .scroll_edge_fade(SCROLL_FADE)
                .scroll_margin(SCROLL_FADE)
                .child(c),
        )
}

/// Studio's scroll viewports fade an edge with content under it over this many points.
pub(crate) const SCROLL_FADE: f32 = 24.0;

/// `[repair…]` for a grant the agent reads as possibly stale, or for any failing one
/// once `[fix stale grant]` is on, when the agent can reset it (13 §2.10).
pub(crate) fn repair_button(
    s: &Studio,
    cap: PermissionCapability,
    prefix: &str,
    ink: Ink,
) -> Option<El> {
    let p = &s.settings;
    let v = p.permissions.as_ref().and_then(|x| x.get(cap))?;
    v.repair.as_ref()?;
    let offer = v.possibly_stale || (p.reveal_repair && !v.ok());
    if !offer || p.confirm_repair == Some(cap) {
        return None;
    }
    Some(
        button(&format!("{prefix}-repair-{cap:?}"), "⚠", "repair…", ink)
            .on_press(move |s: &mut Studio| settings::ask_repair(s, Some(cap))),
    )
}

/// The repair's confirmation: what it resets, for which app, and what happens next.
pub(crate) fn repair_confirm(s: &Studio, cap: PermissionCapability, ink: Ink) -> Option<El> {
    let p = &s.settings;
    if p.confirm_repair != Some(cap) {
        return None;
    }
    let hint = p
        .permissions
        .as_ref()
        .and_then(|x| x.get(cap))
        .and_then(|v| v.repair.clone())?;
    let what = hint.service.to_lowercase();
    Some(
        col()
            .gap(6.0)
            .key(format!("repair-confirm-{cap:?}"))
            .child(
                mono(
                    format!(
                        "repair {what} for {}: parliq removes its own {what} entry (tccutil reset {} {}) and asks again. other apps keep theirs.",
                        hint.bundle_id, hint.service, hint.bundle_id
                    ),
                    ink.fg,
                )
                .wrap(),
            )
            .child(
                mono(
                    "then allow parliq in the prompt, or switch it on in system settings › privacy & security. the row turns green by itself.",
                    ink.muted,
                )
                .wrap(),
            )
            .child(
                row()
                    .gap(8.0)
                    .child(
                        button(&format!("repair-yes-{cap:?}"), "⏎", "repair", ink)
                            .on_press(move |s: &mut Studio| settings::repair(s, cap)),
                    )
                    .child(
                        button(&format!("repair-no-{cap:?}"), "esc", "cancel", ink)
                            .on_press(|s: &mut Studio| settings::ask_repair(s, None)),
                    ),
            ),
    )
}

/// Cells in the meter bar; the bar spans −60…0 dBFS of the peak.
const METER_CELLS: usize = 30;

/// `LEVEL  ██████████░░░░░░░░  −18 dB`: the live meter while the pane is shown.
pub(crate) fn meter(m: &settings::Meter, ink: Ink) -> El {
    use settings::MeterState;
    let (bar, note) = match &m.state {
        MeterState::On(_) if m.reports > 0 => {
            let db = 20.0 * (f32::from(m.peak.max(1)) / 32_767.0).log10();
            let cells =
                (((db + 60.0) / 60.0).clamp(0.0, 1.0) * METER_CELLS as f32).round() as usize;
            (
                format!("{}{}", "█".repeat(cells), "░".repeat(METER_CELLS - cells)),
                if m.peak < 33 {
                    "silence".to_owned()
                } else {
                    format!("{db:.0} dB")
                },
            )
        }
        MeterState::On(_) | MeterState::Starting => {
            ("░".repeat(METER_CELLS), "starting the mic…".to_owned())
        }
        MeterState::Off => ("░".repeat(METER_CELLS), String::new()),
        MeterState::Unavailable(why) => (String::new(), format!("meter unavailable · {why}")),
    };
    row()
        .gap(8.0)
        .center_y()
        .key("meter")
        .label("input level")
        .child(mono(bar, ink.fg).single_line())
        .child(mono(note, ink.muted).single_line().truncate().min_w(0.0))
}

fn lists_name(l: ListsSetting) -> &'static str {
    match l {
        ListsSetting::Off => "off",
        ListsSetting::Labels => "labels",
        ListsSetting::LabelsCommands => "labels+commands",
    }
}

/// The model in use, its language choice (when it has more than one) and the batch note
/// (13 §2.11, ADR-110).
fn model_head(s: &Studio, cur: &parliq_core::settings::SettingsV1, mut c: El, ink: Ink) -> El {
    let Some(d) = s.settings.models.iter().find(|m| m.daily) else {
        return c;
    };
    c = c.child(line(
        "IN USE",
        row()
            .gap(8.0)
            .center_y()
            .flex_wrap()
            .child(text(d.display_name.clone()).font(UI).color(ink.fg).wrap())
            .child(mono(d.model.id.to_string(), ink.muted).key("model-in-use")),
        ink,
    ));
    if !d.language_choices.is_empty() {
        let options: Vec<(usize, String)> =
            d.language_choices.iter().cloned().enumerate().collect();
        let current = cur
            .engine
            .language
            .as_ref()
            .and_then(|l| d.language_choices.iter().position(|c| c == l))
            // No choice saved: auto when the model offers it, else none highlighted.
            .unwrap_or(if d.language_choices[0] == "auto" {
                0
            } else {
                usize::MAX
            });
        let choices_list = d.language_choices.clone();
        let named: Vec<(usize, &str)> = options.iter().map(|(i, n)| (*i, n.as_str())).collect();
        c = c.child(line(
            "LANGUAGE",
            choices("lang", &named, current, ink, move |s, i| {
                let l = choices_list.get(i).cloned().filter(|l| l != "auto");
                settings::set_language(s, l);
            }),
            ink,
        ));
    }
    if !d.streams {
        c = c.child(note(BATCH_NOTE, ink));
    }
    c
}

/// The one-line note for models that don't stream (13 §2.11, ADR-111).
const BATCH_NOTE: &str = "transcribes after you release; long takes take longer";

/// `ADD`: a Hugging Face link (looked up, then one file added, pinned to the commit) and
/// `FROM DISK`: a `.gguf` path (ADR-111 "models from Hugging Face").
fn add_panel(s: &Studio, ink: Ink) -> El {
    let p = &s.settings;
    let field = |edit: &rune::TextEdit, key: &str, label_: &str, hint: &str| {
        text_input(edit, UI)
            .key(key.to_owned())
            .single_line()
            .w(420.0)
            .px(8.0)
            .py(4.0)
            .border(1.0, ink.border)
            .color(ink.fg)
            .caret(ink.accent, ink.fg.alpha(0.22))
            .placeholder(hint.to_owned(), ink.muted)
            .label(label_.to_owned())
    };
    let link = field(
        &p.hf_link,
        "hf-link",
        "Hugging Face link",
        "https://huggingface.co/org/repo",
    )
    .on_edit(|s: &mut Studio| &mut s.settings.hf_link);
    let mut add = col().gap(6.0).items_start().child(
        row().gap(8.0).center_y().child(link).child(
            button(
                "hf-resolve",
                "↵",
                if p.hf_busy {
                    "looking up…"
                } else {
                    "look up"
                },
                ink,
            )
            .on_press(settings::resolve_hf),
        ),
    );
    add = add.child(mono(
        "hugging face only · huggingface.co/<org>/<repo> or a link to one .gguf file",
        ink.muted,
    ));
    if let Some(l) = &p.hf_listing {
        add = add.child(
            mono(
                format!(
                    "{} @ {} · {}",
                    l.repo,
                    &l.commit[..7.min(l.commit.len())],
                    l.license.as_deref().unwrap_or("license not declared")
                ),
                ink.fg,
            )
            .key("hf-listing"),
        );
        for (i, f) in l.files.iter().enumerate() {
            let path = f.path.clone();
            add = add.child(
                row()
                    .key(format!("hf-file-{i}"))
                    .gap(8.0)
                    .center_y()
                    .child(
                        row().w(330.0).child(
                            mono(f.path.clone(), ink.fg)
                                .single_line()
                                .truncate()
                                .min_w(0.0),
                        ),
                    )
                    .child(row().w(110.0).child(mono(
                        format!("{} · {}", mb(f.bytes), f.quant.as_deref().unwrap_or("?")),
                        ink.muted,
                    )))
                    .child(
                        button(&format!("hf-add-{i}"), "↓", "add", ink)
                            .on_press(move |s: &mut Studio| settings::add_hf(s, &path)),
                    ),
            );
        }
    }
    let disk = field(
        &p.disk_path,
        "disk-path",
        "Path of a .gguf file",
        "/Users/you/Downloads/model.gguf",
    )
    .on_edit(|s: &mut Studio| &mut s.settings.disk_path);
    col()
        .w_full()
        .gap(10.0)
        .child(line("ADD", add, ink))
        .child(line(
            "FROM DISK",
            row()
                .gap(8.0)
                .center_y()
                .child(disk)
                .child(button("disk-add", "+", "add file", ink).on_press(settings::import_file)),
            ink,
        ))
}

/// `25 languages`, `en`, `any language`.
fn languages_word(m: &ModelView) -> String {
    match m.languages.as_slice() {
        [] => "languages not declared".into(),
        [one] if one == "*" => "any language".into(),
        [one] => one.clone(),
        many if many.len() <= 3 => many.join(" "),
        many => format!("{} languages", many.len()),
    }
}

/// What a model is called everywhere in Studio: its manifest's display name (the registry
/// id only when a manifest has none).
pub(crate) fn model_name(m: &ModelView) -> &str {
    if m.display_name.trim().is_empty() {
        m.model.id.as_str()
    } else {
        &m.display_name
    }
}

/// The muted line under a model row: id, family, languages, streaming, license, the first
/// published error rate; open, every figure with its source and the card's page. The row
/// itself carries the display name.
fn model_details(s: &Studio, i: usize, m: &ModelView, ink: Ink) -> El {
    let mut parts = vec![
        m.model.id.to_string(),
        m.family.clone(),
        languages_word(m),
        if m.streams { "streams" } else { "batch" }.to_owned(),
        m.license.clone(),
    ];
    if let Some(r) = m.published.first() {
        parts.push(r.label.clone());
    }
    if let Some(a) = &m.added {
        parts.push(a.clone());
    }
    parts.retain(|p| !p.is_empty());
    let open = s.settings.expanded.as_ref() == Some(&m.model.id);
    let mut c = col()
        .gap(2.0)
        .pl(LABEL_W + 8.0)
        .key(format!("model-details-{i}"))
        .child(
            mono(
                format!("{} {}", if open { "▾" } else { "▸" }, parts.join(" · ")),
                ink.muted,
            )
            .wrap(),
        );
    if open {
        for r in &m.published {
            c = c.child(mono(format!("  {} · source: {}", r.label, r.source), ink.muted).wrap());
        }
        if m.published.is_empty() {
            c = c.child(mono(
                "  no published error rate in the catalogue",
                ink.muted,
            ));
        }
        if let Some(sp) = &m.speed {
            c = c.child(mono(format!("  {} · source: {}", sp.label, sp.source), ink.muted).wrap());
        }
        if let Some(u) = &m.source_url {
            c = c.child(mono(format!("  license and card: {u}"), ink.muted).wrap());
        }
        if !m.streams {
            c = c.child(mono(format!("  {BATCH_NOTE}"), ink.muted));
        }
        if let Some(n) = &m.needs {
            c = c.child(mono(format!("  {n}"), ink.muted));
        }
    }
    let id = m.model.id.clone();
    c.on_press(move |s: &mut Studio| settings::toggle_details(s, id.clone()))
}

/// Size in MB with no decimals (13 §2.11).
pub(crate) fn mb(bytes: u64) -> String {
    format!("{} MB", bytes / 1_000_000)
}

/// What a model's state reads as: progress while a job runs, else the registry state.
pub(crate) fn model_state(s: &Studio, m: &ModelView) -> String {
    if let Some(p) = s.settings.progress.get(&m.model.id) {
        let rate = p
            .bytes_per_second
            .map(|r| format!(" · {:.1} MB/s", r as f64 / 1e6))
            .unwrap_or_default();
        return match p.stage {
            ModelStage::Queued => "queued…".into(),
            ModelStage::Downloading => match (p.completed_bytes, p.total_bytes) {
                (Some(d), Some(t)) if t > 0 => {
                    format!(
                        "downloading {}% · {} of {}{rate}",
                        d * 100 / t,
                        mb(d),
                        mb(t)
                    )
                }
                _ => "downloading…".into(),
            },
            ModelStage::Verifying => "verifying…".into(),
            ModelStage::Ready => "installed".into(),
            ModelStage::Failed => format!("failed · {}", p.error.clone().unwrap_or_default()),
            ModelStage::Paused => match (p.completed_bytes, p.total_bytes) {
                (Some(d), Some(t)) => format!("paused · {} of {}", mb(d), mb(t)),
                _ => "paused".into(),
            },
        };
    }
    match &m.availability {
        ModelAvailability::Ready { .. } => "installed".into(),
        ModelAvailability::Outdated => "outdated: get the pinned version".into(),
        ModelAvailability::Partial {
            present_bytes,
            total_bytes,
        } => format!("paused · {} of {}", mb(*present_bytes), mb(*total_bytes)),
        ModelAvailability::Missing => "not installed".into(),
        ModelAvailability::Busy => "working…".into(),
    }
}

fn model_row(s: &Studio, i: usize, m: &ModelView, ink: Ink) -> El {
    let stage = s.settings.progress.get(&m.model.id).map(|p| p.stage);
    let downloading = matches!(stage, Some(ModelStage::Queued | ModelStage::Downloading));
    let busy = downloading
        || stage == Some(ModelStage::Verifying)
        || matches!(m.availability, ModelAvailability::Busy);
    let ready = matches!(m.availability, ModelAvailability::Ready { .. });
    let outdated = matches!(m.availability, ModelAvailability::Outdated);
    let removable_user = m.added.is_some() && matches!(m.availability, ModelAvailability::Missing);
    let partial = match m.availability {
        ModelAvailability::Partial { present_bytes, .. } => Some(present_bytes),
        _ => None,
    };
    let tag = if m.daily { " · in use" } else { "" };
    // screen review 2026-11-28 #6: two-line model row so full display names (e.g. the
    // Nemotron chunk variants) never truncate before distinguishing themselves, and actions
    // sit cleanly on line 2.
    let head = |ctl: El| {
        let top = row()
            .key(format!("model-{i}"))
            .w_full()
            .gap(12.0)
            .center_y()
            .child(
                text(format!("{}{tag}", model_name(m)))
                    .font(UI)
                    .color(ink.fg)
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(mono(format!("{} · {}", mb(m.bytes), m.runtime), ink.muted));
        col()
            .w_full()
            .gap(4.0)
            .child(line(if i == 0 { "MODELS" } else { "" }, top, ink))
            .child(
                row()
                    .w_full()
                    .pl(LABEL_W + 8.0)
                    .child(ctl.grow(1.0).min_w(0.0)),
            )
            .child(model_details(s, i, m, ink))
    };
    let state_el = |t: String| {
        row().h(24.0).center_y().min_w(0.0).child(
            mono(t, ink.fg)
                .single_line()
                .truncate()
                .min_w(0.0)
                .key(format!("model-state-{i}")),
        )
    };
    let mut ctl = row().gaps(4.0, 8.0).items_center().flex_wrap();
    let act = |key: &str, hint: &str, word: &str, action: ModelAction| {
        let v = m.clone();
        button(&format!("model-{key}-{i}"), hint, word, ink)
            .on_press(move |s: &mut Studio| settings::model_action(s, &v, action))
    };
    if s.settings.confirm_delete.as_ref() == Some(&m.model.id) {
        // 13 §2.11: delete asks, naming the space it frees, after the state (`·`, 13 §5.9).
        let prompt = if removable_user {
            format!("{} · remove from list?", model_state(s, m))
        } else {
            let freed = partial.unwrap_or(m.bytes);
            format!("{} · delete? frees {}", model_state(s, m), mb(freed))
        };
        let word = if removable_user { "remove" } else { "delete" };
        ctl = ctl
            .child(state_el(prompt))
            .child(act("delete-yes", "⏎", word, ModelAction::Delete))
            .child(
                button(&format!("model-delete-no-{i}"), "esc", "cancel", ink)
                    .on_press(|s: &mut Studio| settings::ask_delete(s, None)),
            );
        return head(ctl);
    }
    ctl = ctl.child(state_el(model_state(s, m)));
    if downloading {
        ctl = ctl.child(act("pause", "‖", "pause", ModelAction::Pause));
    } else if !busy {
        if ready {
            ctl = ctl.child(act("verify", "✓", "verify", ModelAction::Verify));
        } else if partial.is_some() || stage == Some(ModelStage::Paused) {
            ctl = ctl.child(act("resume", "↓", "resume", ModelAction::Resume));
        } else {
            ctl = ctl.child(act("get", "↓", "get", ModelAction::Download));
        }
        if ready && !m.daily {
            match &m.needs {
                None => {
                    let key = m.model.clone();
                    ctl = ctl.child(
                        button(&format!("model-use-{i}"), "●", "use", ink)
                            .on_press(move |s: &mut Studio| settings::use_model(s, key.clone())),
                    );
                }
                Some(why) => ctl = ctl.child(state_note(why, ink)),
            }
        }
        if m.daily && (ready || outdated) {
            ctl = ctl.child(state_note("in use · can't delete", ink));
        } else if can_delete_model(m) {
            let id = m.model.id.clone();
            let word = if removable_user { "remove" } else { "delete" };
            ctl = ctl.child(
                button(&format!("model-delete-{i}"), "⌫", word, ink)
                    .on_press(move |s: &mut Studio| settings::ask_delete(s, Some(id.clone()))),
            );
        }
    }
    head(ctl)
}

/// Whether Settings offers a delete/remove action for `m`: never the daily model, and
/// offered for installed (`Ready`), paused (`Partial`), `Outdated`, and `Missing`
/// user-added models (whose pins can be removed from the list).
pub(crate) fn can_delete_model(m: &ModelView) -> bool {
    if m.daily {
        return false;
    }
    matches!(
        m.availability,
        ModelAvailability::Ready { .. }
            | ModelAvailability::Partial { .. }
            | ModelAvailability::Outdated
    ) || (m.added.is_some() && matches!(m.availability, ModelAvailability::Missing))
}

/// A muted note in a control row, on the buttons' 24 pt line.
fn state_note(t: &str, ink: Ink) -> El {
    row().h(24.0).center_y().child(mono(t, ink.muted))
}

#[cfg(test)]
mod tests {
    use super::*;
    use parliq_core::{ModelId, Sha256};
    use parliq_ipc::ModelKey;

    fn sample_model(
        availability: ModelAvailability,
        daily: bool,
        added: Option<&str>,
    ) -> ModelView {
        ModelView {
            model: ModelKey {
                id: ModelId::new("m-test").unwrap(),
                sha256: Sha256([1; 32]),
            },
            display_name: "Test".into(),
            revision: 1,
            runtime: "gguf".into(),
            languages: vec!["en".into()],
            bytes: 100,
            availability,
            daily,
            runnable: true,
            needs: None,
            adapter_id: "transcribe-cpp-gguf".into(),
            family: "whisper".into(),
            streams: false,
            language_choices: vec![],
            license: "MIT".into(),
            published: vec![],
            speed: None,
            source_url: None,
            added: added.map(str::to_owned),
        }
    }

    // review 2026-11-28 C16: Settings offers delete/remove for Outdated models and Missing
    // user-added models, never for the daily model or uninstalled catalog models.
    #[test]
    fn delete_button_offered_for_outdated_and_missing_user_models() {
        assert!(can_delete_model(&sample_model(
            ModelAvailability::Outdated,
            false,
            None
        )));
        assert!(can_delete_model(&sample_model(
            ModelAvailability::Missing,
            false,
            Some("hugging face org/repo")
        )));
        assert!(!can_delete_model(&sample_model(
            ModelAvailability::Missing,
            false,
            None
        )));
        assert!(!can_delete_model(&sample_model(
            ModelAvailability::Outdated,
            true,
            None
        )));
    }
}
