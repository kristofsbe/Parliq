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
            shadow: INK.at(0.3),
        },
        Appearance::Dark | Appearance::Hud => Roles {
            bg: INK.solid(),
            fg: PAPER.solid(),
            muted: ASH_DARK.solid(),
            accent: EMBER_DARK.solid(),
            rule: ASH_DARK.at(0.4),
            hover: PAPER.at(0.08),
            border: PAPER.at(0.18),
            shadow: INK.at(0.3),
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

pub mod motion {
    pub const MICRO_MS: u32 = 120;
    pub const REVEAL_MS: u32 = 240;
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
