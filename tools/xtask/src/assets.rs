//! `assets`: checks on the bundled assets (08 · `xtask`, 13 §5.6).
//!
//! `--check-glyphs` fails on any glyph a HUD string can draw (every phase, outcome and marker
//! from `parliq_platform::hud::glyph_inventory`) or that 13 §5.6 lists, when neither Departure
//! Mono nor the declared fallback (Parliq Glyphs) maps it. The system-rendered `🔒` is the one
//! exception. Piq atlases and dither scenes join this command when they exist (M4).

use anyhow::{Context, Result, bail};
use parliq_core::design::{fonts, glyphs};
use read_fonts::{FontRef, TableProvider};
use std::collections::BTreeMap;
use std::path::Path;

pub fn assets(rest: &[String]) -> Result<()> {
    if !rest.iter().any(|a| a == "--check-glyphs") {
        bail!(
            "assets: only --check-glyphs exists so far (Piq atlases and dither scenes come with M4)"
        );
    }
    let report = check_glyphs(&crate::root().join("assets/fonts"))?;
    for (font, chars) in &report.by_font {
        println!("{font}: {}", chars.iter().collect::<String>());
    }
    if !report.missing.is_empty() {
        bail!(
            "glyphs covered by no bundled font or declared fallback: {}",
            report
                .missing
                .iter()
                .map(|c| format!("{c} U+{:04X}", u32::from(*c)))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    println!(
        "check-glyphs: {} glyphs covered by {}",
        report.by_font.values().map(Vec::len).sum::<usize>(),
        fonts::MONO_STACK
    );
    Ok(())
}

pub struct GlyphReport {
    /// Font file → the glyphs it is the first in the stack to cover.
    pub by_font: BTreeMap<&'static str, Vec<char>>,
    pub missing: Vec<char>,
}

/// Every glyph the HUD can draw, resolved against `fonts::MONO_FILES` in stack order.
pub fn check_glyphs(dir: &Path) -> Result<GlyphReport> {
    let data: Vec<(&'static str, Vec<u8>)> = fonts::MONO_FILES
        .iter()
        .map(|f| {
            std::fs::read(dir.join(f))
                .with_context(|| format!("read {}", dir.join(f).display()))
                .map(|d| (*f, d))
        })
        .collect::<Result<_>>()?;
    let cmaps = data
        .iter()
        .map(|(name, bytes)| {
            let font = FontRef::new(bytes).with_context(|| format!("parse {name}"))?;
            let cmap = font.cmap().with_context(|| format!("{name}: cmap"))?;
            Ok((*name, cmap))
        })
        .collect::<Result<Vec<_>>>()?;

    let mut wanted: Vec<char> = parliq_platform::hud::glyph_inventory()
        .iter()
        .flat_map(|s| s.chars())
        .chain(glyphs::SET.chars())
        .filter(|c| !c.is_whitespace() && !glyphs::SYSTEM.contains(*c))
        .collect();
    wanted.sort_unstable();
    wanted.dedup();

    let mut report = GlyphReport {
        by_font: BTreeMap::new(),
        missing: Vec::new(),
    };
    for c in wanted {
        match cmaps
            .iter()
            .find(|(_, cmap)| cmap.map_codepoint(u32::from(c)).is_some())
        {
            Some((name, _)) => report.by_font.entry(name).or_default().push(c),
            None => report.missing.push(c),
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects 13 §5.6 (AC: the HUD's `✓ ◆ ⌁ ✂ ⌃` never render as missing glyphs): every
    // HUD string and listed glyph is mapped by Departure Mono or Parliq Glyphs, and the
    // fallback really carries the glyphs Departure Mono lacks.
    #[test]
    fn hud_glyphs_are_covered() {
        let r =
            check_glyphs(&crate::root().join("assets/fonts")).unwrap_or_else(|e| panic!("{e:#}"));
        assert!(r.missing.is_empty(), "missing {:?}", r.missing);
        let fallback = &r.by_font["ParliqGlyphs-Regular.ttf"];
        for c in ['✓', '◆', '⌁', '✂', '⌃'] {
            assert!(fallback.contains(&c), "{c} from the fallback");
        }
    }
}
