# Third-party notices

Parliq is MIT-licensed (see [LICENSE](LICENSE)). It includes or adapts the following third-party work, under these terms.

## Hex

Parts of the macOS clipboard transaction and paste-key layout lookup (`crates/parliq-macos/src/deliver/clipboard.rs`, `keymap.rs`), the English filler semantics and some cleanup test vectors (`crates/parliq-clean`), and entries in the GGUF model catalog (`crates/parliq-store/catalog`) are adapted from [Hex](https://github.com/anomalyco/hex) at commit `4c07a74`.

```
MIT License

Copyright (c) 2026 Christopher Langton

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## Inlay

The bounded accessibility checks used to verify a paste (`crates/parliq-macos/src/deliver/ax.rs`), and the dictionary matching and preservation-guard semantics with some of their test vectors (`crates/parliq-clean`), are adapted from [Inlay](https://github.com/davis7dotsh/inlay) at commit `7383120`.

```
MIT License

Copyright (c) 2026 Davis

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## SCOWL word list

`crates/parliq-clean/src/wordlists/en_common.txt` includes words from SCOWL 2020.12.07, levels 10 and 20.

```
Copyright 2000-2018 by Kevin Atkinson

Permission to use, copy, modify, distribute and sell these word lists,
the associated scripts, the output created from the scripts, and its
documentation for any purpose is hereby granted without fee, provided
that the above copyright notice appears in all copies and that both
that copyright notice and this permission notice appear in supporting
documentation. Kevin Atkinson makes no representations about the
suitability of this array for any purpose. It is provided "as is"
without express or implied warranty.
```

## Fonts

Bundled under the SIL Open Font License 1.1; each licence sits next to its font in [`assets/fonts/`](assets/fonts/README.md):
- Space Grotesk: [`SpaceGrotesk-OFL.txt`](assets/fonts/SpaceGrotesk-OFL.txt)
- Departure Mono: [`DepartureMono-OFL.txt`](assets/fonts/DepartureMono-OFL.txt)
- Parliq Glyphs, a subset derived from Adwaita Mono and Noto Sans Symbols 2: [`ParliqGlyphs-OFL.txt`](assets/fonts/ParliqGlyphs-OFL.txt)

## Dependencies

Rust crates, including [Rune](https://github.com/anomalyco/rune) (the UI toolkit), are used as Cargo dependencies under their own licences; see `Cargo.lock`. Speech models are downloaded by the user from their publishers and carry their own licences, shown in Studio's model list.
