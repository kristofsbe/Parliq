//! `assets`: checks on the bundled assets (08 · `xtask`, 13 §5.6).
//!
//! `--check-glyphs` fails on any glyph a HUD string can draw (every phase, outcome and marker
//! from `parliq_platform::hud::glyph_inventory`) or that 13 §5.6 lists, when neither Departure
//! Mono nor the declared fallback (Parliq Glyphs) maps it. The system-rendered `🔒` is the one
//! exception.
//!
//! With no flag it builds Piq's atlases from `assets/piq/*.piq` ([`crate::piq`]); `--check`
//! fails when a committed output is stale (`xtask lint` runs it); `--report` prints asset
//! sizes against 13 §8 and checks Departure Mono's advance against the HUD's fit rule.
//! Dither scenes join this command when Studio's empty states get them.

use anyhow::{Context, Result, bail};
use parliq_core::design::{fonts, glyphs};
use read_fonts::{FontRef, TableProvider};
use std::collections::BTreeMap;
use std::path::Path;

pub fn assets(rest: &[String]) -> Result<()> {
    let root = crate::root();
    let flag = |f: &str| rest.iter().any(|a| a == f);
    if let Some(other) = rest
        .iter()
        .find(|a| !["--check", "--check-glyphs", "--report"].contains(&a.as_str()))
    {
        bail!("assets: unknown flag {other:?} (--check, --check-glyphs, --report)");
    }
    if rest.is_empty() {
        return crate::piq::write(&root);
    }
    if flag("--check") {
        crate::piq::check(&root)?;
    }
    if flag("--report") {
        report(&root)?;
    }
    if flag("--check-glyphs") {
        check_glyphs_cmd()?;
    }
    Ok(())
}

/// 13 §8's asset row: fonts, Piq atlases (≤ 8 KB each) and dither scenes (≤ 150 KB).
fn report(root: &Path) -> Result<()> {
    let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
    let mut fonts_total = 0;
    for f in fonts::FILES {
        let n = size(&root.join("assets/fonts").join(f));
        fonts_total += n;
        println!("font  {f:<28} {n:>8} B");
    }
    println!("fonts total                        {fonts_total:>8} B");
    for f in ["piq_hud.png", "piq_studio.png"] {
        let n = size(&root.join(crate::piq::SRC_DIR).join(f));
        let ok = n as usize <= crate::piq::ATLAS_BUDGET;
        println!(
            "atlas {f:<28} {n:>8} B  {} (≤ {} B)",
            if ok { "ok" } else { "OVER" },
            crate::piq::ATLAS_BUDGET
        );
    }
    println!("scenes                                    0 B  (none built yet; ≤ 150 KB)");
    let adv = mono_advance_em(&root.join("assets/fonts"))?;
    println!(
        "Departure Mono advance {adv:.4} em (design::fonts::MONO_ADVANCE_EM {:.4})",
        fonts::MONO_ADVANCE_EM
    );
    if (adv - fonts::MONO_ADVANCE_EM).abs() > 1e-3 {
        bail!("design::fonts::MONO_ADVANCE_EM doesn't match the bundled Departure Mono");
    }
    Ok(())
}

/// Departure Mono's advance width of `0` as a fraction of its em.
pub fn mono_advance_em(dir: &Path) -> Result<f32> {
    let bytes = std::fs::read(dir.join(fonts::MONO_FILES[0]))?;
    let font = FontRef::new(&bytes).context("parse Departure Mono")?;
    let upem = font.head().context("head")?.units_per_em();
    let gid = font
        .cmap()
        .context("cmap")?
        .map_codepoint(u32::from('0'))
        .context("no glyph for 0")?;
    let adv = font
        .hmtx()
        .context("hmtx")?
        .advance(gid)
        .context("no advance")?;
    Ok(f32::from(adv) / f32::from(upem))
}

fn check_glyphs_cmd() -> Result<()> {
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
