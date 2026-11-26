# Fonts

All three are SIL OFL 1.1 and ship inside each app bundle's `Contents/Resources/Fonts/` (08, 13 §5.4).

| File | Source |
|---|---|
| `SpaceGrotesk-Variable.ttf` | google/fonts `ofl/spacegrotesk/SpaceGrotesk[wght].ttf` (main, fetched 2026-11-26) |
| `DepartureMono-Regular.otf` | rektdeckard/departure-mono release v1.500 |
| `ParliqGlyphs-Regular.ttf` | Built by `tools/convert/parliq_glyphs.py` (deterministic) from Adwaita Mono 51.0 (`adwaita-fonts`) and Noto Sans Symbols 2 v2.008 (`noto-fonts`): the 13 §5.6 glyphs Departure Mono lacks (`✓ ◆ ⌁ ⚑ ▣ ⌫ ↶ ▶ ⌃ ↩ ○ ● ✎ ✂`), redrawn on Departure Mono's advance and line metrics. Licence and copyrights: `ParliqGlyphs-OFL.txt`. |

The HUD's mono text uses `Departure Mono, Parliq Glyphs` (a Core Text cascade list on macOS, a family list in Rune). `cargo xtask assets --check-glyphs` fails if any HUD string or 13 §5.6 glyph is covered by neither (ADR-0XX).
