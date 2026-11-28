//! Studio's elements (13 §3.3.1 shell, §3.3.2 History, §5 tokens and type).
//! Square corners, 1 px borders, no shadows, ember only for the accent glyphs.

use crate::app::{Audio, Detail, Studio, Tab, row_key};
use crate::present::{self, Marked};
use parliq_core::design::{Appearance, Roles, fonts, roles};
use parliq_store::{CleanData, HistoryRow, TakeDetail, VersionDetail};
use parliq_ui::tokens::{MONO_11, color};
use rune::{
    Color, Cx, El, Family, GrowthSpec, LocalTime, PlayerState, ScrollSpec, Span, TextStyle, col,
    el, rich, row, rule, text, text_input,
};

const RAIL_W: f32 = 120.0;
const HEADER_H: f32 = 32.0;
const ROW_H: f32 = 28.0;
pub(crate) const LABEL_W: f32 = 112.0;

/// Body and dictated text: Space Grotesk 15/22 (13 §5.4).
pub(crate) const BODY: TextStyle = TextStyle::new(15.0, 400.0)
    .family(Family::Named(fonts::SANS))
    .lh(22.0);
/// UI small: Space Grotesk 13/18, 500.
pub(crate) const UI: TextStyle = TextStyle::new(13.0, 500.0)
    .family(Family::Named(fonts::SANS))
    .lh(18.0);
/// List rows: Space Grotesk 13, 400.
pub(crate) const ROW_TEXT: TextStyle = TextStyle::new(13.0, 400.0)
    .family(Family::Named(fonts::SANS))
    .lh(18.0);

/// Role colours for one appearance, as Rune colours.
#[derive(Clone, Copy)]
pub(crate) struct Ink {
    pub(crate) bg: Color,
    pub(crate) fg: Color,
    pub(crate) muted: Color,
    pub(crate) accent: Color,
    pub(crate) rule: Color,
    pub(crate) hover: Color,
    pub(crate) border: Color,
}

impl Ink {
    pub(crate) fn new(dark: bool) -> Self {
        let r: Roles = roles(if dark {
            Appearance::Dark
        } else {
            Appearance::Light
        });
        Self {
            bg: color(r.bg),
            fg: color(r.fg),
            muted: color(r.muted),
            accent: color(r.accent),
            rule: color(r.rule),
            hover: color(r.hover),
            border: color(r.border),
        }
    }
}

pub(crate) fn mono(s: impl Into<String>, c: Color) -> El {
    text(s).font(MONO_11).color(c).single_line()
}

/// `── title ─────` (13 §5.5): the rule fills the width in `rule`.
pub(crate) fn section(title: &str, ink: Ink) -> El {
    row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(mono(format!("── {title}"), ink.muted))
        .child(rule(1.0, ink.rule).grow(1.0))
}

pub(crate) fn label(s: &str, ink: Ink) -> El {
    mono(s, ink.muted).w(LABEL_W)
}

/// A 24 pt button with a mono key hint: `[R re-run]` (13 §5.5).
pub(crate) fn button(key: &str, hint: &str, what: &str, ink: Ink) -> El {
    row()
        .key(key)
        .h(24.0)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .border(1.0, ink.border)
        .hover(ink.hover)
        .role("button")
        .label(what)
        .child(mono(format!("[{hint}"), ink.muted))
        .child(
            text(format!("{what}]"))
                .font(UI)
                .color(ink.fg)
                .single_line(),
        )
}

pub fn view(s: &Studio, cx: &mut Cx<Studio>) -> El {
    let ink = Ink::new(cx.env().system_dark);
    // 13 §3.3.6: onboarding replaces the tabs until it's done or skipped.
    if s.onboarding.is_some() {
        let root = col()
            .w_full()
            .h_full()
            .fill(ink.bg)
            .child(header(s, ink))
            .child(crate::onboarding_view::onboarding(s, ink));
        return match crate::vocab_view::teach_sheet(s, ink, 0.0, HEADER_H) {
            Some(sheet) => root.child(sheet),
            None => root,
        };
    }
    let root = col()
        .w_full()
        .h_full()
        .fill(ink.bg)
        .child(header(s, ink))
        .child(
            row()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(rail(s, ink))
                .child(match s.tab {
                    Tab::History => crate::polly::over(
                        s,
                        history(s, ink),
                        cx.env().system_dark,
                        cx.system_reduced_motion(),
                    ),
                    Tab::Labs => crate::labs::view(s, ink),
                    Tab::Vocabulary => crate::vocab_view::vocabulary(s, ink),
                    Tab::Settings => crate::settings_view::settings(s, ink),
                }),
        );
    match crate::vocab_view::teach_sheet(s, ink, RAIL_W, HEADER_H) {
        Some(sheet) => root.child(sheet),
        None => root,
    }
}

fn header(s: &Studio, ink: Ink) -> El {
    let status = match s.link.status() {
        // 13 §3.3.1: `bench 33/50` while a Labs run goes.
        Some(_) if s.labs.header().is_some() => s.labs.header().unwrap_or_default(),
        Some(st) => st.line,
        None => {
            let n = s.rows.len();
            let more = if s.more.is_some() { "+" } else { "" };
            let noun = if n == 1 && more.is_empty() {
                "take"
            } else {
                "takes"
            };
            format!("history · {n}{more} {noun} · agent status needs IPC")
        }
    };
    row()
        .w_full()
        .h(HEADER_H)
        .px(12.0)
        .center_y()
        .justify_between()
        .border_sides([0.0, 0.0, 1.0, 0.0], ink.border)
        .child(mono("▗▖ PARLIQ", ink.fg))
        .child(mono(status, ink.muted).key("status"))
}

fn rail(s: &Studio, ink: Ink) -> El {
    let mut c = col()
        .w(RAIL_W)
        .h_full()
        .py(8.0)
        .border_sides([0.0, 1.0, 0.0, 0.0], ink.border);
    for tab in Tab::ALL {
        let on = s.tab == tab;
        let item = row()
            .key(format!("rail-{}", tab.rail_label()))
            .w_full()
            .h(24.0)
            .px(12.0)
            .center_y()
            .role("tab")
            .label(tab.rail_label())
            .child(mono(tab.rail_label(), if on { ink.bg } else { ink.fg }))
            .on_press(move |s: &mut Studio| s.tab = tab);
        c = c.child(if on {
            item.fill(ink.fg)
        } else {
            item.hover(ink.hover)
        });
    }
    c.child(el().grow(1.0))
        .child(mono("░▒▓ piq", ink.muted).px(12.0))
}

fn history(s: &Studio, ink: Ink) -> El {
    let search = text_input(&s.search, UI)
        .key("search")
        .single_line()
        .on_edit(|s: &mut Studio| &mut s.search)
        .on_submit(|s: &mut Studio, tx| {
            s.submit_search();
            tx.blur();
        })
        .w(240.0)
        .px(8.0)
        .py(5.0)
        .border(1.0, ink.border)
        .color(ink.fg)
        .caret(ink.accent, ink.fg.alpha(0.22))
        .placeholder("search takes (is:held, app:…)", ink.muted)
        .label("Search History");
    let top = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(section("history", ink).grow(1.0))
        .child(mono("⌘F", ink.muted))
        .child(search);
    col()
        .grow(1.0)
        .h_full()
        .min_h(0.0)
        .padding(12.0)
        .gap(8.0)
        .child(top)
        .child(list(s, ink).grow(2.0).min_h(0.0))
        .child(rule(1.0, ink.border))
        .child(detail(s, ink).grow(3.0).min_h(0.0))
}

fn day_label(ms: i64, today: LocalTime) -> String {
    let t = LocalTime::at(ms);
    let day = |l: LocalTime| (l.year, l.month, l.day);
    let yesterday = LocalTime::at(now_ms() - 86_400_000);
    if day(t) == day(today) {
        "TODAY".into()
    } else if day(t) == day(yesterday) {
        "YESTERDAY".into()
    } else {
        format!("{:04}-{:02}-{:02}", t.year, t.month, t.day)
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn list(s: &Studio, ink: Ink) -> El {
    if let Some(e) = &s.list_error {
        return col()
            .padding(8.0)
            .child(mono(format!("! {e}"), ink.fg).wrap());
    }
    if s.rows.is_empty() {
        let line = if !s.loaded_once {
            "loading…"
        } else if s.query.trim().is_empty() {
            "nothing yet · hold right ⌥ and say something"
        } else {
            "no takes match"
        };
        return col().padding(8.0).key("empty").child(mono(line, ink.muted));
    }
    let selected = s.selected;
    col()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            col()
                .key("rows")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows_version(s.rows_version)
                .virtual_rows(
                    s.rows.len(),
                    ROW_H,
                    |s: &Studio, i| row_key(s.rows[i].take).into(),
                    move |s: &Studio, i| {
                        let today = LocalTime::at(now_ms());
                        let r = &s.rows[i];
                        let head = (i == 0
                            || day_label(s.rows[i - 1].accepted_at_ms, today)
                                != day_label(r.accepted_at_ms, today))
                        .then(|| day_label(r.accepted_at_ms, today));
                        list_row(r, head, selected == Some(r.take), ink)
                    },
                ),
        )
}

fn list_row(r: &HistoryRow, head: Option<String>, on: bool, ink: Ink) -> El {
    let (fg, muted) = if on {
        (ink.bg, ink.bg)
    } else {
        (ink.fg, ink.muted)
    };
    let t = LocalTime::at(r.accepted_at_ms);
    let words = present::words(&r.final_text);
    let badges = present::row_badges(r);
    // `◆N` is the one ember glyph in a row (13 §5.1).
    let spans = match badges.find('◆') {
        Some(i) if !on => vec![Span::new(i, i + '◆'.len_utf8()).color(ink.accent)],
        _ => vec![],
    };
    let take = r.take;
    let line = row()
        .key(row_key(take))
        .w_full()
        .h(ROW_H)
        .px(8.0)
        .gap(12.0)
        .center_y()
        .role("row")
        .label(present::row_text(r))
        .child(mono(format!("{:02}:{:02}", t.hour, t.minute), muted).w(40.0))
        .child(
            text(present::app_label(
                r.app_name.as_deref(),
                r.app_bundle_id.as_deref(),
            ))
            .font(ROW_TEXT)
            .color(muted)
            .single_line()
            .truncate()
            .w(84.0),
        )
        .child(
            text(present::row_text(r))
                .font(ROW_TEXT)
                .color(fg)
                .single_line()
                .truncate()
                .grow(1.0),
        )
        .child(
            mono(
                if words > 0 {
                    format!("{words}w")
                } else {
                    "—".into()
                },
                muted,
            )
            .w(40.0),
        )
        .child(mono(r.duration_ms.map(present::clock).unwrap_or_default(), muted).w(36.0))
        .child(
            rich(badges, spans)
                .font(MONO_11)
                .color(muted)
                .single_line()
                .w(88.0),
        )
        .on_press(move |s: &mut Studio| s.select(take));
    let line = if on {
        line.fill(ink.fg)
    } else {
        line.hover(ink.hover)
    };
    match head {
        None => line,
        Some(h) => col()
            .key(format!("group-{take}"))
            .w_full()
            .child(mono(h, ink.muted).px(8.0).pt(8.0).pb(4.0))
            .child(line),
    }
}

fn detail(s: &Studio, ink: Ink) -> El {
    let body = match &s.detail {
        Detail::None => col().child(mono("select a take", ink.muted)),
        Detail::Loading => col().child(mono("loading…", ink.muted)),
        Detail::Failed(e) => col().child(mono(format!("! {e}"), ink.fg)),
        Detail::Loaded(d) => take_detail(s, d, ink),
    };
    col()
        .key("detail")
        .w_full()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(body.w_full().py(4.0).gap(10.0))
}

pub(crate) fn field(name: &str, content: El, ink: Ink) -> El {
    row()
        .w_full()
        .gap(8.0)
        .items_start()
        .child(label(name, ink).pt(3.0))
        .child(content.grow(1.0).min_w(0.0))
}

fn take_detail(s: &Studio, d: &TakeDetail, ink: Ink) -> El {
    let latest = d.latest();
    let mut c = col();
    c = c.child(field(
        "FINAL",
        col()
            .gap(4.0)
            .child(mono(present::outcome_line(d), ink.fg).key("outcome"))
            .child(final_text(d, latest, ink)),
        ink,
    ));
    let marks = present::coverage_lines(&d.summary);
    if !marks.is_empty() {
        let mut m = col().gap(2.0).key("marks");
        for line in marks {
            // `◆ start may be cut` carries the ember ◆; `✂?` stays ash (13 §3.1.2).
            let spans = if line.starts_with('◆') {
                vec![Span::new(0, '◆'.len_utf8()).color(ink.accent)]
            } else {
                vec![]
            };
            m = m.child(rich(line, spans).font(MONO_11).color(ink.muted));
        }
        c = c.child(field("START", m, ink));
    }
    if let Some(v) = latest {
        c = c.child(field("RAW → CLEAN", raw_clean(v, ink), ink));
        c = c.child(field("KEPT AS SAID", kept(v, ink), ink));
    }
    c = c.child(field("AUDIO", audio(s, d, ink), ink));
    c = c.child(field("META", meta(d, latest, &s.settings.models, ink), ink));
    if s.notice.is_some() {
        c = c.child(field(
            "",
            mono(s.notice.clone().unwrap_or_default(), ink.fg).key("notice"),
            ink,
        ));
    }
    if let Some(w) = rerun_with(s, ink) {
        c = c.child(field("RE-RUN WITH", w, ink));
    }
    let pin = if d.pinned { "unpin" } else { "pin to bench" };
    c.child(
        row()
            .gap(8.0)
            .pl(LABEL_W + 8.0)
            .child(button("act-rerun", "R", "re-run", ink).on_press(|s: &mut Studio| s.rerun()))
            .child(button("act-teach", "T", "teach", ink).on_press(|s: &mut Studio| s.open_teach()))
            .child(
                button("act-copy", "⌘C", "copy", ink)
                    .on_press_tx(|s: &mut Studio, tx| s.copy_final(tx)),
            )
            .child(button("act-pin", "⌘B", pin, ink).on_press(|s: &mut Studio| s.toggle_pin()))
            .child(button("act-delete", "⌫", "delete", ink).on_press(|s: &mut Studio| s.delete())),
    )
}

/// History's re-run model chooser (13 §2.12 step 5): the daily model, or another installed
/// one (run in a fresh worker by the agent). Hidden while only one model is installed.
/// Compact mono chips so they read as secondary selectors next to the primary action buttons
/// (screen review 2026-11-28 #18).
fn rerun_with(s: &Studio, ink: Ink) -> Option<El> {
    let ready: Vec<&parliq_ipc::ModelView> = s
        .settings
        .models
        .iter()
        .filter(|m| matches!(m.availability, parliq_ipc::ModelAvailability::Ready { .. }))
        .collect();
    if ready.len() < 2 {
        return None;
    }
    let slim = |key: String, text_: &str, on: bool| {
        let el = row()
            .key(key)
            .h(20.0)
            .px(6.0)
            .center_y()
            .border(1.0, ink.border)
            .role("radio")
            .label(text_)
            .child(mono(text_, if on { ink.bg } else { ink.fg }));
        if on {
            el.fill(ink.fg)
        } else {
            el.hover(ink.hover)
        }
    };
    let mut r = row().gap(6.0).center_y().flex_wrap();
    let daily_on = s.rerun_with.is_none();
    r = r.child(
        slim("rerun-daily".into(), "model in use", daily_on)
            .on_press(|s: &mut Studio| s.rerun_with = None),
    );
    for m in ready.into_iter().filter(|m| !m.daily) {
        let key = m.model.clone();
        let on = s.rerun_with.as_ref() == Some(&m.model);
        r = r.child(
            slim(
                format!("rerun-{}", m.model.id),
                crate::settings_view::model_name(m),
                on,
            )
            .on_press(move |s: &mut Studio| s.rerun_with = Some(key.clone())),
        );
    }
    Some(r)
}

fn final_text(d: &TakeDetail, v: Option<&VersionDetail>, ink: Ink) -> El {
    // Dictated text is shown as stored: never animated or rewritten (AGENTS.md).
    let (s, c) = match v {
        _ if d.text_purged => ("text removed (retention)".to_owned(), ink.muted),
        Some(v) if !v.final_text().is_empty() => (v.final_text().to_owned(), ink.fg),
        _ => ("—".to_owned(), ink.muted),
    };
    text(s)
        .font(BODY)
        .color(c)
        .wrap()
        .selectable(true)
        .on_selection_change(crate::vocab_view::heard_selection)
        .key("final")
}

fn marked(m: Marked, ink: Ink) -> El {
    let mut spans: Vec<Span> = m
        .struck
        .iter()
        .map(|&(a, b)| Span::new(a, b).color(ink.muted))
        .chain(
            m.underlined
                .iter()
                .map(|&(a, b)| Span::new(a, b).underline(ink.fg)),
        )
        .collect();
    spans.sort_by_key(|s| s.start);
    let strikes: Vec<_> = m
        .struck
        .iter()
        .map(|&(a, b)| (a, b, Some(ink.muted)))
        .collect();
    let rings: Vec<_> = m.boxed.iter().map(|&(a, b)| (a, b, ink.fg, 1.0)).collect();
    rich(m.text, spans)
        .font(BODY)
        .color(ink.fg)
        .wrap()
        .strikes(strikes)
        .span_rings(rings)
}

fn raw_clean(v: &VersionDetail, ink: Ink) -> El {
    match &v.clean {
        CleanData::Record(r) => marked(present::diff(r), ink)
            .selectable(true)
            .on_selection_change(crate::vocab_view::heard_selection)
            .key("diff"),
        CleanData::Absent => col()
            .gap(2.0)
            .child(text(v.raw_text.clone()).font(BODY).color(ink.fg).wrap())
            .child(mono(
                "cleanup didn't run for this take · raw text shown",
                ink.muted,
            )),
        CleanData::Unreadable(e) => col()
            .gap(2.0)
            .child(text(v.raw_text.clone()).font(BODY).color(ink.fg).wrap())
            .child(mono(format!("cleanup record unreadable ({e})"), ink.muted).wrap()),
    }
}

fn kept(v: &VersionDetail, ink: Ink) -> El {
    let CleanData::Record(r) = &v.clean else {
        return mono("— (no cleanup record)", ink.muted).key("kept");
    };
    let lines = present::held_lines(r);
    if lines.is_empty() {
        return mono("nothing held back", ink.muted).key("kept");
    }
    let mut c = col().gap(4.0).key("kept");
    for (i, h) in lines.into_iter().enumerate() {
        // screen review 2026-11-28 #7: show both what was kept and what applying would change it to.
        let to = if h.proposed.is_empty() {
            "(delete)".to_owned()
        } else {
            format!("\"{}\"", h.proposed)
        };
        let line = format!("◆ {}  \"{}\" → {}  {}", h.detail, h.said, to, h.rule);
        let spans = vec![Span::new(0, '◆'.len_utf8()).color(ink.accent)];
        let patch = r.held_back[i].patch.id;
        c = c.child(
            row()
                .gap(8.0)
                .center_y()
                .child(
                    rich(line, spans)
                        .font(MONO_11)
                        .color(ink.fg)
                        .wrap()
                        .grow(1.0),
                )
                .child(
                    button(&format!("held-{i}"), "A", "apply", ink)
                        .on_press(move |s: &mut Studio| s.apply_patch(patch)),
                ),
        );
    }
    c
}

fn audio(s: &Studio, d: &TakeDetail, ink: Ink) -> El {
    let take = d.summary.take;
    // screen review 2026-11-28 #15: render `▶` in MONO_11 (Parliq Glyphs) instead of UI
    // (Space Grotesk, which lacks `▶` and triggers an oversized system fallback).
    let play = row()
        .key("act-play")
        .h(24.0)
        .px(8.0)
        .gap(5.0)
        .center_y()
        .border(1.0, ink.border)
        .hover(ink.hover)
        .role("button")
        .label("play")
        .child(mono("[Space", ink.muted))
        .child(mono("▶", ink.fg))
        .child(text("play]").font(UI).color(ink.fg).single_line())
        .on_press_tx(|s: &mut Studio, tx| s.toggle_play(tx));
    let status = match &s.audio {
        Audio::Ready {
            take: t,
            wave,
            duration_ms,
            player,
        } if *t == take => {
            // Played part in fg, the rest in ash: one glyph per 250 ms.
            let (pos, state) = match player {
                Some(p) => (p.time(), Some(p.state())),
                None => (0.0, None),
            };
            let played = ((pos * 1000.0) as u64 / present::WAVE_BIN_MS) as usize;
            let cut = wave
                .char_indices()
                .nth(played)
                .map_or(wave.len(), |(b, _)| b);
            let spans = vec![
                Span::new(0, cut).color(ink.fg),
                Span::new(cut, wave.len()).color(ink.muted),
            ];
            let note = match state {
                Some(PlayerState::Failed(m)) => format!("  {}", m),
                Some(PlayerState::Playing) => "  playing".into(),
                None => "  (no playback export)".into(),
                _ => String::new(),
            };
            row()
                .gap(8.0)
                .center_y()
                .child(
                    rich(wave.clone(), spans)
                        .font(MONO_11)
                        .single_line()
                        .key("wave"),
                )
                .child(mono(
                    format!("{}{note}", present::clock(*duration_ms)),
                    ink.muted,
                ))
        }
        Audio::WaveOnly {
            take: t,
            wave,
            duration_ms,
        } if *t == take => row()
            .gap(8.0)
            .center_y()
            .child(mono(wave.clone(), ink.muted).key("wave"))
            .child(mono(present::clock(*duration_ms), ink.muted)),
        Audio::Loading(t) if *t == take => row().child(mono("loading audio…", ink.muted)),
        Audio::Failed(t, e) if *t == take => row().child(mono(e.clone(), ink.muted)),
        _ => row().child(mono(
            d.audio
                .samples
                .map(|n| present::clock(n / 16))
                .unwrap_or_else(|| "no audio".into()),
            ink.muted,
        )),
    };
    row().gap(12.0).center_y().child(play).child(status)
}

fn meta(
    d: &TakeDetail,
    v: Option<&VersionDetail>,
    models: &[parliq_ipc::ModelView],
    ink: Ink,
) -> El {
    let model = v
        .map(|v| (v.model_id.clone(), v.model_sha256))
        .or_else(|| d.model.clone());
    // The model's display name when the list still holds it, then its id and digest.
    let model = match model {
        Some((id, sha)) => {
            let sha = &sha.to_string()[..4];
            match models.iter().find(|m| m.model.id.as_str() == id) {
                Some(m) => format!(
                    "model {} ({id} {sha}…)",
                    crate::settings_view::model_name(m)
                ),
                None => format!("model {id} {sha}…"),
            }
        }
        None => "model —".into(),
    };
    let app = present::app_label(d.app_name.as_deref(), d.app_bundle_id.as_deref());
    let versions = d.versions.len();
    let line = format!(
        "{model} · rules r{} · settings s{} · {app} · {versions} version{} · take {}",
        v.map_or(d.rule_revision, |v| v.rule_revision),
        d.settings_revision,
        if versions == 1 { "" } else { "s" },
        d.summary.take,
    );
    mono(line, ink.muted).wrap().key("meta")
}
