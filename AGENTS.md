# AGENTS.md: Parliq

This is the starter for the new repo. Copy it to the repo root (the whole planning folder goes to `docs/plan/`) and keep it current.

## What this is
Parliq is a local voice dictation app written in Rust. v1 targets macOS (milestones M0–M6); the code is portable from M0 so Windows (M7) and Linux (M8) ports follow:
- hold a key, wait for the bubble to say **listening** (instant when the mic is warm), speak, release, and the text is pasted into the focused app;
- the first word is never silently lost, and every cleanup edit is guarded ("kept as said" when it can't be proven safe);
- English first, Belgian Dutch optional;
- local models only.

It's a personal side and portfolio project:
- MIT licence, public source;
- no releases, no notarization, no outside contributors.

## Machines
- **MacBook Pro M1 Pro** (32 GB, macOS 27): the developer's daily machine and the **performance baseline**. Every budget in `10-performance.md`, every ANE-placement gate (1st-gen ANE rules in `04`) and every live dictation session is measured here. A number from the M4 mini never passes an M1 Pro gate.
- **desk-1** (Omarchy/Arch, Hyprland, Ryzen 5 7600X, 30 GB, RTX 3060): the main dev box. Portable crates, `parliq-clean`, `check-portable`, and the Linux port (M8) build and run here. Rust comes from rustup only; `just`, `cmake`, `ninja` and `mold` come from pacman, and `cargo-nextest` and `sccache` from mise. mold is the linker (user-level `~/.cargo/config.toml`).
- **mini-m4** (Mac mini M4, 16 GB, macOS 27, Xcode 27.2): the macOS build and test host. Everything that needs the macOS SDK, Xcode tools (`coremlc`, `codesign`), Core ML, TCC or the HUD runs here, either over `ssh mini-m4` from desk-1 (Tailscale, key auth, and `~/.zshenv` puts cargo and Homebrew on PATH) or through the T3 link. It is at another location and **will never have a microphone**. Automated audio tests on it play fixtures into **BlackHole 2ch**, which is installed and set as the default input; ffmpeg 9.1 plays into it with `-f audiotoolbox -audio_device_index 0`, and `SwitchAudioSource` picks devices. `~/bin/pq-loopback-test.sh` re-checks the loopback (verified at -18 dB on 2026-11-26). Screen Recording is granted to `sshd-keygen-wrapper` and T3 Code, so ffmpeg (`-f avfoundation -i "0:none"`) records the screen over `ssh mini-m4` and through the T3 link, and every real-mic, hotkey or rapid-start session (S8, S-UI2, S9) runs on the MacBook Pro M1 Pro. TCC prompts and other on-screen dialogs appear only on the mini's screen; the developer handles them over Screen Sharing, but only when told (see Human-only steps).
- **Windows (M7):** Windows 11 on desk-1, a KVM/QEMU VM for builds and functional tests and the dual-boot drive for every measured number. Never take budgets from the VM.
- **legion** is off-limits; it runs other services.

## Priorities (in order; the higher one wins a conflict)
1. **Speed.** The metric is physical key-up → text observed in the target app.
2. **Minimal footprint,** idle and while dictating: RAM, CPU, GPU and energy.
3. **Accuracy.** Cleanup with guards must never change meaning.

## The spec
The whole planning folder is copied to `docs/plan/`, so relative links keep working; the spec docs are in `docs/plan/docs/`, and history (briefs, reviews, research) is in `docs/plan/_brief/`, `_reviews/`, `_research/`. Read the owner doc before touching a subsystem:

| Area | Doc |
|---|---|
| Product and acceptance criteria | `01-product.md` |
| Processes, threads, core types, crates | `02-architecture.md` |
| SQLite schema, settings, IPC, worker protocol | `02b-data-ipc.md` |
| Capture, pre-roll, release fence, spool | `03-audio.md` |
| Engines, Core ML, decoder, registry, residency | `04-models-runtime.md` |
| Incremental decoding, cadence, DTX | `05-streaming.md` |
| Hotkey, delivery, clipboard, outcomes | `06-delivery.md` |
| Cleanup pipeline, guards, fixtures | `07-cleanup-guards.md` |
| Signing, TCC, bundles, `xtask`, per-OS mechanisms | `08-platform-build.md` |
| Labs bench | `09-labs.md` |
| Budgets and measurement | `10-performance.md` |
| Meetings, file transcription (v2 only) | `11-v2-extensions.md` |
| Spikes before building | `12-spikes.md` |
| Surfaces, flows, design tokens, Piq | `13-ui-design.md` |
| Build order | `14-milestones.md` |
| Why things are the way they are | `15-decisions.md` |

If the code and the spec disagree, fix one of them in the same change. Record new decisions as ADRs in `15-decisions.md`.

## Hard rules
- **Privacy.**
  - No cloud anything: no network calls except explicit model downloads from pinned URLs with SHA-256 checks (the compiled-in catalog, and Hugging Face files the user added, pinned to a commit when added), plus the Hugging Face metadata calls an add makes (revision lookup, file listing, one header range read). Only Hugging Face links can be added; other models come in as files from disk (ADR-111 "models from Hugging Face").
  - No telemetry.
  - No LLM rewriting.
- **Never lose the first word** (accepted gestures).
  - The HUD shows `listening` only when real samples from the selected mic are flowing and the pre-roll ring covers them. Every sample from then on is in the take.
  - Coverage is recorded, not inferred: every take stores `start_coverage` and `start_uncovered_us`, and every partial take is marked (ash `✂?` glyph on the outcome line and in History). Acoustic evidence sets `onset_clip_suspected` (`start may be cut`, shown during the take). Nothing is padded or invented into the transcript.
  - The engine gets a deterministic zero lead-in (manifest `lead_in_ms`) on every path: live, batch, recovery, re-run, worker, Labs.
  - Cleanup never deletes the take's first content word. The exact definition (the first content origin after closed-set fillers and validated structural instructions) is in `07-cleanup-guards.md`.
  - The warm mic window (`audio.warm_window`, default 120 s; treated as off for Bluetooth input) feeds only the in-memory ring: no disk, no engine. An abandoned press never starts it. Owner: `03-audio.md`.
- **Never block the release path.**
  - No allocation, locks, I/O or logging on the CoreAudio HAL thread.
  - The event-tap callback only does constant-time bookkeeping.
  - No disk sync, SQLite wait or spool seal between key-up and the paste. Persistence happens afterwards.
- **Delivery safety.**
  - Never paste twice.
  - After a crash or restart, never auto-paste. Recovered takes are offered, not delivered.
  - `Unconfirmed` is never converted to a draft.
- **Clipboard.** Restore it only if `changeCount` still matches. Never clobber something the user copied since.
- **Cleanup.**
  - Never returns an unverified candidate.
  - A failing guard holds back only the offending patch.
  - Every edit is a typed patch with span, stage, rule id and reason.
- **Agent stays light.**
  - The resident `parliq` agent links Rune (through `parliq-ui`, trimmed features) for the editor, and no other GPU UI toolkit. The HUD is a Core Animation panel on macOS (`parliq_macos::hud`, ADR-040: Rune's per-frame cost failed S-UI2) and the Rune overlay on Windows/Linux; both share `parliq_platform::hud`.
  - The HUD presents nothing while hidden (prewarmed, no frame callbacks). The editor releases its GPU surface when hidden. Studio is a separate process that quits on close.
  - On macOS the agent links no optional inference runtime: `transcribe-cpp`, `whisper-rs` and `ort` belong to `parliq-worker` only, behind cargo features. On Windows/Linux (M7/M8) `parliq-ort` is the agent's daily engine.
  - `xtask lint` enforces these boundaries with `cargo tree`.
- **Portability.**
  - No `cfg(target_os)` and no native bindings (objc2, `windows-sys`, wayland/x11, zbus) outside the platform crates (`parliq-macos`, later `parliq-windows`, `parliq-linux`) and engine-backend crates (`parliq-coreml`, `parliq-ort`, `parliq-backends`).
  - Portable crates go through the `parliq-platform` traits (including `MicDriver` with a preallocated raw-block sink, and `IpcTransport` for sockets/pipes and peer authentication). `xtask check-portable` must stay green from M0 for `parliq-core`, `parliq-platform`, `parliq-clean`, `parliq-decode`, `parliq-audio`, `parliq-engine`, `parliq-deliver` and `parliq-ipc` (codec only). `parliq-ui` is checked natively on the target machines from M7, because Rune's graph needs native build scripts.
  - There's no Swift. Native macOS calls are Rust through objc2.
- **Platform.**
  - Only the agent requests TCC permissions: Microphone, Accessibility, Input Monitoring.
  - The agent is a windowless Rune app: Rune overlay specs (the editor; the HUD on Windows/Linux) are registered with `App::overlay` before `try_run`, and other threads feed them owned messages through overlay handles. The macOS HUD's panel and layers live on main and are fed through the main dispatch queue.
  - Only main-thread-only native objects (the `NSStatusItem` and its retained targets) live on main. AX work stays on the AX worker. Native inference objects (`Retained<MLModel>`) stay on the engine thread; other threads hold a `Send` command handle. APIs say so.
- **Text and numbers.**
  - Dictated text, transcripts and trusted numbers are never animated or scrambled.
  - Performance claims come from `xtask perf` output, never typed by hand.

## Layout
```
crates/  parliq-core  parliq-audio  parliq-engine  parliq-coreml  parliq-decode  parliq-clean
         parliq-deliver  parliq-store  parliq-labs  parliq-ipc  parliq-platform  parliq-ui
         parliq-macos  parliq-ort  parliq-backends
         [parliq-windows: M7]  [parliq-linux: M8]
apps/    parliq (agent: HUD + Rune editor)  parliq-studio (Rune)  parliq-worker  [parliq-cli: v2]
tools/   xtask  target-app (instrumented perf/e2e target)  convert/ (dev-time Python, coremltools)
assets/  fonts, piq sprite grids, dither scenes
fixtures/ audio fixtures, personal corpus (gitignored), cleanup cases
docs/plan/ this whole planning folder (spec in docs/plan/docs/)
```

## Commands
The full list is in `08-platform-build.md`.
```sh
cargo xtask doctor          # toolchain, SDK, signing identity, TCC state
cargo xtask bundle          # build + assemble Parliq.app (Studio embedded) + sign
cargo xtask update          # daily install: refuse local changes, pull --ff-only, bundle --install (waits for idle)
cargo xtask verify          # codesign/entitlements/bundle checks
cargo xtask lint            # clippy, fmt, dependency-boundary checks
cargo xtask check-portable  # cargo check of portable crates for Windows and Linux targets
cargo xtask fixtures        # fetch/check audio fixtures
cargo xtask model fetch     # model registry: pinned HTTPS fetch (status|fetch|verify|import, --dev)
cargo xtask perf <scenario> # signposts + footprint/energy, writes results/
cargo xtask e2e <scenario>  # mini-m4: real dev app, BlackHole audio, harness key edges, MP4 + JSON proof in results/e2e/
cargo xtask bench <spec>    # Labs bench from the CLI
cargo xtask tokens          # design tokens → Rust + CSS
cargo xtask assets          # Piq atlases, dither scenes, glyph checks
cargo test -p parliq-clean  # the cleanup fixture suite; must stay green
```

**Parallel checkouts:** a worktree other than `~/Code/p/Parliq` sets `PARLIQ_MINI_DIR=Code/t/<name>` for every `cargo xtask mini …` / `mini-sh …` call, so its mini-m4 copy (and `target/`) is its own. `cargo xtask mini bundle|s8|s9|sui2|e2e|perf` takes the mini-wide lock `~/Code/t/locks/mini-app`, because there is one installed `Parliq Dev.app` and one set of TCC grants; never install or launch the dev bundle on mini-m4 any other way.

**Done means:** a change counts as done only when `cargo xtask lint` (includes fmt and clippy), `cargo test` for the touched crates (always `-p parliq-clean` if cleanup changed), and `cargo xtask check-portable` pass. If the change touches a path with a budget in `10-performance.md` (capture, engine, cleanup, delivery, HUD), `cargo xtask perf <scenario>` must also pass for the matching scenario. **From M1 on, a change a user can see or feel (capture, HUD, cleanup output, delivery, settings that change behaviour) is done only when its `cargo xtask e2e` scenario passes on mini-m4 and you have checked the proof yourself** (see Testing policy).

## Testing policy
The app must be proven by using it, not by a pile of unit tests.
- **Unit tests only where logic has real edge cases:** the cleanup guards and fixtures (`parliq-clean`), sample/fence/timestamp math, the delivery and hold/latch reducers, schema migrations, codecs. Table-driven tests over named fixtures are preferred to many tiny tests.
- **Every new test names what it protects** in a one-line comment: an acceptance criterion (`AC-…`), a fixture ID (`C…`, `S…`) or a bug. If it can't name one, don't write it.
- **Don't write:** tests that restate the implementation, mocks of our own crates, tests of trivial getters/constructors or serde round-trips of plain structs, snapshot tests nobody reads, or tests added only to raise coverage. Delete such tests when you meet them.
- **Prefer integration tests through real crate boundaries:** a fixture WAV through `parliq-audio` → `parliq-engine` → `parliq-clean` → the delivery reducer, asserting outcomes and text.
- **End-to-end proof (`cargo xtask e2e <scenario>`, 08 §End-to-end harness)** runs the real dev bundle on mini-m4. Afterwards **look at the evidence**: read the JSON verdict, extract frames from the MP4 (`ffmpeg -i run.mp4 -vf fps=2 frames/%03d.png`) and inspect the ones that matter (bubble states, pasted text, `◆`/`✂?` markers). Your final message gives the scenario, pass/fail, the MP4 and JSON paths, and one line on what the frames show. Never claim a UI or delivery change works from unit tests alone.
- **Not provable by the harness:** physical key timing, a real voice and real-mic onset. These stay human-only sessions on the MacBook Pro (S8, S-UI2, S9); ask for them with `ACTION NEEDED on mbp-m1:`.

## Agent routing (which model does what)
The owner approved cross-provider delegation (2026-11-27). The thread's own model (normally Claude Opus 5.5, high effort) keeps everything that writes or judges code: design, implementation, merges and conflict resolution, desk-1 perf and speed work, spec and ADR changes, and the final "done" call. Hand these to other models with T3 `delegate_task` (call `orchestrator_capabilities` once per thread first; ids as of 2026-11-27):

| Task | Model |
|---|---|
| Watching mini-m4 runs: `xtask mini lint/e2e/perf`, lock waits, ssh-255 retries, reading `verdict.json`/`report.json`, reporting pass/fail with paths | Codex `gpt-6.2-sol`, `reasoningEffort: high` |
| Computer and browser use: clicking through app windows on mini-m4 (Hex Test, Studio exploratory QA, Parliq Dev), web pages | Codex `gpt-6.2-sol`, high |
| Video and frame analysis of e2e MP4s (bubble states, pasted text, Piq placement, `◆`/`✂?` markers) | Antigravity `gemini-4-neon`, `thought_level: high` (fallback: Codex `gpt-6.2-sol` high) |
| Second-opinion review of a branch before merging (give it the diff, not your conclusion) | Codex `gpt-6.2-sol` high or `gemini-4-neon` high |

Rules for these children:
- The brief names the checkout, its `PARLIQ_MINI_DIR`, the scenarios, and what pass looks like. Children never commit, push, merge, or edit source.
- The same human-only limits apply: no sudo, no TCC switches, password or Keychain dialogs; stop and report `ACTION NEEDED on <machine>:`. No AppleScript/System Events scripting on mini-m4 (on-screen computer use by a Codex child is allowed). Never auto-paste recovered takes.
- Frame-analysis children return a verdict per check plus the paths of the 1–3 frames that prove it; the parent looks at those frames itself before claiming done (Testing policy still holds).
- On-screen computer use on mini-m4 runs in a child on the mini's T3 environment (its Parliq project at `~/Code/p/Parliq`), not on desk-1. That folder is a git checkout of main with working GitHub auth, also over `ssh mini-m4` (gh token in `~/.config/gh/hosts.yml`, set up 2026-11-27), `xtask mini` rsyncs over it (`.git` excluded), so its tree often differs from its HEAD; refresh it with `git fetch && git reset --hard origin/main` (it holds no work of its own; ignored files such as `target/` and `results/` stay). Since 2026-11-27 the T3 helper `~/.t3/runtime/versions/<version>/t3` has Screen Recording and Accessibility (PostEvent) there. The path carries T3's version, so after a T3 update re-check with `CGPreflightPostEventAccess()` and, if needed, trigger `CGRequestPostEventAccess()` and ask the owner to switch it on.

## Human-only steps
A coding agent can't do these; stop and ask the developer:
- **Notify, don't wait silently.** When a step needs the developer on a machine's screen (a TCC prompt on mini-m4, a Keychain dialog, a physical key press on the MBP), end the turn with a message that starts with **`ACTION NEEDED on <machine>:`**, then says what to click or do, why, and how to confirm it worked (e.g. `cargo xtask doctor` shows the grant). Never poll, sleep or retry while waiting for a human step. Batch the requests: trigger every prompt you will need, then ask once.
- granting TCC permissions (Microphone, Accessibility, Input Monitoring) and re-granting after identity changes;
- physical key presses for hotkey, onset and rapid-start tests (S8, S-UI2, S9);
- recording the personal corpus (S2a) and the synchronized reference recordings for the first-word gate;
- anything that needs `sudo`, such as `sudo powermetrics` for energy runs (S6);
- trusting a new signing identity (the one macOS password dialog). On mini-m4, `Parliq Local Signing` already exists in its own keychain (08 §Local signing); the MBP gets one the same way when hands-on testing starts.

## References (pinned)
Cite these, never a local `/tmp` checkout:
- Hex: `https://github.com/anomalyco/hex/tree/4c07a743dabbf999fad02ff882b428378067753e`
- Inlay: `https://github.com/davis7dotsh/inlay/tree/738312067838b723ae89dfcceca4528ba7406e76`
- Rune: `https://github.com/anomalyco/rune/tree/9d4b4636f1f7e6d172053a0b6469a334c0bfc227`. Read Rune's own `AGENTS.md` and `crates/rune/README.md` before writing UI.

Rune's workspace patches don't reach dependents, so the root `Cargo.toml` needs the same six patches Hex carries (Hex `Cargo.toml` lines 63–68), all at the Rune rev above:
```toml
[patch.crates-io]
winit             = { git = "https://github.com/anomalyco/rune.git", rev = "9d4b4636f1f7e6d172053a0b6469a334c0bfc227" }
sctk-adwaita      = { git = "https://github.com/anomalyco/rune.git", rev = "9d4b4636f1f7e6d172053a0b6469a334c0bfc227" }
parley_engine     = { git = "https://github.com/anomalyco/rune.git", rev = "9d4b4636f1f7e6d172053a0b6469a334c0bfc227" }
wgpu-hal          = { git = "https://github.com/anomalyco/rune.git", rev = "9d4b4636f1f7e6d172053a0b6469a334c0bfc227" }
accesskit_windows = { git = "https://github.com/anomalyco/rune.git", rev = "9d4b4636f1f7e6d172053a0b6469a334c0bfc227" }
accesskit_macos   = { git = "https://github.com/anomalyco/rune.git", rev = "9d4b4636f1f7e6d172053a0b6469a334c0bfc227" }
```
Bump them together with the `rune` dependency rev, as one change.

## Conventions
- **Rust:** Rust 2024 edition, stable toolchain. `clippy -D warnings`.
- **Errors:** no `unwrap`/`expect` in agent code paths, except provably infallible ones with a comment. Use `thiserror`-style typed errors in libraries and one reporting stack at the binaries.
- **Logging:** `tracing` at owner boundaries, and `OSSignposter`-compatible signposts for the latency path, under the subsystem `app.parliq.agent`.
- **Shared types:** they live in `parliq-core`, defined once (see 02 "Core types"). Don't redefine them in other crates.
- **Tests:**
  - Pure crates (`parliq-clean`, `parliq-decode`, `parliq-core`) get exhaustive unit and property tests.
  - The first-word fixtures (07's first-content-word cases, the lead-in parity test) and the explicit-list fixtures must stay green. The live rapid-start gate is a human-run S8 measurement.
  - Platform crates get fixture tests plus the manual checklists in the owner doc.
  - Every bug fix adds a fixture.
- **Commits:** small, one subsystem at a time. Write messages in plain English.
- **Order:** follow `14-milestones.md`, and run the listed spike before building on its assumption.

## When unsure
Choose the option that keeps the release path shorter and the agent lighter. Write down the trade-off in `15-decisions.md`, and keep going.
