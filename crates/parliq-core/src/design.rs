//! Design tokens, the single source of truth (13 §5.3). No platform types: the
//! Rune surfaces convert these to their own colour type.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

/// An sRGB colour plus opacity (tints are opacity only).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgba(pub Rgb, pub f32);

impl Rgb {
    pub const fn at(self, alpha: f32) -> Rgba {
        Rgba(self, alpha)
    }
    pub const fn solid(self) -> Rgba {
        Rgba(self, 1.0)
    }
}

pub mod palette {
    use super::Rgb;
    pub const INK: Rgb = Rgb(0x15, 0x13, 0x0F);
    pub const PAPER: Rgb = Rgb(0xF3, 0xEC, 0xDD);
    pub const ASH: Rgb = Rgb(0x6F, 0x68, 0x5C);
    pub const EMBER: Rgb = Rgb(0xD9, 0x54, 0x1E);
    pub const ASH_DARK: Rgb = Rgb(0x9A, 0x92, 0x83);
    pub const EMBER_DARK: Rgb = Rgb(0xFF, 0x6A, 0x2B);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Appearance {
    Light,
    Dark,
    /// The HUD always uses this palette, in both system appearances.
    Hud,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Roles {
    pub bg: Rgba,
    pub fg: Rgba,
    pub muted: Rgba,
    pub accent: Rgba,
    pub rule: Rgba,
    pub hover: Rgba,
    pub border: Rgba,
    pub shadow: Rgba,
}

/// The semantic role table of 13 §5.1.
pub const fn roles(a: Appearance) -> Roles {
    use palette::*;
    match a {
        Appearance::Light => Roles {
            bg: PAPER.solid(),
            fg: INK.solid(),
            muted: ASH.solid(),
            accent: EMBER.solid(),
            rule: ASH.at(0.4),
            hover: INK.at(0.08),
            border: INK.solid(),
            shadow: INK.at(shape::SHADOW_ALPHA),
        },
        Appearance::Dark | Appearance::Hud => Roles {
            bg: INK.solid(),
            fg: PAPER.solid(),
            muted: ASH_DARK.solid(),
            accent: EMBER_DARK.solid(),
            rule: ASH_DARK.at(0.4),
            hover: PAPER.at(0.08),
            border: PAPER.at(tint::FG_18),
            shadow: INK.at(shape::SHADOW_ALPHA),
        },
    }
}

pub mod space {
    pub const S1: f32 = 4.0;
    pub const S2: f32 = 8.0;
    pub const S3: f32 = 12.0;
    pub const S4: f32 = 16.0;
    pub const S5: f32 = 24.0;
    pub const S6: f32 = 32.0;
    pub const S7: f32 = 48.0;
}

/// Opacity-only tints that aren't a [`Roles`] entry (13 §5.2: the docs' `--pq-tint-18` and
/// dark code blocks).
pub mod tint {
    /// `fg` at this alpha: a quiet fill (the dark `border` role uses the same value).
    pub const FG_18: f32 = 0.18;
    /// Dark-appearance code block background: paper at this alpha over ink.
    pub const CODE_BG_DARK: f32 = 0.06;
}

/// Borders, focus ring and the hard shadow (13 §5.5). Square corners everywhere we draw.
pub mod shape {
    pub const RADIUS: f32 = 0.0;
    pub const BORDER_W: f32 = 1.0;
    /// The 1 px focus ring sits this far outside the control.
    pub const FOCUS_OFFSET: f32 = 1.0;
    /// The hard offset shadow (2/2/0, ink at 30 %): HUD, popover and editor only.
    pub const SHADOW_OFFSET: f32 = 2.0;
    pub const SHADOW_ALPHA: f32 = 0.3;
}

pub mod motion {
    pub const MICRO_MS: u32 = 120;
    pub const REVEAL_MS: u32 = 240;
    /// ASCII scramble (13 §5.8): 300 ms at 30 fps, resolving left to right.
    pub const SCRAMBLE_MS: u32 = 300;
    pub const SCRAMBLE_FPS: u32 = 30;
    pub const SCRAMBLE_CHARSET: &str = "░▒▓#/\\|+*·";
    /// `cubic-bezier(x1, y1, x2, y2)` of the ease-out used by micro and reveal motion.
    pub const EASE_OUT: [f32; 4] = [0.2, 0.7, 0.2, 1.0];
    /// Piq's ambient frame rate in Studio.
    pub const SPRITE_FPS_AMBIENT: u32 = 4;
    pub const SPRITE_FPS_HUD: u32 = 6;
    /// HUD meter present cap (≤ 20 Hz, **initial**; S-UI2 may tune it).
    pub const BAR_HZ: u32 = 20;
    pub const RT_MIN_INTERVAL_MS: u32 = 160;
    /// Ember border on entering `listening`.
    pub const LISTEN_FLASH_MS: u32 = 300;
    /// `arming` shows `mic starting…` after this long (**initial**).
    pub const ARMING_SLOW_MS: u32 = 400;
}

pub mod fonts {
    pub const SANS: &str = "Space Grotesk";
    pub const MONO: &str = "Departure Mono";
    /// Web-only fallbacks after the bundled faces (13 §5.2, §9: the HTML docs).
    pub const WEB_SANS_FALLBACK: &str = "\"Helvetica Neue\", Helvetica, Arial, sans-serif";
    pub const WEB_MONO_FALLBACK: &str = "\"SF Mono\", ui-monospace, Menlo, monospace";
    /// Departure Mono's advance as a fraction of the font size (it is a monospace on an
    /// 11 px grid: 7 px at 11 pt). Layout uses it to know whether a HUD line fits;
    /// `xtask assets` checks it against the font's `hmtx`.
    pub const MONO_ADVANCE_EM: f32 = 7.0 / 11.0;
    /// The declared fallback for 13 §5.6 glyphs Departure Mono lacks (`✓ ◆ ⌁ ✂ ⌃ …`): a
    /// subset of Adwaita Mono and Noto Sans Symbols 2 (OFL), built by
    /// `tools/convert/parliq_glyphs.py` and checked by `xtask assets --check-glyphs`.
    pub const GLYPHS: &str = "Parliq Glyphs";
    /// The HUD's mono family list: Departure Mono, then the glyph fallback per character.
    pub const MONO_STACK: &str = "Departure Mono, Parliq Glyphs";
    /// PostScript names (Core Text's descriptor lookup on macOS).
    pub const MONO_PS: &str = "DepartureMono-Regular";
    pub const GLYPHS_PS: &str = "ParliqGlyphs-Regular";
    /// Files staged into each bundle's `Contents/Resources/Fonts/`.
    pub const FILES: &[&str] = &[
        "SpaceGrotesk-Variable.ttf",
        "DepartureMono-Regular.otf",
        "ParliqGlyphs-Regular.ttf",
    ];
    /// The files behind [`MONO_STACK`], in the same order.
    pub const MONO_FILES: &[&str] = &["DepartureMono-Regular.otf", "ParliqGlyphs-Regular.ttf"];
}

/// The type scale (13 §5.4). Departure Mono only at 11 or 22 pt, so it stays pixel-crisp.
pub mod typescale {
    use super::fonts;

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Type {
        pub family: &'static str,
        pub size: f32,
        pub line: f32,
        pub weight: u16,
    }

    const fn t(family: &'static str, size: f32, line: f32, weight: u16) -> Type {
        Type {
            family,
            size,
            line,
            weight,
        }
    }

    /// Onboarding, Labs header.
    pub const DISPLAY: Type = t(fonts::SANS, 28.0, 32.0, 600);
    /// Tab heading in docs.
    pub const TITLE: Type = t(fonts::SANS, 20.0, 24.0, 600);
    /// Body and all dictated text.
    pub const BODY: Type = t(fonts::SANS, 15.0, 22.0, 400);
    /// UI small.
    pub const UI: Type = t(fonts::SANS, 13.0, 18.0, 500);
    /// Realtime HUD text (UI size, regular weight).
    pub const REALTIME_HUD: Type = t(fonts::SANS, 13.0, 18.0, 400);
    /// Section labels, rail, timer, badges, tables.
    pub const LABEL: Type = t(fonts::MONO, 11.0, 16.0, 400);
    /// Big numbers (bench).
    pub const NUM: Type = t(fonts::MONO, 22.0, 24.0, 400);
    /// Uppercase section labels' tracking, in em.
    pub const LABEL_TRACKING_EM: f32 = 0.08;
}

/// 4 × 4 Bayer ordered dither (13 §5.7): build-time scenes, the docs' CSS masks and the
/// HUD's processing shimmer strip. Never computed at runtime in the app.
pub mod dither {
    /// Threshold = value / 16.
    pub const BAYER4: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];

    /// Whether the cell at (`x`, `y`) is on at `percent` coverage (0–100).
    pub const fn on(x: usize, y: usize, percent: u32) -> bool {
        (BAYER4[y % 4][x % 4] as u32) * 100 < percent * 16
    }

    /// The coverages the docs' CSS masks ship (`--pq-dither-25/50/75`).
    pub const CSS_LEVELS: [u32; 3] = [25, 50, 75];
}

/// Piq's sprite atlases (13 §6.2): 12 × 12 art px per frame, one row per state, frames left
/// to right, 1 art px = 1 texel. The tables and PNG bytes in [`piq`] are generated by
/// `cargo xtask assets` from `assets/piq/*.piq`; renderers scale them by an integer with
/// nearest sampling (HUD: 2 pt per art px) and step frames by source rect, never by drawing.
pub mod sprite {
    /// How a state's frames advance.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Mode {
        /// One frame.
        Still,
        /// Repeats at `fps`.
        Loop,
        /// Plays once at `fps` and holds the last frame.
        Once,
        /// Plays once at `fps` and holds the last frame (an emphasis that stays).
        Hold,
        /// Chosen by the HUD's RMS bucket (`listening`).
        Bucket,
        /// Chosen by a progress fraction (`egg`).
        Progress,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct State {
        pub name: &'static str,
        /// Atlas row.
        pub row: u32,
        pub frames: u32,
        /// 0 when frames don't advance by time.
        pub fps: u32,
        pub mode: Mode,
    }

    #[derive(Clone, Copy, Debug)]
    pub struct Atlas {
        pub png: &'static [u8],
        /// Texels.
        pub w: u32,
        pub h: u32,
        pub states: &'static [State],
    }

    /// Art pixels per frame side.
    pub const CELL: u32 = 12;

    impl Atlas {
        pub fn state(&self, name: &str) -> Option<State> {
            self.states.iter().copied().find(|s| s.name == name)
        }

        /// Frame `i` of `state` in unit coordinates of the atlas, top-left origin:
        /// `(x, y, w, h)`. Out-of-range frames clamp to the last one.
        pub fn unit_rect(&self, state: State, i: u32) -> [f64; 4] {
            let i = i.min(state.frames.saturating_sub(1));
            let (w, h) = (f64::from(self.w), f64::from(self.h));
            let c = f64::from(CELL);
            [
                f64::from(i * CELL) / w,
                f64::from(state.row * CELL) / h,
                c / w,
                c / h,
            ]
        }
    }

    impl State {
        /// The frame a time-driven state shows `elapsed_ms` after it began.
        pub fn frame_at(&self, elapsed_ms: u64) -> u32 {
            if self.fps == 0 || self.frames <= 1 {
                return 0;
            }
            let step = elapsed_ms * u64::from(self.fps) / 1000;
            match self.mode {
                Mode::Loop => (step % u64::from(self.frames)) as u32,
                Mode::Once | Mode::Hold => step.min(u64::from(self.frames - 1)) as u32,
                Mode::Still | Mode::Bucket | Mode::Progress => 0,
            }
        }
    }
}

#[path = "piq_atlas.rs"]
pub mod piq;

/// 13 §5.6: the glyph set. There's no icon font; every glyph comes from Departure Mono or
/// the declared fallback ([`fonts::GLYPHS`]), except [`glyphs::SYSTEM`].
pub mod glyphs {
    /// Every glyph 13 §5.6 lists, plus the key glyphs the HUD hints use (`⌃ ⌥ ⌘ ↩`) and the
    /// partial-coverage mark `✂`.
    pub const SET: &str = "✓◆⌁→!⚑✎×▣⌫↶▶▌·:▁▂▃▄▅▆▇█░▒▓✂?⌃⌥⌘↩";
    /// Rendered by the system emoji font, never checked against the bundled fonts.
    pub const SYSTEM: &str = "🔒";
}

pub mod hud {
    pub const W: f32 = 232.0;
    pub const H: f32 = 36.0;
    pub const W_RT: f32 = 420.0;
    pub const H_RT: f32 = 84.0;
    /// The hard shadow's offset; the panel is this much larger right and bottom.
    pub const SHADOW: f32 = 2.0;
    pub const BARS: usize = 15;
    pub const BAR_W: f32 = 2.0;
    pub const BAR_GAP: f32 = 2.0;
    pub const BAR_MIN_H: f32 = 2.0;
    pub const BAR_MAX_H: f32 = 20.0;
    pub const DOCK_GAP: f32 = 64.0;
    /// Inner padding of the bubble.
    pub const PAD: f32 = 8.0;
    /// Piq's sprite (13 §3.1.3): 24 pt square at (6, 6), 2 pt per art px.
    pub const PIQ_X: f32 = 6.0;
    pub const PIQ_SIZE: f32 = 24.0;
    /// The ready dot (6 pt) and the first bar, right of Piq.
    pub const DOT_X: f32 = 34.0;
    pub const DOT: f32 = 6.0;
    pub const BARS_X: f32 = 46.0;
    /// Where the status line starts when Piq shows beside it.
    pub const STATUS_X_PIQ: f32 = 34.0;
    /// Room the right-aligned `✂?` mark takes from the status line.
    pub const MARK_SLOT: f32 = 18.0;
    /// `arming`: ink fill, 1 pt paper border at this alpha, dashed (13 §3.1.2).
    pub const ARMING_BORDER_ALPHA: f32 = 0.55;
    /// Dash and gap length of the `arming` border, in points.
    pub const ARMING_DASH: f32 = 3.0;

    /// Bar height in whole points for a level in dBFS (13 §3.1.3):
    /// `h = 2 + 18 · clamp((dBFS + 60) / 60, 0, 1)^0.7`, quantised.
    pub fn bar_height(dbfs: f32) -> u8 {
        let x = ((dbfs + 60.0) / 60.0).clamp(0.0, 1.0);
        let h = BAR_MIN_H + (BAR_MAX_H - BAR_MIN_H) * x.powf(0.7);
        if h.is_finite() {
            h.round() as u8
        } else {
            BAR_MIN_H as u8
        }
    }
}

#[cfg(test)]
mod tests {
    // Protects 13 §3.1.3: silence draws the minimum bar and never presents; full scale is capped.
    #[test]
    fn bar_heights_follow_the_curve() {
        use super::hud::bar_height;
        let cases = [
            (-120.0, 2),
            (-60.0, 2),
            (f32::NEG_INFINITY, 2),
            (f32::NAN, 2),
            (0.0, 20),
            (6.0, 20),
            (-30.0, 13),
        ];
        for (db, h) in cases {
            assert_eq!(bar_height(db), h, "{db} dBFS");
        }
    }
}
