//! `parliq_core::design` tokens as Rune values.

use parliq_core::design::{Rgb, Rgba, fonts};
use rune::{Color, Family, TextStyle};

/// sRGB token → Rune's linear-light colour.
pub fn color(c: Rgba) -> Color {
    let Rgba(Rgb(r, g, b), a) = c;
    let lin = |v: u8| rune::color::srgb_decode(f32::from(v) / 255.0);
    Color {
        r: lin(r),
        g: lin(g),
        b: lin(b),
        a,
    }
}

/// Departure Mono 11 (timers, status, badges): only at 11 or 22 pt (13 §5.4). Glyphs it
/// lacks (`✓ ◆ ⌁ ✂ ⌃`) come from the bundled Parliq Glyphs fallback (13 §5.6).
pub const MONO_11: TextStyle = TextStyle::new(11.0, 400.0)
    .family(Family::Named(fonts::MONO_STACK))
    .lh(16.0);
/// Space Grotesk 13/18 (UI small, realtime HUD).
pub const SANS_13: TextStyle = TextStyle::new(13.0, 500.0)
    .family(Family::Named(fonts::SANS))
    .lh(18.0);
/// Space Grotesk 15/22 (the editor's text, 13 §3.2).
pub const SANS_15: TextStyle = TextStyle::new(15.0, 400.0)
    .family(Family::Named(fonts::SANS))
    .lh(22.0);
