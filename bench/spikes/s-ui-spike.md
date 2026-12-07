# Parliq UI spike

25 November 2026 · M1 Pro · macOS 27.2.1

## Recommendation

- **Studio — Rune.** Keep it in the on-demand process and quit on close. Rune's 233 ms median window order matches GPUI's 232 ms, and after 30 seconds Rune settles at 36.5 MiB and less than 0.01% of a core. GPUI settles at 40.0 MiB and 0.76% of a core. Rune also offers semantic accessibility and built-in text controls, and its styling primitives fit the design. The tradeoffs are the 24.07 MiB binary, six dependency patches and a 612 ms first trial. Keep GPUI as the fallback if the packaged Studio misses its launch target consistently or the Rune pin becomes hard to maintain. The 350 ms first-frame target still needs a packaged, process-cold test.
- **Resident HUD — AppKit via objc2 and CALayer.** The prewarmed panel reached WindowServer in 14.3 ms. It used 10.25 MiB total while animating, a 0.20 MiB increase over the same process parked before show, and 0.60% of a core. The tested Rust overlays consumed 4.81–5.74% of a core and 18.47–20.25 MiB while animating. Even the fastest Rust overlay retained roughly 15 MiB after hide. The lazy Rune overlay saved most of the hidden surface cost, with a 59.3 ms reveal. AppKit is the only tested HUD within the 1% active CPU and 3 MiB active footprint-delta targets, and it avoids an explicit Metal renderer in the resident process.
- **Floating editor — AppKit via objc2, with a lazily created NSPanel and NSTextView.** This reuses the resident AppKit setup so the editor works with Studio closed. The native text view provides the multiline responder, IME and accessibility semantics without starting a second renderer in the agent. A separate AppKit behavior check accepted first responder, replaced a marked range with a CJK commit in a multiline buffer, and exposed the text-area AX role. Rune has a credible multiline control; the windowed HUD measurements show the cost of introducing its renderer in the resident process. Test the finished editor with a real IME and VoiceOver. The behavior check used AppKit's SDK directly and measured neither the editor's performance nor end-to-end input.

`CPU / wakeups` means percent of one logical core, package-idle wakeups/s and interrupt wakeups/s. Graphics columns show the resident sizes of `IOAccelerator (graphics)` and `IOSurface`, using the units printed by `vmmap`. An em dash means no region was listed.

## Studio

| Framework | Direct deps | macOS graph / lockfile | Clean / no-op / edit build (s) | Stripped executable | First trial (ms) | Median and range (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Rune | 1 | 219 / 437 | 71.69 / 0.20 / 1.89 | 24.07 MiB | 612 | 233 (225–612) |
| GPUI | 1 | 428 / 587 | 58.51 / 0.27 / 1.12 | 4.37 MiB | 456 | 232 (220–456) |
| AppKit | 5 | 9 / 11 | 4.69 / 0.04 / 0.36 | 0.42 MiB | 413 | 273 (251–413) |

| Framework | Shown footprint / RSS (MiB) | First-second CPU / wakeups | Idle at 30 s footprint / RSS (MiB) | Idle CPU / wakeups | Resident graphics / IOSurface at 30 s |
| --- | ---: | ---: | ---: | ---: | ---: |
| Rune | 41.67 / 96.98 | 1.32% / 0.0 / 67.7 | 36.50 / 96.95 | 0.00% / 0.0 / 0.4 | 1296K / 9600K |
| GPUI | 39.88 / 82.70 | 6.62% / 2.0 / 188.1 | 40.00 / 82.44 | 0.76% / 1.4 / 120.5 | 2656K / 14.5M |
| AppKit | 23.38 / 85.55 | 1.30% / 1.0 / 60.7 | 23.17 / 86.98 | 0.00% / 0.0 / 0.0 | 16K / — |

## HUD

| Framework and lifecycle | Show to on screen (ms) | Initial hidden footprint / RSS (MiB) | First visible footprint / RSS (MiB) | Animating footprint / RSS (MiB) | Hidden again footprint / RSS (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Rune, prewarmed | 18.6 | 14.78 / 73.52 | 18.33 / 73.48 | 18.47 / 73.66 | 15.14 / 73.67 |
| Rune, lazy | 59.3 | 9.56 / 63.66 | 11.75 / 68.80 | 19.13 / 74.09 | 12.63 / 73.47 |
| GPUI, lazy | 67.4 | 7.52 / 56.25 | 19.70 / 67.70 | 20.25 / 68.03 | 15.05 / 69.31 |
| AppKit, prewarmed | 14.3 | 10.05 / 63.89 | 10.33 / 64.36 | 10.25 / 64.31 | 10.38 / 64.50 |

| Framework and lifecycle | Initial hidden CPU / wakeups | First-second CPU / wakeups | Animating CPU / wakeups | Hidden again CPU / wakeups |
| --- | ---: | ---: | ---: | ---: |
| Rune, prewarmed | 0.02% / 0.0 / 0.4 | 4.59% / 0.0 / 32.8 | 5.74% / 1.2 / 33.0 | 0.02% / 0.2 / 1.2 |
| Rune, lazy | 0.01% / 0.0 / 0.4 | 5.64% / 1.0 / 94.7 | 5.44% / 1.0 / 32.2 | 0.00% / 0.0 / 0.4 |
| GPUI, lazy | 0.02% / 0.0 / 0.2 | 4.16% / 9.0 / 150.2 | 4.81% / 5.2 / 150.3 | 0.00% / 0.0 / 0.4 |
| AppKit, prewarmed | 0.02% / 0.0 / 0.2 | 1.96% / 0.0 / 91.0 | 0.60% / 0.2 / 30.2 | 0.00% / 0.0 / 0.2 |

| Framework and lifecycle | Initial hidden graphics / IOSurface | Animating graphics / IOSurface | Hidden again graphics / IOSurface |
| --- | ---: | ---: | ---: |
| Rune, prewarmed | 1200K / 288K | 3584K / 576K | 1200K / 576K |
| Rune, lazy | 384K / 0K | 3584K / 864K | 384K / 0K |
| GPUI, lazy | — / — | 5328K / 640K | 2432K / 0K |
| AppKit, prewarmed | 16K / — | 16K / — | 16K / — |

All three displayed their Studio window and exited successfully after the scripted close. AppKit's five direct dependencies are `block2`, `objc2`, `objc2-app-kit`, `objc2-foundation` and `objc2-quartz-core`. Each Rust framework is the sole direct dependency of its fixture.

The prewarmed Rune HUD keeps its NSPanel and Metal surface. The lazy Rune HUD uses `release_gpu_when_hidden()` and returned its resident IOSurface pages on hide. GPUI creates a `WindowKind::PopUp` at show and closes it on hide while the app stays alive. Its graphics mappings retained 2,432 KiB after the window closed. The AppKit HUD orders its prebuilt panel out and invalidates its timer. All four kept the previously frontmost process frontmost on show. Rune and GPUI each logged 540 bar updates in 18 seconds. Rune counted 544 presents with prewarm and 532 with lazy creation. AppKit's nominal 30 Hz timer logged 522 callbacks in 18 seconds.

`otool -L` reports a direct Metal framework link for Rune and GPUI. Their macOS rendering code requests a Metal device and their active samples show resident IOSurface pages. AppKit links AppKit and QuartzCore and makes no Metal device call. It still shows a small accelerator mapping, with 16 KiB resident in the graphics subcategory plus 64 KiB resident in plain `IOAccelerator`. Its compositor path showed no separate IOSurface region in any sampled state.

## Method

- MacBookPro18,1 (M1 Pro, 10 cores, 32 GiB), arm64, macOS 27.2.1 (26B131), on AC. Rust 1.100.0, Cargo 1.100.0 and Xcode 27.2 (27B52). A logged-in WindowServer session ran the probes.
- Each release binary has a 640×480 pt Studio content area with 200 eagerly constructed, scrollable text rows, three controls, a status label and 15 custom bars. All three also have a 264×64 pt HUD mode with one label and the same deterministic 30 Hz bar heights. The Studio close test requests a close one second after the app's ready marker and verifies that the process exits. There is no ASR, storage, app bundle, or production art or font load in these fixtures.
- Rune uses its default features, including the native Metal renderer, embedded Inter and AccessKit. Its six workspace patches are pinned to the same rev. The optional file-dialog and background-cursor features were unnecessary. GPUI 0.2.2 uses `default-features = false`, leaving its macOS Metal path enabled. AppKit uses feature-selected objc2 bindings and Core Animation. Native Studio uses AppKit text fields in a scroll view, Rune uses its scroll container and GPUI uses an overflowing div. None uses row virtualization.
- Clean build timing covers compilation from an empty target dir and the linker, with dependencies already downloaded. The next build is a no-op. The small-edit build adds one linked line to the app, preserving compiled dependencies. Default Cargo release settings apply. Size is the signed arm64 executable after `strip -x`, with embedded data and without the macOS system libraries. The target graph includes normal and build dependencies on arm64. The lockfile count also includes packages resolved for other targets. Both exclude the spike itself.
- A fresh process starts each launch trial. The primary marker is the first match by PID, window size and nonzero alpha in `CGWindowListCopyWindowInfo`, polled about every 3 ms after `Popen`. It measures WindowServer ordering. Five launches per framework give a median and range. The app ready marker is a secondary check with framework-specific semantics. The OS and driver caches are allowed to remain warm between fresh processes.
- The process snapshots use `proc_pid_rusage(RUSAGE_INFO_V0)`. `ri_phys_footprint` gives the charged physical footprint, and `ri_resident_size` gives RSS. The first memory snapshot follows window detection and the Studio ready marker. Idle Studio counters use seconds 25–30 after the two markers. HUD counters use seconds 7–12 before show, seconds 3–8 of animation, and seconds 5–10 after hide. CPU is the delta of user plus system time, converted from Mach ticks with `mach_timebase_info` (125/3 ns per tick here), as a percentage of one logical core. The two wakeup rates are package-idle and interrupt counter deltas. `powermetrics --samplers tasks -i 100 -n 1` requires root. `top` supplies an independent CPU sample and context-switch count, which is different from wakeups.
- `vmmap -summary`, `footprint --noCategories --format bytes` and `ps` are recorded alongside snapshots. `IOAccelerator`, `IOAccelerator (graphics)` and `IOSurface` are evidence of graphics or compositor mappings. Mapped region size and resident bytes differ. These totals do not measure Metal utilization, WindowServer work or total system energy.

### Reproduce

The three manifests, lockfiles, fixture code, probes and raw outputs are under `/tmp/parliq-ui-spike`. Use that directory in a logged-in desktop session. Fetch commands are for a fresh Cargo package cache. GPUI's build script required the separately downloadable Metal component on this Xcode installation.

```sh
cd /tmp/parliq-ui-spike
sw_vers
sysctl hw.model hw.memsize hw.physicalcpu
rustc -V
cargo -V
xcodebuild -version
xcrun metal -v
# If xcrun reports a missing Metal toolchain
xcodebuild -downloadComponent MetalToolchain

CARGO_NET_GIT_FETCH_WITH_CLI=true cargo fetch --locked --manifest-path rune/Cargo.toml
cargo fetch --locked --manifest-path gpui/Cargo.toml
cargo fetch --locked --manifest-path appkit/Cargo.toml
xcrun clang -O2 -fobjc-arc -dynamiclib -framework AppKit -framework CoreGraphics \
  -o probe.dylib probe.m
python3 build.py appkit gpui rune
for ui in appkit gpui rune; do
  python3 measure.py "$ui" all
done
```

The build runner uses these operations for each app and saves the timings to `results/*-build.json`. The measurement runner saves launch and state samples to `results/*-studio.json` and `results/*-hud*.json`, plus the raw command outputs and app logs. The `PID` below is the live process ID.

```sh
cargo build --release --locked --offline --manifest-path rune/Cargo.toml \
  --target-dir /tmp/parliq-ui-spike/measured-build/rune
cargo tree --locked --offline --manifest-path rune/Cargo.toml --target aarch64-apple-darwin \
  --edges normal,build --prefix none --format '{p}' | sed 's/ (\*)$//' | sort -u
strip -x /tmp/parliq-ui-spike/bin/spike-rune
codesign --force --sign - /tmp/parliq-ui-spike/bin/spike-rune
stat -f %z /tmp/parliq-ui-spike/bin/spike-rune
vmmap -summary "$PID"
footprint --noCategories --format bytes "$PID"
ps -p "$PID" -o pid,rss,%cpu,time,state
top -l 2 -s 1 -pid "$PID" -stats pid,cpu,csw,time,mem
```

## Framework fit

| Criterion | Rune | GPUI 0.2.2 | AppKit via objc2 |
| --- | --- | --- | --- |
| APIs and docs | Pre-release with a detailed README, examples, changelog, headless scene tooling and `rune-kit`. Keyed element trees with explicit timers and live rect bindings fit this UI. | Published crate with Rustdoc and working examples for tables, scroll lists, painting and input. The README still points developers to Zed source for much of the platform behavior. | Mature platform controls and Apple documentation. Generated Rust bindings work directly, with feature selection, main-thread markers and Objective-C delegates adding boilerplate. |
| Parliq styling | Square borders, palette and bars are ordinary elements or canvas draws. `AppSpec` accepts bundled Space Grotesk and Departure Mono. PNGs, an integer-aligned sprite and occasional text mutations fit the renderer. Test texture sampling and snap 1-device-pixel borders on Retina. | Tailwind-style divs and canvas make borders, palette and charts straightforward. `TextSystem::add_fonts` and native raster image support cover the fonts and PNGs. The Metal sprite shader samples linearly, so supply pre-scaled integer assets and pixel-align them for crisp dither/sprites. ASCII scramble is a timed state update in either Rust toolkit. | CALayer gives explicit border width, nearest magnification, sprite `contentsRect` and direct bounds updates. Core Text can register the two bundled fonts. Styling tables, controls and chart interactions to match Parliq takes more custom view work. |
| Multiline and IME | `TextEdit`, `text_input` and `rune-kit::TextArea` provide wrapping, selection, undo and documented IME preedit, commit and candidate placement. macOS keyed overlays are supported through `KeyPolicy::OnDemand`. | The OS bridge implements `NSTextInputClient` and exposes an input handler. The packaged example implements editing, selection, marked text and caret bounds itself. Zed's editor shows the toolkit can support rich editing, but the bare published toolkit leaves more editor work to Parliq. | `NSTextView` in `NSScrollView` gives multiline selection, marked text and candidate placement, undo, paste and standard text services in an AppKit responder. Use a panel that intentionally becomes key when the editor opens. |
| Accessibility | Default AccessKit bridge exposes role, label, state and action to macOS. Custom controls still need labels and focus order, and virtualized list navigation merits a VoiceOver pass. | No semantic AppKit accessibility tree or AccessKit integration found in the tested crate source. Platform window/focus support and an IME bridge are present. | Standard labels, buttons, tables and text views have native accessibility semantics. The custom bars and sprite need one intentional status description with appropriate announcement frequency. |
| Maintenance | Pin one commit and update all six patches as a unit. On macOS, audit the renderer, text and AccessKit behavior after an upgrade. Hex is a reference for usage at this exact pin. | Pin 0.2.2 in the lock, with no git patches in this build. Audit changes in the evolving toolkit. Cargo flagged `block 0.1.6` and `proc-macro-error2 2.0.1` for future Rust compatibility. | Pin objc2 family and enable only needed API groups. Apple owns rendering, text and AX behavior. Custom styling and Rust/AppKit integration remain Parliq's code. |

Sources for API checks ([Rune at the tested pin](https://github.com/anomalyco/rune/tree/9d4b4636f1f7e6d172053a0b6469a334c0bfc227), [Rune UI guide](https://github.com/anomalyco/rune/blob/9d4b4636f1f7e6d172053a0b6469a334c0bfc227/crates/rune/README.md), [GPUI 0.2.2](https://docs.rs/gpui/0.2.2/gpui/), [GPUI input example](https://docs.rs/crate/gpui/0.2.2/source/examples/input.rs), [AppKit NSTextView](https://developer.apple.com/documentation/appkit/nstextview), [Apple NSAccessibility](https://developer.apple.com/documentation/appkit/nsaccessibility)).

The editor behavior check uses a programmatic marked-text substitution and verifies the resulting text and AX role. It can be run separately after the timing tests.

```sh
cd /tmp/parliq-ui-spike
xcrun clang -O2 -fobjc-arc -framework AppKit -o editor-check editor-check.m
./editor-check
otool -L bin/spike-appkit bin/spike-gpui bin/spike-rune
```

## Caveats

- Studio launch is process-cold in a live desktop session. The first trial for every framework was slower than later launches. Cache states, LaunchServices overhead and first physical presentation were outside the measurement. The first trial missed 350 ms for all three, while all medians fall below it. Rune's own docs describe earlier GPU prewarm and precompiled shaders. This fixture used the standard run path.
- Idle memory and CPU are one timed run per state and framework, and HUD reveal is a single probe per lifecycle. The numbers establish the scale of the differences. They do not establish a p95, battery use or a universal zero-wakeup guarantee.
- The GPUI HUD uses a new popup for each show while native and retained Rune reuse a panel. Rune's lazy comparison controls for this choice. Window ordering can precede the first rendered contents, especially for a newly created GPU window. HUD timing is an ordering proxy for the spec's first-frame budget.
- Absolute resident footprint includes each standalone prototype's platform setup. Agent integration can share AppKit with the menu bar and other native utilities. The 0.20 MiB figure measures the native process's animation delta. It does not establish the UI share of a running Parliq agent.
- The scroll tests use equivalent content with different layout and rendering systems. They omit production images, fonts, audio playbacks, charts, data loading and keyboard navigation. The API assessment covers the intended features separately. The HUD sample has the bars and one status line, without the production 12×12 sprite.

[Build runner](/tmp/parliq-ui-spike/build.py) · [Runtime runner](/tmp/parliq-ui-spike/measure.py) · [Raw runtime samples](/tmp/parliq-ui-spike/results/runtime-summary-corrected.json) · [Editor check](/tmp/parliq-ui-spike/editor-check.m)
