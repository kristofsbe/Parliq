# 08 · Platform (macOS first), TCC and local builds

macOS is the only platform M0–M6 deliver. Windows and Linux are the M7/M8 ports ([§ Windows and Linux](#windows-and-linux-m7m8)); the portable crate rule and `xtask check-portable` keep that door open from M0 ([02](02-architecture.md#workspace-and-public-api)).

Target arm64 Apple Silicon, deployment target macOS 26.0 and the developer's current Xcode SDK. Verify target SDK availability in `xtask doctor` and link only APIs available at the target or runtime-guard an optional feature. AppKit and Core Audio calls use Rust bindings. Native bridges are scoped to missing selectors, exception isolation or a future Swift-only engine. There is no Swift in v1. [Architecture](02-architecture.md) · [Audio](03-audio.md) · [Delivery](06-delivery.md)

## Packaging and identities

Install one signed outer bundle. Studio has its own executable and identifier, and is started on demand. The separately linked and signed `parliq-worker` executable serves Labs and optional backends over inherited pipes. The optional daily worker route is measured in S5 and uses a separate owned child/PID. [Worker protocol](02b-data-ipc.md#worker-protocol)

```text
Parliq.app/
  Contents/
    Info.plist
    MacOS/parliq
    Helpers/
      Parliq Studio.app/
        Contents/
          Info.plist
          MacOS/parliq-studio
          Resources/Fonts/{SpaceGrotesk…,DepartureMono…,licenses…}
      parliq-worker
    Resources/Fonts/{SpaceGrotesk…,DepartureMono…,licenses…}
    Resources/rune/…            # agent's Rune shader/asset resources (HUD overlay, editor)
```

| Field | Normal | Development |
| --- | --- | --- |
| Installed bundle | `~/Applications/Parliq.app` | `~/Applications/Parliq Dev.app` |
| Agent `CFBundleIdentifier` | `app.parliq.agent` | `app.parliq.agent.dev` |
| Studio `CFBundleIdentifier` | `app.parliq.studio` | `app.parliq.studio.dev` |
| Worker code identifier | `app.parliq.worker` | `app.parliq.worker.dev` |
| Owner-private store | `~/Library/Application Support/Parliq` | `~/Library/Application Support/Parliq Dev` |

These identifiers are project choices. Pick/freeze them before the first signed use. Both app plists set `CFBundleExecutable`, `CFBundleName`, `CFBundleIdentifier`, `CFBundlePackageType=APPL`, version strings, high-resolution support as needed and `LSMinimumSystemVersion=26.0`. Set `LSUIElement=true` on the agent for accessory launch without a Dock icon. Studio omits `LSUIElement`, uses regular activation and closes its IPC lease and process after its last window closes. Agent opens the embedded bundle by URL with `NSWorkspace.openApplicationAtURL:configuration:completionHandler:`. Reopening reuses a running instance and delivers a typed tab navigation request. Rune owns Studio's window/lifecycle hooks. Verify actual child exit and first visible content from the signed installed app. Use the framework's ready markers for diagnosis. AppKit ordering and CATransaction commit are intermediate events. [Measured UI spike](../_reviews/S-ui-spike.md)

Build Rune at Hex's tested pin `9d4b4636f1f7e6d172053a0b6469a334c0bfc227` with all six git patches pinned as one unit. Stage the Studio runtime's declared shader/assets resources and any private frameworks inside Studio. Sign executable nested frameworks before Studio. The agent links the same pinned Rune (R2, ADR-026): the HUD is a prewarmed Rune overlay (a non-activating `NSPanel` on macOS), the floating editor is a lazily created Rune window with `rune-kit` `TextArea`, and the menu is an `NSStatusItem` through objc2 in `parliq-macos`, because Rune's `Tray` doesn't support macOS yet. Stage the agent's Rune resources in the outer bundle the same way as Studio's. Rune owns the agent's main-thread event loop through winit; objc2 main-thread work (status item, pasteboard, `NSWorkspace` observers) is scheduled on that loop. GPUI is the fallback for every Rune surface if Rune packaging fails. In that build, `doctor` checks the optional Xcode Metal toolchain via `xcrun metal -v` and points to `xcodebuild -downloadComponent MetalToolchain` if missing. If S-UI2 trips the HUD fallback, the macOS HUD becomes AppKit/CALayer behind the same `HudSurface` trait ([12](12-spikes.md)).

Copy Space Grotesk, Departure Mono and their licenses into each app's own `Contents/Resources/Fonts/`. Load via each process's main bundle resource URL. The agent and Studio both supply those packaged font files to Rune's `AppSpec` (GPUI uses `TextSystem::add_fonts`). Only the AppKit HUD fallback would register them via `CTFontManagerRegisterFontsForURL` with process scope. Verify actual font resolution against the packaged faces and glyph tests. [Typography and design tokens](13-ui-design.md)

The agent plist includes `NSMicrophoneUsageDescription` (“Parliq records your microphone while you dictate.”). Add `NSAudioCaptureUsageDescription` when system audio is implemented and the appropriate speech usage string only if an optional Apple Speech adapter uses the permission. The v1 signed agent alone requests microphone and event/AX capabilities. S7 probes whether the optional Apple Speech adapter needs a separate speech usage key or prompt before adding either. Studio and worker receive typed status, files and explicit requests over private channels. Studio audio playback uses stored audio. Generate these IDs, paths, signpost subsystem (the full profile-specific agent bundle ID) and log labels from one profile configuration for packaging, app and S9 diagnostics.

Derive paths from the app's verified build identity. Create store and drafts/takes directories with mode 0700, private files with mode 0600, and take an exclusive `flock(LOCK_EX|LOCK_NB)` on a per-root agent lock before migrations or binding. Use `confstr(_CS_DARWIN_USER_TEMP_DIR)` for a short per-user IPC base. Check encoded socket path against the SDK's `sockaddr_un.sun_path` capacity including NUL. If too long, use a short deterministic agent suffix under the system's sticky temp directory in an atomically created mode-0700 directory. Check that the endpoint parent is a real directory owned by the current UID with no group/world access, and reject symlinks or unexpected socket types. Unlink only a stale owned socket under the agent lock, bind and chmod to 0600, then verify peers with `getpeereid`. Distinct normal/dev roots and sockets keep histories and TCC entries separate. Running both is supported for inspection but avoid registering both for the same hotkey. The development agent can start with its tap disabled until explicitly enabled.

## Local signing and `xtask`

Use a stable local code-signing certificate with its private key in the user's Keychain. Create it once with Keychain Access Certificate Assistant as a self-signed Code Signing identity and configure trust if required on this Mac. Confirm with `security find-identity -v -p codesigning` and pin the identity by certificate hash. Preserve access to the same identity across builds. For that self-signed path pass an explicit per-executable designated requirement through a requirements file for `codesign --requirements`. The agent requirement takes this form.

```text
designated => identifier "app.parliq.agent" and certificate leaf = H"<identity SHA-1 from Keychain>"
```

Use separate identifier clauses for dev and each nested object. Confirm requirement syntax with the real certificate and local SDK. If a self-signed identity fails the TCC persistence gate, use an Apple Development signing identity from the free Personal Team, inspect its tool-generated designated requirement and retest across rebuilds. Treat a certificate/requirement change as an identity migration. A development provisioning profile is only involved if needed by that signing setup. The default uses no App Sandbox, hardened runtime, notarization or distribution entitlement. Ad-hoc signing is an explicit smoke-only option for tests that do not rely on permission persistence.

**Dev machines (set up 2026-11-26).** On mini-m4 the identity **`Parliq Local Signing`** (self-signed, RSA 2048, Code Signing EKU, valid 10 years) lives in a dedicated keychain, `~/Library/Keychains/parliq-signing.keychain-db`. That keychain never auto-locks, sits in the user search list, and its key partition list allows `codesign` without prompts. Its generated password is in `~/.config/parliq-signing/keychain-pass` (mode 600), so `cargo xtask bundle` can run `security unlock-keychain` first and sign from SSH sessions too, where the login keychain stays locked. The public cert is `~/.config/parliq-signing/parliq-local-signing.pem`. Its SHA-1 is `5840BF96DF3135AB226A93C6E9400E14B7564CBC`; pin that, and have `cargo xtask doctor` re-read it from `security find-identity -p codesigning`. Signing works without the trust step (the `certificate leaf = H"…"` requirement doesn't need trust), but after a one-time `security add-trusted-cert` (`~/.config/parliq-signing/trust-and-test.sh`, one macOS password dialog) it also shows as valid in `find-identity -v`. Each Mac has its own identity, and TCC grants are per Mac anyway. The MBP gets one the same way when hands-on testing starts: `tools/signing/create-identity.sh` creates the keychain, password file and identity idempotently (tested on mini-m4 with a throwaway name). The signing team and bundle prefix are one `xtask` setting, so a later move to the FetchMint BV Apple Developer team is a single identity migration ([11 §iOS](11-v2-extensions.md#ios-later-unscheduled)).

Register the Cargo alias in `.cargo/config.toml` as `xtask = "run --package xtask --"`.

| Command | Contract |
| --- | --- |
| `cargo xtask doctor` | Check host arch, Xcode selection/SDK, Rust target, signing identity, bundle configuration, stable installed path and expected designated requirement. Show a concrete discrepancy before a permission test. |
| `cargo xtask bundle [--dev] [--install]` | Build `--locked --target aarch64-apple-darwin` with deployment target 26.0. Normal uses release profile. Stage a new complete bundle and lint generated plists with `plutil -lint`. Apply features only to the worker build invoked for optional runtimes. Use stable executable paths and main bundle identity. |
| `cargo xtask sign <staged-bundle> [--dev]` | Sign the staged bundle inside-out using the pinned profile signer and requirements. |
| `cargo xtask verify <bundle>` | Validate expected plists, executable architectures, bundle path and effective designated requirements. Verify each nested object, then `codesign --verify --deep --strict --verbose=2` on the outer bundle. Inspect default agent linkage as well as a feature-enabled worker build. |
| `cargo xtask tokens [--check]` | Generate or validate the shared design-token outputs owned by [13](13-ui-design.md). |
| `cargo xtask assets [--check-glyphs] [--report]` | Prepare deterministic raster assets and validate/report glyph coverage from packaged font sources. M1 builds `--check-glyphs`: every glyph a HUD string can draw (`parliq_platform::hud::glyph_inventory`) and every 13 §5.6 glyph must be mapped by Departure Mono or the declared fallback, Parliq Glyphs; it runs anywhere (desk-1 included) and is also a `cargo test -p xtask` test. [Assets](13-ui-design.md) |
| `cargo xtask perf physical [--file <path>] [--normal] [--record]` | Summarize the agent's physical-take log (`timings.jsonl` in the profile's data directory, default the dev profile) into 10 §1.2 p50/p95 rows; `budget_eligible` only from physical edges written on the M1 Pro. Runs anywhere. [Performance §3.1c](10-performance.md) |
| `cargo xtask perf [m1\|ready-cue\|end-to-end-target\|residency]` | Run perf scenarios and regenerate the measured README budget table. M1: harness takes on mini-m4 against the dev bundle and the instrumented target app (`tools/target-app`), signposts read back from the unified log, `results/perf/<run>/report.json`; `--record` keeps the numbers in `bench/perf/<host>/`. [Performance §3.1a](10-performance.md) |
| `cargo xtask e2e <scenario> [--keep] [--rune-hud]` | Run one end-to-end scenario against the real dev bundle on mini-m4 and write MP4 + JSON proof to `results/e2e/`. `--rune-hud` launches the agent with the Rune overlay instead of the Core Animation HUD, to see the shared HUD logic as Windows/Linux draw it. [End-to-end harness](#end-to-end-harness-cargo-xtask-e2e) |
| `cargo xtask model status\|fetch\|verify\|import [<id>\|<dir>] [--dev] [--adapter <id>] [--root <dir>]` | Developer entry point to the model registry in the profile's data dir ([04 §6](04-models-runtime.md)). `fetch` downloads a catalog model from its pinned HTTPS URLs (resumable, SHA-256 checked), reusing verified files from `$PARLIQ_MODELS/nemotron-en` and `~/parliq-models/nemotron-en` first. `verify` re-hashes and rewrites the receipt. `import` installs a directory with a `manifest.json` (verified against it; catalog ids must match this build's pins), or a bare S1-layout directory matched to a catalog model by its files. `--in-place` isn't built yet. The agent migrates the S1 fetch by itself on first launch. Only xtask enables parliq-store's `download` feature (ADR-049). |
| `cargo xtask bench <spec> [--timing-mode background\|interactive] [--passes N] [--label <host>] [--record]` | Run isolated developer fixtures from `bench/specs/<spec>.json` through `parliq-worker` (offline replay, fresh worker per candidate) and write `results/bench/<run>/scorecard.{json,md}`; `--record` also writes `bench/labs/<host>/`. Attaching to agent-owned Labs runs and `--export` come later. [Labs](09-labs.md) |
| `cargo xtask lint` | Validate workspace and generated resources. Check the resolved normal dependency graphs per target for default and worker-feature builds. **macOS agent:** may link Rune (and its wgpu/Metal path); fails on GPUI (unless the fallback build is selected) and on any optional inference runtime (`ort`, `transcribe-cpp`, `whisper-rs`). **Windows/Linux agent:** `ort` (`parliq-ort`) is allowed, the other optional runtimes are not. For the portable crates it checks **first-party source and direct dependencies only**: it fails on `cfg(target_os)` in their source and on native binding crates (`objc2*`, `windows*`, `wayland*`, `x11rb`, `zbus`, `cpal`, Accelerate shims) among their direct dependencies. Third-party subtrees are not banned recursively; they're audited against a named allow-list (for example Rune's platform crates and `blake3` under `parliq-ui`), and a new native crate appearing in a portable crate's resolved graph is reported for review. Checks the agent's Rune feature set against [Rune features](#rune-features-for-the-agent-build), plus link inputs and packaging resources. |
| `cargo xtask check-portable` | `cargo check --locked` of the portable crates (`parliq-core`, `parliq-platform`, `parliq-clean`, `parliq-decode`, `parliq-audio`, `parliq-engine`, `parliq-deliver`, `parliq-ipc`) for `x86_64-pc-windows-msvc` and `x86_64-unknown-linux-gnu`. Needs only `rustup target add x86_64-pc-windows-msvc x86_64-unknown-linux-gnu`: `check` doesn't link, and these crates are pure Rust with no C build scripts, so no cross C toolchain is needed. That holds only because native pieces live elsewhere: IPC transport and peer authentication sit behind the `parliq-platform` `IpcTransport` trait (`parliq-ipc` is the codec only), native wakeups, optional `cpal` capture and Accelerate kernels/probes live in platform or backend crates, and `MicDriver::open` takes a raw-block sink trait defined in `parliq-platform`. **`parliq-ui` is excluded until M7:** Rune's graph runs native build scripts (`blake3`, `wayland-sys`, fontconfig, EGL) that need target sysroots, so it's checked natively on the target machines at M7/M8. A portable crate that grows a C dependency fails here and must move it behind a platform or backend crate. It also `cargo check`s `parliq-ort` (the M7/M8 daily engine; its `ort-sys` build script fetches a pinned, hash-checked runtime, so it skips the portable-graph audit) and `parliq-labs`. Runs from M0 in `perf --gate`'s pre-merge set. |
| `cargo xtask fixtures` | Prepare/validate versioned local fixtures and named fast subsets for audio, delivery, cleanup and Labs. [Spikes](12-spikes.md) |

Implementation order is stage resources → sign nested libraries (if any) → sign worker → sign Studio → sign outer app → verify/examine `codesign -d -r- --verbose=4`. Sign each explicitly with `--force --sign <identity> --timestamp=none` for the local certificate. Deep verification is a final assertion. Extract and compare requirements for both app profiles on sequential rebuilds. Keep signing artifacts and private keys outside the source tree. Use a native object compiled against `xcrun --sdk macosx --show-sdk-path` only when needed, linking the relevant framework explicitly. Artifacts from model conversion and the user's model weights remain in their registry, separate from the app bundle.

Install from staging on the same filesystem. Ask the running agent to quit gracefully or report it must exit before replacing mapped files, including Studio and workers. Stop capture safely and drain/restore pending clipboard ownership. On APFS swap the verified bundle into its stable path with `renameatx_np(RENAME_SWAP)`. First install uses rename. If post-swap verification fails, swap the previous valid bundle back. Start by bundle URL through LaunchServices (`open ~/Applications/Parliq.app` is the CLI equivalent). TCC acceptance uses the installed bundle and never `cargo run` from a terminal. This follows Hex's Cargo staging/sign/verify order and Inlay's separate dev identity. [Hex build script](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/scripts/build-app.sh#L69) · [Hex dev identity](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/docs/test-builds.md#L20) · [Inlay local signing](https://github.com/davis7dotsh/inlay/blob/738312067838b723ae89dfcceca4528ba7406e76/scripts/build-app.sh#L41)

### Rune features for the agent build

Both the agent and Studio depend on Rune with `default-features = false` and add back only what they use:

| Feature | Agent | Studio | Why |
| --- | --- | --- | --- |
| `metal-backend` | macOS | macOS | Rune's native Metal renderer; without it Rune draws with wgpu |
| `accessibility` | yes | yes | AccessKit: NSAccessibility, UI Automation, AT-SPI |
| `dbus` | Linux only | Linux only | SNI tray, Settings portal theme and GlobalShortcuts portal on Wayland |
| `svg` | only if icons need it | only if icons need it | resvg rasterization |
| `embedded-fonts` | no | no | We ship Space Grotesk and Departure Mono (saves about 1.25 MB) |
| `ogg-audio`, `avif`, `native-file-dialog`, `macos-background-cursor` | no | no (file dialog returns with v2 file transcription) | Not used |
| `tooling`, `keys-overlay` | debug only | debug only | Headless `--snap`/`--tree` runs stay available in debug builds for agent-checked UI work |

Record the resulting stripped binary sizes in `xtask verify`; the user accepts tens of MB. The pin, the six patches and the feature list move together.

## End-to-end harness (`cargo xtask e2e`)

Added 2026-11-26. It is the proof that a user-visible change works, run on **mini-m4**, from desk-1 over `ssh mini-m4` or through the T3 link. It never replaces the MacBook Pro's perf baseline or the human-only physical sessions.

**Machine setup (done 2026-11-26):**
- BlackHole 2ch is installed and set as the default input.
- ffmpeg 9.1 and `SwitchAudioSource` are installed.
- Screen Recording is granted to `sshd-keygen-wrapper` and T3 Code. Capture was verified with and without a Screen Sharing session: headless, the mini shows a 1920×1080 display, and while someone is connected a 4K virtual display. Always scale the recording to 1920 wide so runs compare.
- The dev bundle's own Microphone, Accessibility and Input Monitoring grants are one human Screen Sharing step the first time each identity is installed (`ACTION NEEDED on mini-m4:`). The stable `Parliq Local Signing` identity keeps them across rebuilds.

**One scenario run:**
1. `xtask bundle --dev --install` with the `dev-harness` cargo feature. That feature exists only in dev bundles (`app.parliq.agent.dev`, its own data dir), so harness takes never mix with real history or stats.
2. Start the screen recording: `ffmpeg -f avfoundation -capture_cursor 1 -framerate 30 -i "0:none" -vf scale=1920:-2 -pix_fmt yuv420p results/e2e/<run>/run.mp4`. The capture is stopped with `q` on stdin so the MP4 is finalized.
3. Launch the dev app and the target: the **instrumented target app** from [10](10-performance.md) (`tools/target-app`; `xtask perf` builds it as `target/perf/Parliq Target.app` and launches it with `open`), which writes the exact received text, focus changes and Mach-ns timestamps to JSONL (no TCC needed), plus TextEdit as a real-app smoke target that is checked from the video frames.
4. Drive the gesture through a `Ctl` client with `ControlEdge { source: "harness" }` ([06 §Linux control edges](06-delivery.md), [02b](02b-data-ipc.md)): send `down`, wait for the `listening` state from Studio IPC, play the fixture WAV into BlackHole (`ffmpeg -re -i <fixture>.wav -f audiotoolbox -audio_device_index 0 -`), then send `up`.
5. Assert:
   - exact text in the target, matching the fixture's expected cleaned output;
   - the take row: outcome, `start_coverage`, and the `◆`/`✂?` evidence where the scenario expects it;
   - no clipboard change after restore;
   - the HUD states in order, from the IPC event log.
6. Write `results/e2e/<run>/verdict.json` (scenario, commit, pass/fail per assertion, timings, paths) and keep the MP4. Runs are kept locally and are not committed.

**Each run has its own History.** Every launch in an `e2e` or `perf` run passes the dev-harness flag `--harness-history-dir results/<kind>/<run>/history`, so the database and take spool are the run's own. Parallel checkouts share one dev profile, and a branch with a newer schema would otherwise migrate the shared store under every other checkout's runs (seen twice during M1–M4). Models and the timing log stay in the profile directory.

**Scenarios grow with the milestones:**
- `hello` (M1: hold, "hello world", the text lands in both targets);
- `first-word-warm` / `first-word-cold` (M1/M2: rapid-start fixtures, coverage and markers);
- `list-numbered` and `kept-as-said` (M3);
- `draft-secure-field` (M1: secure field → draft, Paste Last);
- `recover-after-kill` (M1: SIGKILL mid-take after a spool checkpoint, relaunch; recovery offers one draft with the fixture's words, nothing reaches the instrumented target on restart, and Paste Last then delivers exactly the recovered text);
- `quit-drain` (M1, 06 Quit: the harness `quit` edge runs the menu's drain on a held take; it's kept as a draft, the agent exits within ~2 s, nothing is pasted, and after a relaunch nothing is left to recover and Paste Last delivers the draft);
- `onset-cold` (M1: speech before a cold press → `start may be cut` during the take and on the outcome line);
- `cancel` (M1: Esc on an accepted take → `cancelled` for 2 s, nothing delivered);
- `warming-model` (M1: the dev agent's engine load is held back 6 s with `--harness-load-delay-ms`, so the take's processing shows "warming model", then the text lands);
- every run also checks that each finished take wrote one physical-take timing line marked `not_physical` and free of the take's text (10 §3.1c);
- `cold-after-park` (M2: the agent runs with `--warm-dwell-ms 4000`; a take from launch `Parked`, the dwell parks the model, and a second take reloads it on the press and still pastes "hello world"; the take rows carry `engine_at_press`, and the event log carries the `{"engine": …}` residency changes);
- `settings-live` (M4, 02b settings and IPC: after two takes, the second starting warm under the default 120 s window, `cargo xtask ipc`'s client sets `audio.warm_window = off` while the agent runs; the subscriber gets the `settings` invalidation and the status delta, the warm mic stops at once, and the next take starts cold under the new revision with no window after it; the default is restored. Every scenario starts by resetting settings to the defaults);
- `pressure-park` (M2: Keep hot; an injected `{"pressure":"warn"}` parks a Warm model, `normal` loads nothing, and the next press reloads and pastes);
- `retention` (M4, 02b rules 3–5: three takes, a drained Quit, then with the agent stopped two takes' `accepted_at_ms` move back 31 days in the dev DB and one is pinned; on relaunch the startup retention pass unlinks the aged take's spool directory and marks its audio `gone`, its text stays, and the pinned and fresh takes keep their audio; also writes `retention.json`);
- `studio-history` (M4: a "hello world" take, then the harness's `{"studio":"open"}` runs the menu's Open Studio action; Studio starts from `Contents/Helpers` with the agent's `--socket`, its log shows History loaded over IPC with the take and the detail's outcome line, a `studio.png` still and the MP4 frames show the list and detail, Studio exits on a Quit Apple event and the agent keeps running; posting ⌘W would need a System Events automation grant, a TCC prompt, so window close stays on 13's manual checklist);
- `studio-actions` (M4, 02b §Studio IPC: the agent runs with the fixture rule `friday=5`; a fillers take (one held edit) and a hello take, then Open Studio with `"args": ["--harness-script", …]`. Studio's `dev-harness` feature (dev bundles only) runs the script through the key handlers: pin the fillers take, apply its held edit, re-run it, delete the hello take, wait for the `Navigate` a second Open Studio sends, close the window. The run's database shows the pin, the `original → held_override → rerun` versions, the `held_overrides` row, no new delivery attempt, the deleted row and its unlinked spool directory; the clipboard holds the applied text Studio copied; the agent logs every action and the saved UI state, and a reopened Studio restores the selection);
- `per-app-style` (M4, 02b `cleanup.per_app_style`: a fillers take into TextEdit is Light; `cleanup.per_app_style` then maps `com.apple.TextEdit` to Verbatim over IPC, and the next take keeps "um"/"uh" exactly as transcribed, records the new settings revision, and History shows both resolved styles);
- one per later user-visible feature.

`cargo xtask perf studio-open-close` (10 §3 scenario 12) samples the agent with Studio closed, open and 3 s after close, and Studio while open; it fails if Studio doesn't exit or the agent's `phys_footprint` moves more than ±1 MiB.

**Limits:** harness edges are injected, so they never count as physical key timing. E2E timings are functional (M4, synthetic edges) and never pass a [10](10-performance.md) budget, which is measured on the M1 Pro.

## Permissions and degraded behavior

Requests originate in the agent after a user action from onboarding/settings. Recheck at first launch, after returning from System Settings, after tap failure or source interruption, and while the onboarding checklist is visible (at most **initial** 1 Hz). Report status by capability and functional probe. Core ML speech inference from local PCM does not require a Speech Recognition grant.

| Capability | Exact APIs on the agent | Degraded behavior |
| --- | --- | --- |
| Microphone | `+[AVCaptureDevice authorizationStatusForMediaType:]` with `AVMediaTypeAudio`, then `requestAccessForMediaType:completionHandler:` when requested and undetermined. Audio test starts the selected AUHAL for a bounded visible meter session. | Denied/restricted stops capture and points to Microphone settings. Keep History, Labs and playback usable. A grant plus no frames remains a device test failure. |
| Accessibility reads | `AXIsProcessTrusted()` and an explicit guided `AXIsProcessTrustedWithOptions` prompt. Probe a bounded focus/selection read on a known nonsecure test field over the AX worker. | Report AX context and evidence unavailable. Posting capability and field safety are decided separately. |
| Input Monitoring / listen | `CGPreflightListenEventAccess()`, `CGRequestListenEventAccess()` and a listen-only `CGEventTapCreate` that observes the designated physical press. | Offer in-app/menu capture. Report unavailable, denied or temporarily blocked by Secure Input separately. |
| Active tap | On a user-initiated input test create and enable the active session tap on its dedicated CFRunLoop. Observe a designated test gesture and verify suppression in the onboarding test target. Stop the test tap and restore the normal registration. | Use a healthy listen-only tap if available and show that shortcuts and Esc may reach the app. If neither tap works offer manual capture. |
| Synthetic event posting | `CGPreflightPostEventAccess()`, `CGRequestPostEventAccess()` on explicit user action if needed, plus a one-shot verified synthetic paste into a known app-owned onboarding test field. | Keep draft or offer explicit Copy when posting is unavailable. A separately safe app-level route with AX unavailable can yield an unconfirmed outcome. |

Use System Settings pane links through `NSWorkspace.openURL:` where validated on the installed macOS. Fallback guidance points to Privacy & Security → Microphone, Accessibility, or Input Monitoring. Distinguish actual service denial from a valid grant with nonworking hardware, unavailable focus or Secure Input. A failed capability test after a known successful identity/path can indicate a stale grant, as can a verified signing or path change. Present it as a possible stale grant. Keep microphone, listening, active tap, AX and posting as five independently observed statuses. Record the last successfully verified bundle path, certificate/requirement identifier and permission results locally. At inspection, get the static identity with `SecStaticCodeCreateWithPath`, `SecCodeCopyDesignatedRequirement`, and `SecRequirementCopyString`. Compare against the current installed app and the stored successful probe. Control Centre indicators and the TCC UI remain OS-owned.

On an explicit repair action, show the affected service/bundle and use bundle-scoped `/usr/bin/tccutil reset <service> <agent-bundle-id>` for the selected supported service (`Microphone`, `Accessibility`, `ListenEvent`), then request again when appropriate. For active-tap or posting failures identify the underlying service if verified on this OS, or direct the user to the relevant Settings pane and rerun the failing test. A failed probe triggers no automatic reset. If that command fails or a relaunch is required, show manual removal/re-add and restart steps. Do not reset unrelated applications or attempt direct TCC database edits. Refresh the status after wake/unlock and between permission-flow steps. [Hex permission checks](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/src/desktop/permission_guide.rs#L24) · [Inlay permission probes](https://github.com/davis7dotsh/inlay/blob/738312067838b723ae89dfcceca4528ba7406e76/Sources/Inlay/System/Permissions.swift#L5)

## System notifications, memory pressure and QoS

- Observe `NSWorkspace.willSleepNotification`, `didWakeNotification`, `sessionDidResignActiveNotification`, `sessionDidBecomeActiveNotification` and display sleep/wake. Immediately invalidate automatic delivery and stop/flush audio on session inactivity/sleep. Validate actual screen-lock transition coverage on the target. If session notifications miss same-user lock, listen to target-verified distributed screen-locked/unlocked notifications as supplemental interruption signals and treat capability loss/inactive session as independent reasons to stop. On wake, check console/permission readiness and wait for a fresh physical press. Avoid relying on an undocumented lock notification as a security gate.
- Register `dispatch_source_create(DISPATCH_SOURCE_TYPE_MEMORYPRESSURE, 0, DISPATCH_MEMORYPRESSURE_NORMAL | DISPATCH_MEMORYPRESSURE_WARN | DISPATCH_MEMORYPRESSURE_CRITICAL, queue)`, activate it, and read flags with `dispatch_source_get_data`. Handler posts a coalesced event. When multiple severity bits are present, process the highest first and allow normal policy after a subsequent Normal event. No model or file destruction on the dispatch handler. Coordinator parks idle weights on Warn and asks active work to park on completion. Critical stops the bench, releases caches and preserves/defers any accepted take whose active engine cannot proceed safely. Stop handlers/listeners before tearing down their owner. [Residency](04-models-runtime.md)
- Set thread work class via `pthread_set_qos_class_self_np`. Use user-interactive for the dedicated input tap and engine work on an active Take, user-initiated for ingress and AX prep, utility for retention and background QoS for the normal Labs worker. Only explicit idle `cargo xtask bench --timing-mode interactive` runs request `PRIO_DARWIN_PROCESS = 0` and `QOS_CLASS_USER_INTERACTIVE` on the measurement worker. A physical talk press ends that timing interval and invokes the ordinary pause/hard-stop policy. Exclude interrupted intervals from the idle timing cohort. Report effective timing mode and QoS in the trace. The dedicated HAL thread retains OS scheduling. Scope and restore QoS around role changes. Log return codes and actual class. Inspect `getpriority(PRIO_DARWIN_PROCESS, 0)` at process entry (including the worker) and diagnose inherited background process policy. For the agent, a latency-sensitive daily worker or an explicit idle timing worker, try clearing unexpected inherited background process policy with `setpriority(PRIO_DARWIN_PROCESS, 0, 0)` and recheck. Preserve intended background policy for normal Labs. QoS influences scheduling and provides no P-core guarantee. Confirm under load on the real host. [Hex background policy measurements](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/docs/plans/engine-service.md#L119)
- During dictation load, active capture/inference and required tail-delivery work hold an `NSProcessInfo.beginActivityWithOptions:reason:` with `NSActivityUserInitiatedAllowingIdleSystemSleep`, and pair with `endActivity:` on all terminal paths. Quiet idle releases the activity and HUD timers. Reinstall/remove the tap source on its dedicated loop and invalidate physical generation before it stops. Main shuts down native UI/pasteboard only after the release handshake with the tap owner. Wrap Objective-C work on Rust-owned threads in scoped autorelease pools. Graceful Quit closes admission, ends active recording with recoverable audio, settles/yields clipboard ownership, cancels or joins workers, flushes store and then tears down native registrations.

## Acceptance tests

1. Bundle/verify the normal and dev apps twice with different executable contents, fixed IDs and a stable signer. Compare designated requirements and run functionality using the installed copy. Microphone, event listen, AX and posting grants persist across an ordinary rebuild. Run the same gate for Personal Team if local self-signing fails. Record concrete OS/signing evidence in [Spikes](12-spikes.md).
2. Deny/revoke each permission separately, return from System Settings, and exercise active/listen-only fallback, device failure, Secure Input and bundle-scoped stale-grant repair. Verify no AX reads of protected field text, no paste into protected fields and accurate AX/posting status. Studio and worker initiate zero TCC prompts.
3. Launch Studio by nested URL, close and reopen, and interrupt worker. The agent's process/identity and armed hotkey remain available. Test wrong UID/mode, stale socket and excessive temp-path length. Dev isolation holds while both apps have stored data.
4. Inject Warn, Critical and Normal events, sleep/lock with an active capture and suspend or throttle worker. Observe QoS diagnostics, handle lifecycle and recoverable Spool state. Measure parked/active footprint with the app, Studio and worker instrumented separately. [Performance](10-performance.md)

5. Install the nested Rune build and test app open/quit/reopen, actual first visible frame, IME, VoiceOver, 5,000-row scroll and both font faces from main-bundle paths. Inspect load commands and initialized graphics resources for the agent separately. [UI spike](../_reviews/S-ui-spike.md)
6. In the installed agent, the Rune HUD overlay never takes key focus or activates Parliq, stays above full-screen spaces, presents nothing while hidden, and meets the S-UI2 reveal and metering budgets. The Rune floating editor accepts IME composition and VoiceOver focus with Studio closed, and releases its GPU resources when closed. The `NSStatusItem` keeps working while Rune owns the main loop.
7. `cargo xtask check-portable` passes for both non-macOS targets on the eight portable crates, and `xtask lint` rejects a deliberately injected `objc2` import in `parliq-clean` and a direct `libc` peer-credential call in `parliq-ipc`.

## Windows and Linux (M7/M8)

Ports start after M6 and never block a macOS decision. They reuse every portable crate, the Rune UI (`parliq-ui`), the schema, IPC and the outcome semantics; only `parliq-windows` / `parliq-linux` and the daily engine change. Budgets for these platforms are set from M7/M8 measurements ([10](10-performance.md)). Spikes P1 and P2 come first ([12](12-spikes.md)). Mechanism details are owned by [03](03-audio.md), [04](04-models-runtime.md), [06](06-delivery.md) and [13](13-ui-design.md); this table is the build-side summary.

| Concern | Windows (M7, desk-1: KVM VM for build/functional tests, dual-boot drive for measurements) | Linux (M8, Hyprland on Omarchy desk-1 first; X11 second; GNOME/KDE best-effort) |
| --- | --- | --- |
| Hotkey | `WH_KEYBOARD_LL` on its own message-loop thread. No permission, but UIPI hides keys typed into elevated windows. Default **Right Ctrl** (Right Alt is AltGr on Belgian AZERTY; left Alt opens menus) | GlobalShortcuts portal **first, where it grants the talk key with both `Activated` and `Deactivated`** (one-time desktop approval dialog; revocable in desktop settings; Parliq shows the bound trigger or "not granted"); otherwise a compositor bind with press and release running `parliq ctl down` / `parliq ctl up` over the socket (example below). evdev with the `input` group is an opt-in fallback with a privacy warning (it reads every key). X11: XInput2 raw events. Default **Right Ctrl** |
| Capture | WASAPI shared mode behind `MicDriver` | PipeWire (native, or ALSA compat) behind `MicDriver` |
| Daily engine | `parliq-ort` (ONNX Runtime) linked into the agent: DirectML EP, CPU EP fallback. Our mel, tokenizer and TDT decoder; ORT runs encoder/decoder/joint graphs only. `transcribe.cpp` (Vulkan/CPU) as fallback and Labs comparator | `parliq-ort`: CPU EP, CUDA EP where present. `transcribe.cpp` (Vulkan/CPU) as fallback and Labs comparator |
| Paste | Clipboard transaction with `GetClipboardSequenceNumber` as the `changeCount` analogue, then `SendInput` Ctrl+V | Wayland: `ext`/`wlr` data-control clipboard plus virtual-keyboard Ctrl+V; `zwp_input_method_v2` commit as an alternative on wlroots; RemoteDesktop portal on KDE/GNOME. X11: XTest |
| Verify | UI Automation (TextPattern / value) where exposed; expect more `Unconfirmed` | AT-SPI where exposed; expect mostly `Unconfirmed` |
| HUD overlay | Rune overlay: topmost tool window, `WS_EX_NOACTIVATE`, click-through | Rune overlay: layer-shell (overlay layer, input region = **only the toggle-chip hit regions**, everything else click-through); XWayland override-redirect without layer-shell; X11 override-redirect with an input shape limited to the chips |
| Tray / menu | Rune `Tray` (`Shell_NotifyIcon`) | Rune `Tray` (StatusNotifierItem; Waybar on Omarchy) |
| Permissions | None for hook, capture or `SendInput`; Windows microphone privacy toggle must allow desktop apps | None for portal/bind routes; `input` group only for the evdev opt-in; PipeWire access via the user session |
| Autostart | `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` | XDG autostart entry or a systemd user unit |
| Store / socket | `%APPDATA%\Parliq` (owner-only ACL); `IpcTransport` = named pipe with client SID check | `$XDG_DATA_HOME/parliq` (0700); `IpcTransport` = Unix socket in `$XDG_RUNTIME_DIR` with `SO_PEERCRED` |
| Build and signing | `x86_64-pc-windows-msvc` with the Visual Studio C++ build tools; no signing for local builds (SmartScreen only applies to downloaded files) | `x86_64-unknown-linux-gnu` (or aarch64); system libs: PipeWire, wayland-client, libxkbcommon, x11/xcb for X11; a Vulkan driver only if the `transcribe.cpp` route is built; ORT shared library. No signing |

Hyprland press/release bind for the default hotkey (the compositor route, used when the portal doesn't grant the key with press and release):

```ini
# ~/.config/hypr/hyprland.conf
bind  = , Control_R, exec, parliq ctl down
bindr = , Control_R, exec, parliq ctl up
```

`parliq ctl down|up` sends a **typed, authenticated control edge** (peer-credential checked by `IpcTransport`; wire format in [02b](02b-data-ipc.md#studio-ipc)). The single counter and ordering spec is owned by [06 §Linux control edges](06-delivery.md#linux-control-edges-m8): the edge carries the agent's instance epoch, a `seq` from one per-user counter file under `flock`, and a `CLOCK_MONOTONIC` stamp taken at process start before the lock. A `Down`/`Up` pair is accepted only when `seq` order and stamp order agree; a delayed `Down` that wins the lock after its `Up` is ambiguous and cancelled. Clock provenance (`cli_monotonic`, `portal_ms` with undefined base, or `agent_arrival`) is recorded on the take, and latency reports mark these cohorts `edge=ipc` or `edge=portal`. A `down` with no `up` times out after **initial** 60 s and closes as latched-cancel → Draft; edges from a previous agent instance are rejected by epoch. Portal edges arrive in-process and ordered; their timestamps are used as hints and the fence is stamped on arrival. If the portal can't bind bare Right Ctrl, onboarding offers a tested non-modifier key. Each route (portal, compositor bind, evdev; paste via virtual keyboard, input method, RemoteDesktop, XTest) is qualified separately in P2. The xtask commands keep their names; `bundle`, `sign` and `verify` become no-ops or per-OS layout steps on these targets (a plain directory install under the per-user data dir).

## R2 changes

- The agent links Rune: Rune floating editor (and the Rune HUD overlay on Windows/Linux, or with `--rune-hud` for comparison runs); `NSStatusItem` stays objc2. S-UI2 tripped on the M1 Pro, so the macOS HUD is the Core Animation panel in `parliq-macos` (ADR-040). GPUI is the fallback for every other Rune surface.
- `xtask lint` agent rule rewritten per target; it also bans native crates and `cfg(target_os)` in portable crates.
- New `xtask check-portable` for Windows and Linux targets from M0.
- New Rune feature table for the agent and Studio builds.
- New acceptance tests 6–7 and a Windows and Linux (M7/M8) section with the per-OS mechanism table and a Hyprland bind example.
- R2b: `check-portable` covers the eight portable crates incl. `parliq-platform`; `parliq-ui` waits for native M7/M8 checks. `lint` checks first-party source and direct deps; third-party subtrees use an allow-list.
- R2b: Linux control edges are typed, authenticated, sequence- and `CLOCK_MONOTONIC`-stamped with recorded provenance and a 60 s lost-release timeout; reference links pinned to Hex/Inlay SHAs.

## R2c changes

- Linux hotkey guidance is portal-first where it grants press and release, else compositor bind; portal grants documented.
- Control-edge ordering links to the single spec in 06 (instance epoch, shared `flock` counter, ambiguous pairs cancelled).
- HUD overlay input regions cover only the toggle chips (no empty input region).
