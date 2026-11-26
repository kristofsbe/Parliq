#!/usr/bin/env python3
"""Builds assets/fonts/ParliqGlyphs-Regular.ttf, the declared fallback for 13 §5.6 glyphs that
Departure Mono lacks (ADR-0XX).

Dev-time only. Copies a handful of outlines from two SIL OFL 1.1 fonts into a new font named
"Parliq Glyphs" (a renamed modified version, as OFL §3 asks):

- Adwaita Mono (Iosevka-based): ✓ ◆ ⌁ ⚑ ▣ ⌫ ↶ ▶ ⌃ ↩ ○ ●
- Noto Sans Symbols 2:          ✎ ✂

Each glyph is redrawn on Departure Mono's grid: the advance is Departure Mono's (350/550 em),
the outline is centred in it and scaled down only if it would not fit, and the vertical metrics
are Departure Mono's, so a fallback glyph neither widens nor shifts the HUD line.

    uv run --with fonttools tools/convert/parliq_glyphs.py \
        --adwaita /usr/share/fonts/Adwaita/AdwaitaMono-Regular.ttf \
        --noto /usr/share/fonts/noto/NotoSansSymbols2-Regular.ttf \
        --out assets/fonts/ParliqGlyphs-Regular.ttf

`cargo xtask assets --check-glyphs` then proves every HUD string is covered.
"""

from __future__ import annotations

import argparse

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.boundsPen import BoundsPen
from fontTools.pens.transformPen import TransformPen
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import TTFont

UPEM = 1000
# Departure Mono: 550 units per em, advance 350, ascent 550, descent 150.
ADVANCE = round(350 / 550 * UPEM)
ASCENT = UPEM
DESCENT = round(150 / 550 * UPEM)
# Outlines fit inside this box (keeps a little side bearing and stays inside the line).
MAX_W = ADVANCE * 0.92
MAX_H = (ASCENT + DESCENT) * 0.80

FROM_ADWAITA = "✓◆⌁⚑▣⌫↶▶⌃↩○●"
FROM_NOTO = "✎✂"


def copy_glyphs(src: TTFont, chars: str, glyphs: dict, cmap: dict, metrics: dict) -> None:
    gs = src.getGlyphSet()
    best = src.getBestCmap()
    scale_em = UPEM / src["head"].unitsPerEm
    for ch in chars:
        name = best.get(ord(ch))
        if name is None:
            raise SystemExit(f"{ch!r} (U+{ord(ch):04X}) missing from {src.reader.file.name}")
        bounds = BoundsPen(gs)
        gs[name].draw(TransformPen(bounds, (scale_em, 0, 0, scale_em, 0, 0)))
        x0, y0, x1, y1 = bounds.bounds
        fit = min(1.0, MAX_W / (x1 - x0), MAX_H / (y1 - y0))
        s = scale_em * fit
        w = (x1 - x0) * fit
        dx = (ADVANCE - w) / 2 - x0 * fit
        # Keep the outline on the baseline unless it would leave the line box.
        dy = 0.0
        top, bottom = y1 * fit, y0 * fit
        if top > ASCENT:
            dy = ASCENT - top
        elif bottom < -DESCENT:
            dy = -DESCENT - bottom
        pen = TTGlyphPen(None)
        gs[name].draw(TransformPen(pen, (s, 0, 0, s, dx, dy)))
        out = f"uni{ord(ch):04X}"
        glyphs[out] = pen.glyph()
        cmap[ord(ch)] = out
        metrics[out] = (ADVANCE, round(x0 * fit + dx))


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--adwaita", required=True)
    ap.add_argument("--noto", required=True)
    ap.add_argument("--out", required=True)
    a = ap.parse_args()

    glyphs = {".notdef": TTGlyphPen(None).glyph()}
    metrics = {".notdef": (ADVANCE, 0)}
    cmap: dict[int, str] = {}
    copy_glyphs(TTFont(a.adwaita), FROM_ADWAITA, glyphs, cmap, metrics)
    copy_glyphs(TTFont(a.noto), FROM_NOTO, glyphs, cmap, metrics)

    order = [".notdef"] + sorted(n for n in glyphs if n != ".notdef")
    fb = FontBuilder(UPEM, isTTF=True)
    fb.setupGlyphOrder(order)
    fb.setupCharacterMap(cmap)
    fb.setupGlyf(glyphs)
    fb.setupHorizontalMetrics(metrics)
    fb.setupHorizontalHeader(ascent=ASCENT, descent=-DESCENT, lineGap=0)
    fb.setupNameTable(
        {
            "copyright": "Copyright 2015-2026, Renzhi Li (Adwaita Mono/Iosevka outlines); "
            "Copyright 2022 The Noto Project Authors (Noto Sans Symbols 2 outlines). "
            "Modified for Parliq.",
            "familyName": "Parliq Glyphs",
            "styleName": "Regular",
            "uniqueFontIdentifier": "ParliqGlyphs-Regular-1.0",
            "fullName": "Parliq Glyphs Regular",
            "version": "Version 1.000",
            "psName": "ParliqGlyphs-Regular",
            "licenseDescription": "This Font Software is licensed under the SIL Open Font "
            "License, Version 1.1.",
            "licenseInfoURL": "https://openfontlicense.org",
        }
    )
    fb.setupOS2(
        sTypoAscender=ASCENT,
        sTypoDescender=-DESCENT,
        sTypoLineGap=0,
        usWinAscent=ASCENT,
        usWinDescent=DESCENT,
        fsType=0,
        achVendID="PRLQ",
    )
    fb.setupPost(isFixedPitch=1)
    fb.font["head"].created = fb.font["head"].modified = 0  # deterministic output
    fb.save(a.out)
    print(f"wrote {a.out}: {len(cmap)} glyphs ({FROM_ADWAITA}{FROM_NOTO})")


if __name__ == "__main__":
    main()
