# 13 · UI, flows and design system

Author: design sub-agent (Claude Opus 5.5), round E (fix round), 25 November 2026. Review responses for this doc are in [01-product.md](01-product.md) "Review responses".

This is the build spec for every pixel Parliq draws:
- the **HUD bubble**, **held-back popover** and **floating editor**, drawn with **Rune** in the resident `parliq` agent, plus the **menu bar item** (`NSStatusItem` via objc2 on macOS, Rune `Tray` on Windows/Linux);
- **Parliq Studio** (History, Vocabulary, Labs, Settings, onboarding, About), built with **Rune** in the on-demand `parliq-studio` process;
- the **design tokens** shared by both and by the HTML docs. This doc owns them (`parliq-core::design` + `cargo xtask tokens`).

**Related docs:** [01-product.md](01-product.md) (features and acceptance criteria) · [02-architecture.md](02-architecture.md) (processes, threads) · [02b-data-ipc.md](02b-data-ipc.md) (store tables, settings model, `IpcRequest`/`IpcEvent`) · [03-audio.md](03-audio.md) (release fence, mic state) · [05-streaming.md](05-streaming.md) §6.2 (realtime stable/tentative preview) · [06-delivery.md](06-delivery.md) (hotkey state machine and global shortcuts, delivery outcomes and their wording) · [07-cleanup-guards.md](07-cleanup-guards.md) (patches, held-back edits, explicit lists) · [08-platform-build.md](08-platform-build.md) (bundles, fonts, permissions repair) · [09-labs.md](09-labs.md) (bench metrics) · [10-performance.md](10-performance.md) (owns every budget) · [UI spike](../_reviews/S-ui-spike.md) (measured toolkit evidence).

Timings marked **initial** are defaults to tune. Budgets are owned by [10-performance.md](10-performance.md); this doc cites them and gives the design constants (rates, sizes) that serve them.

**Toolkit decision (D3, revised in R2; ADR-026).** Rune draws every Parliq surface, so the same UI code ports to Windows and Linux (M7/M8). Evidence from the [UI spike](../_reviews/S-ui-spike.md) on the M1 Pro:
- **Studio: Rune**, per the user's directive. The fixture's median window order was 233 ms (GPUI 232 ms). At 30 s idle it held 36.5 MiB and < 0.01 % CPU (GPUI 40.0 MiB, 0.76 % CPU, ~120 wakeups/s). Costs: a 24 MiB binary with default features, a 612 ms first trial, and six git patches pinned as a unit (Hex's pin `9d4b4636…`). Studio stays a separate process that quits on close.
- **HUD: a prewarmed Rune overlay** behind the `HudSurface` trait. Fixture: 18.6 ms reveal, 14.8 MiB hidden, 18.5 MiB and 5.7 % CPU while presenting continuously at 30 Hz. Parliq presents only when the meter changes, at ≤ 20 Hz, to reach ≤ 2 % CPU `[unverified, spike S-UI2]`. The user accepts the memory ("a couple of tens of MB is fine"). **Fallback (macOS only):** the AppKit/CALayer HUD measured in the spike (14.3 ms reveal, +0.20 MiB, 0.60 % CPU), behind the same trait, if S-UI2 misses ≤ 3 % CPU or ≤ 24 ms reveal. **S-UI2 tripped it on the M1 Pro (6.6% metering CPU), so the macOS HUD is the Core Animation panel (ADR-040);** Windows and Linux keep the Rune overlay.
- **Floating editor: a Rune overlay with `rune-kit` `TextArea`** in the agent, registered at launch with `prewarm: false`, `release_gpu_when_hidden()` and `KeyPolicy::OnDemand` (all overlay options), so its GPU resources exist only while it's shown. Works with Studio closed. Built in M6b (ADR-032); live IME and VoiceOver passes happen on the M6b build.
- **The agent is a windowless Rune app**, as Hex's is: the HUD, popover and editor overlay specs are registered with `App::overlay` before `try_run`, and other threads feed them owned messages through their overlay handles ([02-architecture.md](02-architecture.md)).
- **Menu bar:** `NSStatusItem` via objc2 in `parliq-macos`, because Rune's `Tray` doesn't support macOS yet. Windows and Linux use Rune `Tray`.
- **Rule:** the agent links Rune and no optional inference runtime on macOS. The HUD presents nothing while hidden. GPUI is the documented fallback for every Rune surface ([08-platform-build.md](08-platform-build.md) `xtask lint`).
- There is no Swift anywhere. Native calls are Rust through objc2 in `parliq-macos`.

Studio specs below are written in tokens, sizes and behaviours. Toolkit notes are marked *Rune:* (the build) and *GPUI (fallback):*.

---

## 1. Surfaces and who renders them

### 1.1 Process and framework map

| Surface | Process | Toolkit | Lifetime | Why there |
|---|---|---|---|---|
| HUD bubble | `parliq` | Rune overlay (`HudSurface`), prewarmed | Built at launch, hidden at idle (presents nothing) | Must appear within one frame of key-down and carry the truthful ready cue (spike: 18.6 ms prewarmed reveal) |
| Held-back popover | `parliq` | Second Rune overlay, `KeyPolicy::OnDemand` | Created on first use, kept | Reached from the HUD and `⌃⌥H` without Studio |
| Floating editor (M6b) | `parliq` | Rune overlay (`prewarm: false`, `release_gpu_when_hidden()`, `KeyPolicy::OnDemand`) + `rune-kit` `TextArea` | Spec registered at launch; GPU resources created on show and released on hide | Receives dictation at its caret; must work with Studio closed; Rune IME, undo, AccessKit |
| Menu bar item | `parliq` | macOS: `NSStatusItem` + `NSMenu` (objc2). Windows/Linux: Rune `Tray` | Always | Static template glyph, zero idle cost |
| Studio window (all tabs) | `parliq-studio` | **Rune** (GPUI fallback) | Launched on demand; **process exits on window close** | Returns Studio's window and GPU memory when closed |
| Onboarding | `parliq-studio` | same | First run, and on demand | Rich layout. Permission **requests** go over IPC to the agent so TCC attributes them to `app.parliq.agent` ([08-platform-build.md](08-platform-build.md)). |
| System prompts | `parliq` | OS | — | Only the agent asks for Microphone, Accessibility, Input Monitoring |

Studio never captures audio, never posts events and never writes SQLite directly. It reads the store and sends typed IPC requests for mutations and live status. The request/event enums and every table it reads are in [02b-data-ipc.md](02b-data-ipc.md); each mutation below links to that contract rather than restating it. Dictating *into* a Studio text field (the Vocabulary test field, the onboarding "try it" field) is ordinary Parliq delivery from the agent.

### 1.2 Surface inventory

| Id | Surface | Section |
|---|---|---|
| HUD | Bubble with Piq, level bars, timer, `ED`/`RT` toggles, status line | §3.1 |
| POP | "Kept as said" popover | §3.1.4 |
| ED | Floating editor | §3.2 |
| MENU | Menu bar item and menu | §3.4 |
| ST-HIST | Studio › History | §3.3.2 |
| ST-VOCAB | Studio › Vocabulary (+ teach sheet, test field; suggestions inbox deferred, ADR-032) | §3.3.3 |
| ST-SET | Studio › Settings | §3.3.4 |
| ST-LABS | Studio › Labs (Bench, Cleanup A/B; experiment cards deferred, ADR-032) | §3.3.5 |
| ST-ONB | Studio › Onboarding checklist | §3.3.6 |
| ST-ABOUT | Studio › About (credits egg deferred, ADR-032) | §3.3.7 |

### 1.3 Rune vs GPUI, and how much of Rune we use

| | Rune (chosen) | GPUI (fallback) |
|---|---|---|
| Who | Anomaly, the authors of Hex; Hex uses the same pin on all three OSes | Zed Industries, built for the Zed editor |
| Distribution | Pre-release, pinned git rev plus six workspace patches; doesn't take PRs | Published crate (0.2.2), no git patches |
| Renderer | Own renderer: native Metal on macOS, wgpu elsewhere; own text (parley), layout (taffy) and springs | Own renderer: Metal on macOS, plus Windows and Linux backends |
| Accessibility | AccessKit on macOS, Windows and Linux | No accessibility tree in the tested crate |
| Widgets | `rune-kit`: `TextArea` with IME, lists, controls | Bare primitives; add gpui-component or write your own |
| Overlays and tray | Overlays on all three OSes (macOS non-activating panel, Windows `WS_EX_NOACTIVATE` topmost, Wayland layer-shell, X11 override-redirect); `Tray` on Windows and Linux | Popup windows; overlay and layer-shell support `[unverified]` |
| Agent tooling | Headless rendering to PNG, element-tree dumps, scripted input, so a coding agent can check its own UI work | Examples and Rustdoc |
| Measured (S-UI) | 36.5 MiB Studio idle, < 0.01 % CPU, 24 MiB binary with default features | 40 MiB, 0.76 % CPU, 4.4 MiB binary |

**We use a small subset.** Parliq needs a few windows, one list, text inputs and one text area, a canvas for bars and sprites, two overlays and a tray. Build with `default-features = false` plus `metal-backend` (macOS), `accessibility`, and `dbus` (Linux only). Leave out `embedded-fonts` (Parliq ships Space Grotesk and Departure Mono), `ogg-audio`, `avif` and release `tooling`; keep `svg` only if the icons need it. [08-platform-build.md](08-platform-build.md) owns the exact feature list.

### 1.4 Windows and Linux surfaces (M7/M8)

The same Rune code draws the HUD, popover, editor and Studio on every OS. What differs:

| | macOS (v1) | Windows (M7) | Linux (M8) |
|---|---|---|---|
| HUD overlay | Non-activating panel at status level | Topmost tool window, `WS_EX_NOACTIVATE`, click-through except chips | Wayland layer-shell overlay (Hyprland first); XWayland override-redirect where there's no layer-shell; X11 override-redirect |
| Menu bar / tray | `NSStatusItem` (objc2) | Rune `Tray` | Rune `Tray` (StatusNotifierItem; Waybar on Omarchy) |
| Default talk key | Right ⌥ | Right Ctrl | Right Ctrl |
| Key glyphs in copy | `⌥R`, `⌃⌥V` | `RCtrl`, `Ctrl+Alt+V` | `RCtrl`, `Ctrl+Alt+V` |

Right Alt isn't the default on Windows/Linux because it's AltGr on the user's Belgian AZERTY layout. On Linux the HUD chips use Rune hit regions (the overlay's regional input covers the chips, badge and error text); an empty input region would make them unusable. Hotkey and paste mechanisms are owned by [06-delivery.md](06-delivery.md) and [08-platform-build.md](08-platform-build.md).

---

## 2. Flows

Notation:
- **⌥R** = Right Option, the talk key on macOS (Right Ctrl on Windows/Linux, §1.4).
- All keys are configurable.
- The hotkey state machine itself (Arming, Held, Latched, Closing) is owned by [06-delivery.md](06-delivery.md). This section is what the user sees.

### 2.1 Hold-to-talk (the 95 % path)

1. **⌥R down.** The input tap thread records the physical timestamp and asks the Rune loop on main to show the HUD ([06-delivery.md](06-delivery.md)). The HUD is ordered in, already built, within the HUD first-frame budget ([10-performance.md](10-performance.md) §1.2), in one of two states. The model starts warming if it's parked. Prepared delivery starts. No sound plays.
   - **Mic warm** (inside the warm window, [03-audio.md](03-audio.md)): straight to `listening` on the first frame. Speak at once; up to 300 ms (**initial**) before the press is already in the ring.
   - **Mic cold:** `arming` (an empty ink bubble with a dashed paper border: no ready dot, no bars, no shadow) until the first valid sample arrives, then `listening` (the solid bubble with its shadow, an ember border for 300 ms, then the normal border, the ember ready dot and live bars). If arming lasts more than 400 ms (**initial**), the status reads `mic starting…`. **`listening` is the "you can speak now" cue and it's truthful**: it appears only when real samples are flowing and covered by the ring, so every word from then on is in the take (01 F1a). The cue is the whole bubble changing, so it reads in peripheral vision while you look at the text field.
   - A cold start is recorded as partial coverage, so its outcome line carries the small ash `✂?` glyph (§3.1.2), shown alongside any `◆` item.
2. **Hold threshold.** The 300 ms (**initial**) hold threshold decides only whether the take is kept; it isn't a wait. Speech during the first 300 ms is recorded. Bars are live from RMS at ≤ 20 Hz from the moment `listening` shows, and the timer starts (1 Hz). A chord during the threshold (⌥ plus another key) discards silently and the chord reaches the app. An abandoned press never starts the warm window and cancels any model warm-up it began (on Belgian AZERTY, Right ⌥ chords type `{ } [ ] | \`).
3. **Speaking.** No text is shown unless realtime is on (§2.9).
4. **⌥R up.** The release fence runs ([03-audio.md](03-audio.md) owns it: base tail, speech-run extension, cap). Nothing plays during capture or the tail. The HUD switches to `processing` **only if** finishing takes > 120 ms, so fast takes never flicker.
5. **Outcome.** The HUD shows the outcome in [06-delivery.md](06-delivery.md)'s terms, never more than the evidence supports:
   - `Inserted` → `done`: `✓ pasted · 132 w`;
   - `Unconfirmed` → `sent`: `→ sent · 132 w` (dispatch only), or `→ sent · couldn't verify` (observed mismatch or crash-uncertain). It is never shown as pasted and never becomes a draft;
   - `Draft` / `Failed` → `draft` (§2.7).

   Then the bubble fades out over 240 ms. With held-back edits the outcome line gains `◆ N kept as said` for 4 s (§2.6). If sounds are enabled (§3.3.4): Sounds default off. When enabled, 03 schedules the stop sound or cancel click after capture and the mic route close. Later gesture or route activity suppresses the pending cue.
6. **History** is written by the agent. If Studio is open, it receives a `TakeCommitted` IPC event and prepends the row with no animation.

Edge states shown in the HUD:

| Situation | HUD |
|---|---|
| Released before 300 ms | Fades out in 120 ms. No sound, no history. If `listening` was already shown, the bubble first says `too short · discarded` for 600 ms, so the discard is visible. |
| Silence only (gate) or `heard_nothing` from cleanup | "heard nothing" for 900 ms |
| Model warming (`Loading`) | `processing` Piq plus "warming model". Audio keeps spooling. |
| Start not fully covered (`start_coverage = partial`: cold start, warm ring gap, stale epoch, delayed arm, or `unknown` after recovery) | The outcome line gains the small ash `✂?` glyph (not a `◆` item, so it never hides `◆ N kept as said`); History marks the entry `✂?`. No partial take is ever unmarked. |
| Onset evidence (`onset_clip_suspected`, [03-audio.md](03-audio.md)) | **During the take**, as soon as it's known: an ember `◆` replaces the ready dot and the status reads `start may be cut` for 2 s, so Esc-and-redo costs nothing. The outcome line repeats `◆ start may be cut` (ember `◆`, ash text); History marks `✂?`. The text is never padded or invented. |
| Two `onset_clip_suspected` takes in a day (partial coverage alone never counts; never on Bluetooth input or with `always`) | The outcome line offers one nudge, by state: with the warm window `off`, `warm mic? · set`; with `120 s`, `keep mic warm always? · set`. Clicking it opens Settings › Microphone. |
| Bluetooth input active | The warm window is treated as `off` (keeping a headset in call mode is worse); takes are cold and marked as above. |
| Focus moved to another app or field before dispatch | `draft`: "focus moved · kept as draft". Parliq never reactivates the old app on its own; only the editor's explicit Send does ([06-delivery.md](06-delivery.md)). |
| Secure input field | `draft`: "secure field · kept as draft" |
| Target app quit before dispatch | `draft`: "app closed · kept as draft" |
| Mic lost mid-take | `error` "! mic interrupted", then the text arrives as a draft |
| New press while the previous take is finishing | The new take starts immediately. The previous outcome shows only if no newer state owns the bubble. |

### 2.2 Toggle (latched) mode

1. Double-tap ⌥R (second press within 350 ms, **initial**) to latch. The bubble shows `🔒` and the hint `⌥ stop · esc cancel` in mono 11.
2. Speak hands-free.
3. A single ⌥R tap stops; then continue from step 4 of §2.1.
4. At 14:30 of the 15:00 cap (**initial**), the status line shows `30 s left` and Piq looks at the timer. Lock or sleep stops the take and turns it into a draft.

### 2.3 Append to the dump ("hold again")

1. After an `Inserted` delivery with a stable caret anchor, the agent keeps an append context for 10 s (**initial**), valid only while the input revision is unchanged ([06-delivery.md](06-delivery.md) "Continue, revise and re-deliver"). No other outcome creates one.
2. A new press inside that window shows `+ append` next to the timer. The take joins the same History dump, and cleanup S9 joins against the previous insertion ([07-cleanup-guards.md](07-cleanup-guards.md) §6.3).
3. Any typing, click or focus change ends the context silently.
4. In editor mode there is no window: the editor *is* the dump.
5. After `Unconfirmed` (`sent`), `Draft` or `Failed`, there is no append context and no `+ append` chip. A wrong join is worse than a missing space.

### 2.4 (removed in R2)

The steno-tap drop was removed by the user in R2. The section number stays reserved so links remain stable.

### 2.5 Cancel

1. Esc during a take, swallowed only while a take is active.
2. `cancelled · ⌃⌥Z recover` for 2 s. Until recovery exists (M6b: the editor and the Recover action), the line reads `cancelled` alone, so the HUD never offers a dead shortcut (ADR-053). If sounds are enabled, a soft click plays after capture has closed.
3. The take is kept 24 h as *cancelled*. `⌃⌥Z` (for 60 s) or menu › "Recover cancelled take" transcribes it into the editor.

### 2.6 Kept as said (held-back edits)

The only place cleanup is visible during normal use.

1. Delivery succeeds with the guarded text ([07-cleanup-guards.md](07-cleanup-guards.md) §6.4).
2. The HUD shows the outcome glyph and word count, then `◆ 2 kept as said   ⌃⌥H`, for 4 s: `✓ 132 w   ◆ 2 kept as said` after `Inserted`, `→ 132 w   ◆ 2 kept as said` after `Unconfirmed`. The `◆` and count are ember; the bubble stays clickable. Piq holds up its flag.
3. Clicking the badge, or pressing `⌃⌥H` within 10 min, opens the popover (§3.1.4) listing each held edit: source span, one-line reason, proposed text, `[apply]` `[×]`, plus `[edit rule]` for user rules.
4. `[apply]` is an explicit override ([07-cleanup-guards.md](07-cleanup-guards.md) §6.6). Outside the editor it copies the take with that edit applied (a user-directed clipboard write) and the HUD flashes `copied` for 900 ms. Nothing is re-pasted. In editor mode it replaces the take's run in place as one undo step if the document revision still matches, else opens a fresh draft. Each apply is logged as an override.

**Wording rules.**
- Always "kept as said", never "error", "blocked", "rejected" or "failed".
- Reasons are written from the user's side: "would change a negation", "your rule for→4 would add a number". The exact strings are in [07-cleanup-guards.md](07-cleanup-guards.md) §6.6.

### 2.7 Nothing was pasted → draft

**Triggers:** `DeliveryOutcome::Draft` or `Failed` from [06-delivery.md](06-delivery.md): a secure field, focus moved before dispatch, a vanished target, a mic-interrupted take, a recovered take, the output deadline, or a pre-post failure. In every case no paste was posted.

**Not a trigger:** `Unconfirmed`. A paste *was* posted but couldn't be proven; the text may already be in the app. It stays in History with its evidence, shows `→ sent`, and never opens the editor or reposts, so it can't cause double text. If the user sees it didn't land, `⌃⌥V` (Paste last) is one key away.

1. The editor opens without stealing focus, with the text appended at the end of the current draft (or a new draft).
2. HUD: `⌁ kept as draft · ⌘↩ insert` for 3 s, with the reason when known (`secure field`, `focus moved`, `app closed`).
3. History outcome badge `⌁` (and the `Failed` receipt when there was one).
4. `⌃⌥V` (Paste last) re-delivers the last final text into whatever is focused now, as a fresh attempt.

### 2.8 Long brain dump in the floating editor (M6b)

1. Turn on editor mode with `⌃⌥E`, the HUD's `ED` chip, or the menu.
   - The editor appears bottom-right of the active display at 520 × 360 pt, square, always on top, non-activating until clicked.
   - The title shows the destination, "→ Ghostty", captured from the app that was focused when editor mode turned on.
2. Hold ⌥R and speak. Each take inserts at the editor caret as **one undo step**.
   - Realtime on: the live preview is drawn in an overlay at the caret in ash. It is **not** inserted into the document: no undo entry, no autosave, no caret-context change. When the take finalizes, the overlay disappears and the cleaned take is inserted.
   - Realtime off: the finished take appears with a 240 ms opacity fade of the inserted run.
   - **Dictated text is never scrambled or typed out letter by letter.**
3. Between takes, edit freely. The next take's S9 join uses the editor's own text around the caret.
4. Finish:

| Key | Action |
|---|---|
| `⌘↩` | Send: the only path that activates another app. Save the exact text, hide the editor, revalidate and activate the destination (bounded wait), then deliver and verify per [06-delivery.md](06-delivery.md). If activation or the field check fails, the draft stays and the destination picker opens. |
| `⌘⇧C` | Copy all. |
| `⌘⌫` | Discard, with `↶ undo` for 5 s. |
| `Esc` | Hide and keep the draft. |

5. The draft autosaves to the store every 2 s and after each take ([02-architecture.md](02-architecture.md) `drafts` table). After a crash it reopens on next launch.
6. On insert, the diff between dictated text and final text is recorded. Name-like replacements become vocabulary suggestions (§2.12).

### 2.9 Realtime toggle (display only)

1. Toggle with `⌃⌥R`, the HUD's `RT` chip, or the menu. It's off by default.
2. **It only subscribes the HUD to updates the session already produces.** Same session, same cadence, byte-identical delivered text with RT on or off ([05-streaming.md](05-streaming.md), [01-product.md](01-product.md) AC-9.2). Turning it on never makes decoding faster or different.
3. When on, the bubble grows to 420 × 84 pt. Two lines of live text (Space Grotesk 13/18): stable preview in paper, tentative text in ash ([05-streaming.md](05-streaming.md) §6.2). Updates arrive at the session's cadence (about once per encoder chunk) and are applied at most once per 160 ms. The text scrolls by whole lines only. The only motion is the caret block `▌`.
4. "Stable" means stable *preview*: finalization can still change it. Delivered text is always the post-finish cleaned text. If it differs from what was on screen, the bubble shows the final text for 600 ms before the outcome line.
5. The rendering cost of realtime is shown in Labs.

### 2.10 First run and permissions

On first launch the agent opens Studio straight into onboarding (§3.3.6).

1. **Microphone.** Studio sends `RequestPermission(Microphone)` over IPC, the agent calls `AVCaptureDevice.requestAccess`, and the status comes back live. A level meter for the chosen device appears. If AirPods are connected, Studio recommends the built-in mic ("keeps AirPods out of call mode").
2. **Accessibility.** Same IPC path, `AXIsProcessTrustedWithOptions(prompt)`, plus a deep link to the pane.
3. **Input Monitoring.** `CGRequestListenEventAccess` plus a live tap probe. If the tap works without it, the row reads "not needed on this macOS".
4. **Warm mic.** One choice, explained plainly: "keep the mic open for 2 minutes after you dictate, so your first word is never cut. macOS shows the orange mic dot while it's open. nothing is recorded or saved until you hold the key." Options: `2 min after dictating` (default) / `always` / `off`. It sets `audio.warm_window` ([02b-data-ipc.md](02b-data-ipc.md)). A note says the warm window is skipped while a Bluetooth mic is the input. Before this row, a **talk-key conflict test** asks the user to type a few characters that need Right ⌥ on their layout; if they use it for typing, it offers another talk key.
5. **Model.** Download, verify and compile, showing Piq pecking an egg that cracks at 33/66/100 %.
6. **Try it.** "hold right ⌥, wait for the bubble to fill, and say: *omarchy runs on the mbp-m1, not the mini*". Studio shows raw and final text side by side, with patch markers. If "omarchy" came out wrong, `[teach this]` opens the teach sheet. This is the first contact with vocabulary.

**Five independent statuses.** The checklist shows the three grants, but the agent tests five capabilities separately, as [08-platform-build.md](08-platform-build.md) specifies: microphone read, listen-only tap, active tap, AX read and event posting. A row turns ✓ only when its own probe passes; one working tap doesn't imply the others.

**Possible stale grant.** When System Settings shows Parliq enabled but a probe fails after a known identity or path change, the row says "this may be a permission from an older Parliq build" and offers `[repair…]`. Repair is explicit and per service: it names the service and bundle, then runs 08's bundle-scoped repair and re-prompts. A failed probe never resets anything by itself. The menu bar status line shows `⚠ permissions` until it's resolved.

**Listen-only mode.** If only the listen-only tap is available, Esc and the global shortcuts also reach the focused app ([06-delivery.md](06-delivery.md)). The onboarding row says so, and the HUD offers a clickable cancel.

**Degraded modes.**
- Unavailable posting or unproved target safety yields a draft. A safe app-level route with AX unavailable can yield `Unconfirmed` ("sent"), as specified in [06](06-delivery.md).
- Without Input Monitoring, the talk key works only through the menu item "Start dictation", and the onboarding row stays open.

### 2.11 Model download and selection

Settings › Model lists the catalogue:
- name, size on disk, RAM when warm, languages, speed class;
- runtime (Core ML, or `labs:<feature>`) and status.

Downloads are resumable and SHA-256 pinned, shown with a dithered progress bar and MB/s; pause and resume are allowed. Models can also be added from a Hugging Face link (pinned to the commit seen when added) or as a GGUF file from disk (ADR-111; see "Models: choose, add, re-run with" below). The one-time ANE compile shows "one-time compile, ~10–30 s `[unverified]`" with the egg animation. The active model switches at the next take, never mid-take. A model whose cargo feature isn't compiled in shows `needs a worker built with backend-… (cargo xtask bundle with that feature, see 08)` with a copy button and can't be selected. Delete asks for confirmation, shows the freed size, and isn't allowed for the active model.

### 2.12 History review and teach

1. Studio › History (`⌘1`): rows are dumps, newest first, grouped by day.
2. Select a row to see the detail pane (§3.3.2).
3. **Teach.** Double-click a word in the raw or final text, or select it and press `T`. The teach sheet opens prefilled (§3.3.3).
   - It previews "would change N earlier takes" before saving, computed by replaying stored raw transcripts through `parliq-clean` with the candidate rules.
   - Risky spellings get a warning line.
4. **Suggestions inbox (deferred, ADR-032).** Pairs seen ≥ 2 times would wait in Vocabulary, accepted with `⏎` or rejected with `⌫`. **Nothing is learned silently**, now or later.
5. **Re-run** (`R`) re-transcribes with the current or a chosen model and settings and shows the result as a preview. Keeping up to 5 versions per entry is deferred (ADR-032).
6. **Apply held edit** (`A`) works as in §2.6.

### 2.13 Labs bench run

1. Studio › Labs (`⌘3`) › Bench. Pick a **corpus** (pinned takes; default the last 50; a hand-verified "golden" subset), **models**, and **configs** (cleanup style, vocabulary on/off).
2. `⌘R` runs it. The agent starts `parliq-worker` ([02-architecture.md](02-architecture.md)). Studio only displays progress. Closing Studio doesn't stop the bench; the menu bar status line shows `bench 33/50`.
3. **Pressing ⌥R stops new bench work and requests a pause.** Dictation never waits for the bench. The worker pauses cooperatively at its next chunk or take boundary; a non-preemptible prediction is stopped by the agent instead ([04-models-runtime.md](04-models-runtime.md), [09-labs.md](09-labs.md)). The progress row shows `paused · dictating`. The bench runs only while dictation is idle and resumes 5 s (**initial**) after the last take's work is done with no new press pending.
4. The results table and per-take drill-down follow [09-labs.md](09-labs.md). Visual rules are in §3.3.5.
5. "Export" writes Markdown and CSV. "Make active" switches the model.

---

## 3. Surfaces in detail

### 3.1 HUD bubble

#### 3.1.1 Form and placement

| Property | Value |
|---|---|
| Window | Rune overlay (`App::overlay` with an `OverlaySpec`): transparent, never requests keyboard focus, regional input over the chips, badge and error text only. On macOS Rune hosts it in a non-activating `NSPanel` at status level on every space; Windows and Linux per §1.4. Prewarmed: built at launch and kept (no `release_gpu_when_hidden`). On Linux the regional input is a Rune hit region over the chips, badge and error text. |
| Size | Collapsed 232 × 36 pt. Realtime 420 × 84 pt. The panel is 2 pt larger on the right and bottom for the hard shadow. |
| Colours | Always the HUD palette: ink background, paper text, ember accent, in **both** appearances. It reads as a tiny CRT on any wallpaper. |
| Border | 1 px `--pq-hud-border` (paper at 18 %), square corners |
| Shadow | Hard offset 2 pt right, 2 pt down, ink at 30 %, no blur (a separate element, not a system shadow) |
| Position | Default bottom-centre of the display with the mouse pointer, 64 pt above the Dock or visible-frame bottom. Draggable, remembered per display UUID. Double-click resets. |
| Hit testing | Toggles, badge and error text are clickable. Elsewhere the click starts a window drag. Clicks never activate the app or take focus from the target. |

#### 3.1.2 States and wireframes

Collapsed layout at 232 × 36 (x positions in pt):

```
 x: 6      38                     106      146              186   210
 ┌────────────────────────────────────────────────────────────────────┐
 │ [Piq]  ▁▃▆█▆▃▂▁▂▅▇▅▂▁▁          0:07     ·status·        [ED] [RT] │
 │ 24×24  15 bars, 2pt + 2pt gap   mono 11  mono 11          22×16 ea │
 └────────────────────────────────────────────────────────────────────┘
```

```
listening (hold)
┌──────────────────────────────────────────┐
│ ▗▖  ▁▃▆█▆▃▂▁▂▅▇▅▂   0:07        [ED][RT] │
└──────────────────────────────────────────┘

listening (latched, appending)
┌──────────────────────────────────────────┐
│ ▗▖ 🔒 ▁▃▆█▆▃▂▁▂▅  1:42  + append [ED][RT]│
└──────────────────────────────────────────┘

listening, realtime on (420 × 84)
┌────────────────────────────────────────────────────────────────────┐
│ …so the bench should replay old takes through the new model        │  committed (paper)
│ and tell me if it gets omarchy righ▌                               │  tentative (ash)
│ ▗▖  ▁▃▆█▆▃▂▁▂▅▇▅▂   0:31                                  [ED][RT] │
└────────────────────────────────────────────────────────────────────┘

processing (only if finishing > 120 ms)
┌──────────────────────────────────────────┐
│ ▗▖ ·:·  ░▒░▒░▒░▒░▒░▒░   finishing        │
└──────────────────────────────────────────┘

done (Inserted)                           done + held back (4 s, clickable)
┌──────────────────────────────────────────┐ ┌──────────────────────────────────────────┐
│ ▗▖ ✓ pasted · 132 w                      │ │ ▗▖ ✓ 132 w   ◆ 2 kept as said    ⌃⌥H    │
└──────────────────────────────────────────┘ └──────────────────────────────────────────┘

sent (Unconfirmed, dispatch only)         sent (Unconfirmed, mismatch / uncertain)
┌──────────────────────────────────────────┐ ┌──────────────────────────────────────────┐
│ ▗▖ → sent · 132 w                        │ │ ▗▖ → sent · couldn't verify · ⌃⌥V        │
└──────────────────────────────────────────┘ └──────────────────────────────────────────┘

draft fallback                            error (4 s, click fixes)
┌──────────────────────────────────────────┐ ┌──────────────────────────────────────────┐
│ ▗▖ ⌁ kept as draft · ⌘↩ insert           │ │ ▗▖ ! accessibility off · fix             │
└──────────────────────────────────────────┘ └──────────────────────────────────────────┘

arming (ink, dashed border, empty)        listening (solid; ember border 300 ms)
┌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌┐ ┏━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┓
╎ ▗▖ ○                 …                   ╎ ┃ ▗▖ ● ▁▃▆█▆▃▂▁▂▅▇▅▂   0:00     [ED][RT]   ┃
└╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌┘ ┗━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┛

arming > 400 ms                           listening + onset evidence (2 s, during the take)
┌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌┐ ┌──────────────────────────────────────────┐
╎ ▗▖ ○                 mic starting…       ╎ │ ▗▖ ◆ ▁▃▆█▆▃▂   start may be cut [ED][RT]│
└╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌┘ └──────────────────────────────────────────┘

done + start may be cut (4 s)             done + kept as said, cold start (4 s)
┌──────────────────────────────────────────┐ ┌──────────────────────────────────────────┐
│ ▗▖ ✓ 132 w   ◆ start may be cut      ✂?  │ │ ▗▖ ✓ 132 w   ◆ 2 kept as said ⌃⌥H    ✂?  │
└──────────────────────────────────────────┘ └──────────────────────────────────────────┘

too short after listening (600 ms)        cancelled (2 s)
┌──────────────────────────────────────────┐ ┌──────────────────────────────────────────┐
│ ▗▖ too short · discarded                 │ │ ▗▖ cancelled · ⌃⌥Z recover               │
└──────────────────────────────────────────┘ └──────────────────────────────────────────┘
```

| State | Enter when | Content | Exit |
|---|---|---|---|
| `hidden` | idle | Overlay hidden. No presents, no frame callbacks, no timers. | key-down |
| `arming` | key-down with a cold mic, before the first valid sample | Empty bubble: ink fill, 1 px dashed paper@55% border (3 pt dash, 3 pt gap), no shadow; no Piq, no ready dot, no bars; status empty, or `mic starting…` in ash after 400 ms (**initial**); no timer | first valid sample → `listening`; release before 300 ms → fade out 120 ms; mic failure → `error` |
| `listening` | samples flowing and covered by the ring (immediately when warm) | Filled ink bubble, ember border for 300 ms on entry, then the normal border; Piq `listening` (3 RMS buckets); filled `●` ready dot in ember; live bars in paper; timer `m:ss` (1 Hz); toggles; `+ append` chip when appending. On onset evidence, an ember `◆` replaces the dot and the status reads `start may be cut` for 2 s. A release before the 300 ms hold threshold shows `too short · discarded` (600 ms) with no take. | release, stop tap, Esc |
| `latched` | toggle mode | As `listening`, plus `🔒` after Piq | stop tap, Esc |
| `processing` | finishing > 120 ms | Piq `thinking`; bars replaced by a 4-frame dither shimmer at 8 fps; "finishing", or "warming model" when the engine was still loading its model as processing began (`HudPhase::Warming`) | outcome |
| `done` | `Inserted` (`ExactText` or `CaretAndSelection` evidence) | `✓ pasted · N w` | 900 ms, then fade |
| `sent` | `Unconfirmed` | `→ sent · N w` for `DispatchOnly`; `→ sent · couldn't verify · ⌃⌥V` for `ObservedMismatch` or a crash-uncertain attempt. Calm: no ember, no error inversion. Never opens the editor. | 900 ms (1.5 s for "couldn't verify"), then fade |
| `done_held` | ≥ 1 held-back edit, after `done` or `sent` | keeps the outcome glyph (`✓` or `→`), adds ember `◆ N kept as said` and `⌃⌥H` hint; Piq `held` | 4 s, or click opens the popover |
| `editor` | delivered into the editor | `✓ → editor · N w` | 900 ms |
| `draft` | `Draft`/`Failed` (nothing was posted) | `⌁ kept as draft · ⌘↩ insert`, or `<reason> · kept as draft` | 3 s |
| `nothing` | silence gate / `heard_nothing` | `heard nothing` | 900 ms |
| `error` | mic, permission, model | `! <short reason> · fix`; Piq `error` | 4 s; click jumps to the fix |
| `cancelled` | Esc on an accepted take | `cancelled · ⌃⌥Z recover`; `cancelled` until M6b builds recovery (ADR-053) | 2 s |
| `start` marker | `onset_clip_suspected` (ember) and/or `start_coverage = partial` (ash) on the take | ember `◆ start may be cut` as the outcome's `◆` item; ash `✂?` glyph at the right edge whenever coverage is partial | 4 s, with the outcome |
| `too_short` | release before the hold threshold after `listening` was shown | `too short · discarded` | 600 ms, then fade |

The change from `arming` to `listening` is bubble-level (dashed and empty → solid with shadow, ember border flash, dot and bars appear), so it reads in peripheral vision without reading text. It costs one state change and one 300 ms border reset, not extra presents. Nothing turns ember before real samples arrive.

**Marker priority (R2c).** The outcome line shows at most one `◆` item: `start may be cut` › `◆ N kept as said`. The ash `✂?` coverage glyph is a separate fixed slot at the right edge and appears whenever coverage is partial, so the actionable `◆ N kept as said` is never hidden by a routine cold start. The displaced item stays in History (`✂?`, `◆N`) and in the held-back popover. When the `◆ N kept as said` badge is displaced, `⌃⌥H` still opens the popover. Lists appear in the HUD only as part of the delivered text (realtime preview shows plain words); there's no list-specific HUD state.

State priority, when two want the bubble: a newer take beats anything; then `error` > `draft` > `done_held` > `sent` > `done`.

#### 3.1.3 Element tree (build spec)

The HUD is a Rune overlay whose state type is a small `HudState` struct, fed from any thread through its `OverlayHandle` ([02-architecture.md](02-architecture.md)). The view is keyed elements with fixed geometry, created once; only the values change. `HudSurface` is the trait the agent talks to (`show(state)`, `update(meter)`, `hide()`), so the macOS AppKit fallback can replace it without touching callers.

```
overlay root       234×38, transparent
├─ shadow          el (2,0,232,36)   fill ink @30%
└─ bubble          el (0,2,232,36)   arming: fill ink, border 1px paper@55% dashed 3/3, no shadow; listening: fill ink, border 1px ember for 300 ms then paper@18%; radius 0, clip
   ├─ piq          image (6,6,24,24) HUD atlas sprite, nearest sampling, integer-aligned; absent (arming), and on an outcome line too wide to sit beside it
   ├─ ready        el 6×6 at x = 34  absent (arming) / ● ember fill (listening) / ◆ ember (onset evidence, 2 s)
   ├─ lock         text "🔒"          (hidden unless latched)
   ├─ bars[15]     canvas            2×h pt each, x = 46 + i·4, centred on y = 18, paper (hidden when arming, ember in done_held)
   ├─ shimmer      image             4-frame dither strip, hidden unless processing
   ├─ timer        text              Departure Mono 11, paper @70%
   ├─ status       text              Departure Mono 11, paper / ember spans
   ├─ chipED       el + text "ED"    22×16, border 1px paper@40%; on = paper bg, ink text; role checkbox
   ├─ chipRT       el + text "RT"    22×16, same
   └─ rt[2]        text              Space Grotesk 13/18 (realtime only): committed paper, tentative ash
```

Behaviour of the elements:
- **Fonts.** Space Grotesk and Departure Mono are registered through `AppSpec` fonts from the bundle's `Resources/Fonts` (08 stages a copy into each bundle). Rune's `embedded-fonts` stays off. Snap 1 px borders to device pixels on Retina.
- **Bar driver.** The audio ingress thread publishes RMS as an `AtomicU32` (f32 bits) ([03-audio.md](03-audio.md)). A Rune timer runs **only while the bubble is visible and in `listening`/`latched`**, at ≤ 20 Hz **initial**. Each tick:
  - read the atomic;
  - push the value into a 15-slot ring (a scrolling level history);
  - map each slot to a height: `h = 2 + 18 · clamp((dBFS + 60) / 60, 0, 1)^0.7` pt, quantised to whole points;
  - **request a present only if any quantised height changed.** Silence presents nothing.

  No allocation, no string formatting. The timer stops on every exit from those states.
- **Ready cue.** Set from the capture state the coordinator forwards (`arming` → `listening` on the first valid sample, [03-audio.md](03-audio.md)). It's a state change, not an animation: the bubble fill and border switch, and a one-shot 300 ms timer resets the border. The renderer reports the time of the first presented `listening` frame back as `ready_cue_us` (02b), which is what budgets and S-UI2 use, not the ingress timestamp.
- **Piq bucket.** The same tick picks Piq's listening frame from 3 RMS buckets (< −45 dBFS, < −25, else), and changes the sprite rect only when the bucket changes.
- **Timer.** A text swap when the displayed second changes, computed from monotonic elapsed time since acceptance, checked on the same tick. No separate timer.
- **Shimmer.** In `processing`, an 8 fps timer steps the strip over 4 frames. It stops on exit.
- **Realtime text.** The session's `StreamUpdate`s arrive at its own cadence; the HUD applies at most one per 160 ms. Each update is two text swaps with whole-line layout.
- **Degrade, don't delay.** Animation is the first thing to go. If a tick finds the UI loop busy, it skips bar and sprite updates rather than queueing them. Nothing the HUD does may delay capture, cleanup or delivery; the input tap and audio run on their own threads ([02-architecture.md](02-architecture.md)).
- **Main thread.** The agent is a windowless Rune app; Rune (through winit) owns the main-thread event loop. Only objc2 work that must run on main is scheduled onto it: the `NSStatusItem` and its retained targets. **AX work stays on the AX worker, never main.** The pasteboard snapshot is prepared off the UI-critical turn with a hard read deadline (06); nothing on main may block the loop ([02-architecture.md](02-architecture.md)).
- **Fallback (in use on macOS, ADR-040).** If S-UI2 fails its gates on macOS, `HudSurface` is implemented by an AppKit/CALayer panel (same geometry, same states): `parliq_macos::hud::CaHud`, a non-activating `NSPanel` with one layer per element, updated in snapped `CATransaction`s from the main queue. The first committed `listening` transaction is its `ready_cue_us` stamp. On mini-m4 it meters at 0.49% CPU and 16.7 MiB against the Rune overlay's 2.93% and 75 MiB.

#### 3.1.4 Held-back popover

```
┌ kept as said ─────────────────────────────────────────────┐
│ ◆ "we can, sorry, can't ship"                             │
│   repair would change a negation                          │
│   proposed  we can't ship                   [apply] [×]   │
│ ─────────────────────────────────────────────────────────  │
│ ◆ "wait for the model"                                    │
│   your rule for→4 would add a number                      │
│   proposed  wait 4 the model     [apply] [edit rule] [×]  │
└───────────────────────────────────────────────────────────┘
```

- A second Rune overlay anchored above the bubble (`KeyPolicy::OnDemand`), 360 pt wide, sized to fit. It uses the HUD palette with square corners.
- Source spans use Space Grotesk 13. Reasons and "proposed" labels use Departure Mono 11 in ash. `◆` is ember.
- Keyboard: when opened with `⌃⌥H` the panel takes key focus (it's the one HUD element that may). `↑`/`↓` select, `A` applies, `⌫` dismisses, `Esc` closes. Opened by click, it doesn't take focus.
- `[apply]` follows the override rules in §2.6 step 4. `[edit rule]` opens Studio › Vocabulary with the rule selected.
- The popover closes when the take's 10-minute window expires. After that, held edits live in History only.
- **Data (M3, ADR-056).** Each take's `CleanRecord` (07 §6.2.5) is stored with its transcript version (`transcript_versions.clean_record_json`). A row is `HeldBack { patch, by, detail }`: the kept words are `source[patch.span]`, the reason line is `detail`, and the proposed text comes from `CleanResult::render_with` on the stored raw `Transcript`. The HUD badge is built in M3 as `✓ N w  ◆ K kept as said`, without the `⌃⌥H` hint and with `◆` in the status colour; the click target, `⌃⌥H` and this popover arrive with Studio and History (M4). On macOS the popover is a second Core Animation panel beside `CaHud` (ADR-040), not a Rune overlay.

#### 3.1.5 Interactions

- `ED`/`RT` clicks toggle editor mode or realtime. They're mirrored in the menu and by `⌃⌥E`/`⌃⌥R`, so nobody has to wait for the bubble.
- Click the held badge → popover. Click an error → the fix (permission row in onboarding, mic picker, model page).
- Drag anywhere else to move.
- Screen readers (AccessKit: VoiceOver, Narrator, Orca): the overlay exposes a group "Parliq dictation" with the status text as its value. Chips are checkboxes labelled "Editor mode" and "Realtime text". State changes are announced politely with the status text, and never while listening. The ready cue is announced once as "listening"; `start may be cut` is announced once.

### 3.2 Floating editor

```
┌ → Ghostty ▾ ──────────────────────────────────────── draft · saved ┐
│                                                                     │
│ ok so the plan for the bench is that we pin takes that i corrected  │
│ and replay them through every new model, and i dont want it to      │
│ block dictation.                                                    │
│                                                                     │
│ second thing, the bubble should never animate when its hidden▌      │
│                                                                     │
├─────────────────────────────────────────────────────────────────────┤
│ 86 w · as I type ▾    ⌥ talk   ⌘↩ insert   ⌘⇧C copy   esc          │
└─────────────────────────────────────────────────────────────────────┘
```

| Property | Value |
|---|---|
| Window | Rune overlay in the agent (`prewarm: false`, `release_gpu_when_hidden()`, `KeyPolicy::OnDemand`): borderless, resizable, floating level, default 520 × 360 pt, min 360 × 200, square. Position remembered. GPU resources exist only while shown. |
| Palette | Follows system appearance (light: paper bg, ink text; dark: ink bg, paper text). 1 px border in `--pq-border`; hard shadow. |
| Title strip | 24 pt, Departure Mono 11, lowercase: `→ <destination> ▾` on the left (click for a running-apps list to change it); `draft · saved` / `saving…` on the right in ash |
| Text | `rune-kit` `TextArea`, Space Grotesk 15/22, insets 16 pt, caret ember, IME preedit and candidates per Rune. The realtime preview is a separate non-editable element positioned at the caret rect, never part of the document, undo or autosave. |
| Footer | 24 pt, top 1 px rule, Departure Mono 11 in ash: word count, style dropdown (applies to the next take), key hints |
| Undo | The `TextArea` undo stack. Each dictated take is one undo group. |
| Focus | Shown without activation (`KeyPolicy::OnDemand`). It becomes key only on intent: a click in it. Dictation inserts programmatically, so it never needs key focus; `⌃⌥E` and the HUD chips never make it key. `Esc` hides it and returns key focus to the app that had it. Opening the editor never changes 06's clipboard lease. |

Shortcuts: `⌘↩` insert, `⌘⇧C` copy all, `⌘⌫` discard (5 s undo toast), `Esc` hide, `⌘Z`/`⇧⌘Z` undo/redo (including whole takes), `⌘N` new draft (the current one stays in History), `⌃⌥E` editor mode on/off globally.

### 3.3 Parliq Studio

#### 3.3.1 Shell and navigation

- A single window, minimum 980 × 640 pt, standard title bar. The OS keeps its frame corners; everything Parliq draws inside is square.
- A left rail of 120 pt in Departure Mono 11: `01 HIST`, `02 VOCAB`, `03 LABS`, `04 SET`.
- A header bar of 32 pt shows live agent status over IPC: `idle · 18 MB · nemotron-0.6b` / `● recording` / `bench 33/50`.

```
┌──────────────────────────────────────────────────────────────────────────────┐
│ ▗▖ PARLIQ                                    idle · 18 MB · nemotron-0.6b   │
├──────────┬───────────────────────────────────────────────────────────────────┤
│ 01 HIST  │                                                                   │
│ 02 VOCAB │                (tab content)                                      │
│ 03 LABS  │                                                                   │
│ 04 SET   │                                                                   │
│          │                                                                   │
│ ░▒▓ piq  │                                                                   │
└──────────┴───────────────────────────────────────────────────────────────────┘
```

- **Selection** in the rail is inverse (fg background, bg text). Hover is fg at 8 %.
- **Launch.** Menu › History… `⌘1`, Vocabulary… `⌘2`, Labs… `⌘3`, Settings… `⌘,` start Studio with `--tab <name>`. If Studio is already running, it receives the tab switch over IPC and comes to the front. Reopening `Parliq.app` from Finder or Spotlight while the agent runs (`applicationShouldHandleReopen`) opens Studio on History.
- **Close.** Closing the window quits the Studio process: Rune's (or GPUI's) last-window-closed handler exits the event loop, and the process must be gone within the bound in [10-performance.md](10-performance.md) `studio-open-close`. State to restore (tab, selection, scroll, column widths) is sent to the agent over IPC on close ([02b-data-ipc.md](02b-data-ipc.md)).
- *Rune:* one window, retained keyed element tree, no continuous redraw. Text uses Rune's text stack, with Space Grotesk and Departure Mono passed to `AppSpec` from Studio's own bundle ([08-platform-build.md](08-platform-build.md)). Text fields use `TextEdit` / `rune-kit::TextArea` (IME preedit, candidates, undo). Accessibility comes through the AccessKit bridge; custom controls (rail, bars, sprite) set role, label and focus order explicitly. Dither scenes and sprites are image nodes, pre-scaled to integer multiples and pixel-aligned; 1-device-pixel borders are snapped. Verify nearest-neighbour texture sampling and border snapping on Retina in the first build. Request redraw only on input, IPC events and sprite ticks. Pin Rune and its six patches as a unit at Hex's commit.
- *GPUI (fallback):* `WindowKind::Normal`, Tailwind-style divs for the rail and tables, `uniform_list` for History. Fonts via `TextSystem::add_fonts`. Its sprite shader samples linearly, so supply pre-scaled integer assets. GPUI 0.2.2 has no accessibility tree, so choosing it needs an explicit accessibility plan before ship; it also idled at ~120 wakeups/s in the spike, which must be fixed or accepted for Studio-open only.

#### 3.3.2 History

```
── history ─────────────────────────────────────────── [⌘F search________] ──
TODAY
 14:02  Ghostty   so the plan for the bench is…        86w  0:41  ◆1 ✎
 13:47  Slack     Thanks Nora, the inset pipeline…       31w  0:12
 13:40  T3 Code   dont use rune for the bubble…        212w  1:58  ⌁
YESTERDAY
 22:13  Mail      cancelled                              —   0:04  ×
├──────────────────────────────────────────────────────────────────────────┤
 FINAL   pasted ✓ (exact text) · 61 ms key-up→text
 so the plan for the bench is that we pin takes that i corrected…
 RAW → CLEAN
 ~~um~~ so the plan… replay them through ⟦oh marky⟧→Omarchy …
 KEPT AS SAID  ◆ repair would change a negation  "can, sorry, can't"
               [A apply] [dismiss]
 AUDIO  ▶ ▁▂▅▇▅▂▁▁▂▃▅▆▅▃▂▁▁▁▂▅▇▆▄▂  0:41      model 4f2a… · rules r37  ⓘ
 [R re-run]  [T teach]  [⌘B pin to bench]  [⌫ delete]
```

**List.** Each row shows time, app, first line, words, duration and badges:

| Badge | Meaning |
|---|---|
| `◆N` | held-back edits |
| `✎` | edited later |
| `⌁` | kept as draft (nothing was posted) |
| `→` | sent, not verified (`Unconfirmed`); the detail pane shows the evidence |
| `✂?` | start not fully covered (`start_coverage = partial`) or start may be cut (`onset_clip_suspected`); the detail pane shows `start_uncovered_us` and which marker applied |
| `⚑` | uncertain critical word: a negation, number or term with low confidence or `WordFlags::DURATION_ANOMALY` (02 §"Core types"), when the runtime provides them |
| `×` | cancelled |
| `▣` | pinned to bench |
| `+n` | dump of n takes |

Rows are 28 pt, Space Grotesk 13 for text and Departure Mono 11 for the numbers.

**Detail pane:**
- **Final text** in Space Grotesk 15/22.
- **Raw → clean diff:** deletions struck in ash, insertions in fg, term snaps boxed `⟦…⟧`, numbers underlined 1 px. Hovering a patch shows a mono tooltip: `S5 · dict.sounds_like · "oh marky"→"Omarchy" · term #12`.
- **Kept-as-said list.**
- **Audio player** with an ASCII waveform (`▁▂▃▄▅▆▇█`, one glyph per 250 ms; the played part in fg, the rest in ash).
- **Outcome line,** in [06-delivery.md](06-delivery.md)'s terms: `pasted ✓ (exact text)`, `pasted ✓ (caret moved as expected)`, `sent → (no proof available)`, `sent → (couldn't verify: text differed)`, `kept as draft ⌁ (<reason>)`, plus any `Failed` receipt.
- **Metadata:** model + SHA prefix, rules revision, latency breakdown, outcome evidence, settings snapshot hash.

**Shortcuts:** `↑`/`↓` move, `Space` play/pause, `⏎` focus detail, `⌘C` copy final, `T` teach, `R` re-run, `A` apply held edit, `⌘B` pin to bench, `⌫` delete (confirm), `⌘F` search.

**Search** matches final and raw text, is vocabulary-aware (searching "Omarchy" finds "oh marky" raw text), and filters by badge with `is:held is:draft is:sent is:pinned app:ghostty`.

Every action here (re-run, teach, pin, delete, apply) is an IPC request to the agent; the request names and the retention/purge rules they trigger are in [02b-data-ipc.md](02b-data-ipc.md).

**Empty state:** the dithered scene "Piq asleep on a perch under stars" and one line, `nothing yet · hold right ⌥ and say something`.

#### 3.3.3 Vocabulary

```
── vocabulary ──────────────────────────── 37 terms · [⌘N new] [import csv] ──
 TERM             TYPED      SOUNDS LIKE                         USED
 Omarchy          omarchy    oh marky · o marchy                  41
 Glaido           glaido     glido · glade o                      12
 T3 Code          t3code     t three code · tea three code        55
 Rune             rune       ruin ⚠ risky                          9
 Sol 6.2 high     —          sole six point two high               7
 ── rules ────────────────────────────────────────────────────────────────
 FROM             TO
 for              4          ◆ held 3× · "would add a number"
── suggestions (2) ──────────────────────────────────────────────────────────
 "gemini neo" → Gemini Neon high      seen 3×         [⏎ accept] [⌫ reject]
── test ─────────────────────────────────────────────────────────────────────
 [type or dictate a sentence to see what cleanup does_____________________]
  → So the bench should replay ⟦Omarchy⟧ takes.
    S3 filler.um · S5 dict.sounds_like · S8 final_period       0.08 ms
```

- **Shortcuts:** `⌘N` new term, `⏎` edit, `⌫` delete (confirm), `⌘T` focus the test field.
- **Save-time feedback.** `Rules::compile` errors appear inline and block the save. Warnings (risky, contains negation/number/pronoun) appear as an ash line under the row ([07-cleanup-guards.md](07-cleanup-guards.md) §6.2.3).
- **The test field** runs `parliq-clean` in-process in Studio on each keystroke, debounced 150 ms. It shows the patches, any held edits with their guard, and the time taken. This is how users debug rules.

**Teach sheet** (modal to the Studio window, 440 pt):

```
┌ teach ──────────────────────────────────────────────┐
│ heard     glido                                     │
│ should be [Glaido              ]  typed: [glaido  ] │
│ ☐ keep exact case                                   │
│ ──────────────────────────────────────────────────  │
│ would change 6 earlier takes        [preview]       │
│ "glido" is not a common word: safe                  │
│                              [cancel]  [teach ⏎]    │
└─────────────────────────────────────────────────────┘
```

- When the heard spelling is a common word, the safety line reads `⚠ "ruin" is a common word: applies only when the model is unsure`.
- `[preview]` expands a list of the affected takes with before/after lines.

#### 3.3.4 Settings

Plain forms. Sections are separated by mono rule headers (`── talk key ───`), one control per line, with labels in Departure Mono 11 and values in Space Grotesk 13.

| Section | Controls |
|---|---|
| General | **Open at login**: off (default) / on (ADR-106). The agent registers its own bundle with the OS (`SMAppService.mainAppService`); the line under it reads the OS's state (`off`, `on: parliq opens when you log in`, `waiting for you: allow parliq in system settings › general › login items`, or `macos can't find this parliq…`), so a change made in System Settings shows here too. |
| Talk key | Key recorder (default Right ⌥); hold threshold (300 ms); "tap to start / tap to stop" default; latch double-tap window (350 ms) |
| Microphone | Device picker by UID; live meter; "prefer built-in mic when AirPods are connected" (on); **warm mic** after dictating: off / **2 min** / always (`audio.warm_window`, default 120 s), with the line "macOS shows the orange mic dot while it's warm. nothing is saved until you hold the key." While a Bluetooth mic is the input, the control shows "skipped: bluetooth mic". |
| Model | Catalogue (§2.11); active model; unload after idle: 1 / **3** / 5 / 10 / 30 min / keep hot (default 3 min; memory pressure parks earlier; spike S5 may move the default) |
| Output | Paste vs editor default; realtime default (off); **sounds: off** (default) / stop sound and cancel click, which play only after capture has closed; **per-app style table** (below) |
| Cleanup | Default style; per-stage toggles S2–S8; **lists** (`cleanup.lists`): off / labels / labels+commands, defaulting by style (Light → labels+commands, As I type → labels, Verbatim → off; rules in [07-cleanup-guards.md](07-cleanup-guards.md) §S5L); "show held-back badge" (on); Labs toggles mirrored read-only |
| Retention | Text: keep forever (default; 30/90/180/365 d/forever). Audio: 30 d (default; 7/30/90 d/forever). Bench-pinned takes: text and audio forever. Cancelled takes: 24 h (fixed). Disk used; `[clean up now]`. Defaults confirmed by the user in R2. Purge coverage (versions, search index, drafts, Labs copies) is defined in [02b-data-ipc.md](02b-data-ipc.md). |
| Permissions | Live status per service, `[open settings]`, `[fix stale grant]` |
| Advanced | Log location, diagnostics export, QoS self-check result, IPC socket path |

**Per-app style defaults:**

| App | Bundle id | Style |
|---|---|---|
| Ghostty | `com.mitchellh.ghostty` | As I type |
| Terminal | `com.apple.Terminal` | As I type |
| iTerm2 | `com.googlecode.iterm2` | As I type |
| T3 Code | `[verify with osascript -e 'id of app "T3 Code"']` | As I type |
| Claude | `com.anthropic.claudefordesktop` `[verify]` | As I type |
| ChatGPT | `com.openai.chat` `[verify]` | As I type |
| everything else | — | Light |

The table is editable (add the frontmost app, remove, change the style). It's read at key-down into the take's settings snapshot.

#### 3.3.5 Labs

```
── labs ───────────────────────────────────────────────────────────────────────
 ── (lab scene deferred, ADR-032) ──
 [BENCH]  cleanup a/b
 corpus: pinned (50) ▾   models: ☑ nemotron-0.6b  ☑ parakeet-unified  [⌘R run]
 MODEL              NER    WER   CWER  HELD%  P50  P95   RTF   PEAK    E/min
 nemotron-0.6b      98.6   6.1%  2.0%  1.2%    58  104  .04  262MB   11J
 parakeet-unified   98.4   5.4%  2.6%  1.4%    92  171  .07  318MB   16J
 nemotron-0.6b      [██████████████████████████▌░░░] 47/50
 per-take drilldown ▸
```

The numbers above are illustrative, not measurements. `HELD%` is 09's `held_takes_pct` (takes with ≥ 1 held edit; the ≤ 2 % bar). `held_patch_rate` per rule and guard is in the drill-down and Cleanup A/B, not the summary row. `P50`/`P95` are 09's paced-replay key-up→text, not 10's observed-in-target headline metric.

- **Cards** (tab strip): Bench (the centrepiece) and Cleanup A/B. The experiment cards (Words on screen, Correction watch, Verbal repair R3) are deferred (ADR-032); when built, each shows a one-line description, its runtime cost and an on/off switch ([09-labs.md](09-labs.md)).
- **Table:** Departure Mono 11 throughout. The header row is uppercase, with a 1 px fg rule below. Big summary numbers above the table use Departure Mono 22. The best value per column is inverse; deltas against the baseline row show as `+0.4` / `−12` text with no colours. Ember marks only critical-word errors in the drill-down.
- **Progress bars:** a 50 % dither fill while running, solid when done.
- **Drill-down:** three columns (reference | model A | model B) in Space Grotesk 13. Critical-word errors get an ember underline plus `[NEG]`/`[NUM]`/`[NAME]` tags in mono.
- When a run completes, the result numbers do one **ASCII scramble** reveal (§5.8). This is the only place numbers animate, and only once.

#### 3.3.6 Onboarding

```
┌──────────────────────────────────────────────────────────┐
│ ░▒▓ dithered scene: Piq hatching from an egg ▓▒░         │
│                                                          │
│  PARLIQ · setup                           [step 2 of 8]  │
│  ────────────────────────────────────────────────────    │
│  [✓] 01  microphone        granted     ▁▂▅▇▅▂  test      │
│  [ ] 02  accessibility     needed      [open settings]   │
│          lets parliq paste and read the caret context    │
│  [ ] 03  input monitoring  needed      [open settings]   │
│          lets parliq hear the talk key in every app      │
│  [ ] 04  talk key          type { [ | — use right ⌥?     │
│  [ ] 05  warm mic          (•) 2 min  ( ) always  ( ) off│
│          first word never cut · orange dot while warm    │
│  [ ] 06  model             nemotron-0.6b 564 MB [get]    │
│  [ ] 07  try it            hold right ⌥, wait for fill:  │
│          "omarchy runs on the mbp-m1, not the mini"      │
│  [ ] 08  open at login     ( ) yes, open at login ( ) not now │
│                                                          │
│  something stuck? → [fix stale permissions]              │
└──────────────────────────────────────────────────────────┘
```

- Shown inside the Studio window in place of the tabs until all rows are done or skipped.
- Row 08 offers open at login once, at the end (ADR-106): either answer settles it, and it's already ticked when the login item is on. It changes the same OS registration as Settings › General.
- This is the only Studio view that polls: permission status via IPC at 1 Hz, while visible.
- Rows tick with a 120 ms inverse flash. No confetti.

#### 3.3.7 About

- The dithered Piq-on-perch scene, the version and git SHA, licences (Parliq MIT; fonts OFL; Hex MIT and Inlay MIT credits), and a link to the README budgets.
- Clicking Piq 7 times is the Credits easter egg (§7), deferred (ADR-032).

### 3.4 Menu bar item

- **Glyph:** an 18 × 18 pt template image (§6.5). Two variants: eye closed = idle, eye open with a dot = recording. Optional third variant: eye half-open = **mic warm** (the next press is instant). No animation.
- **Menu** (standard `NSMenu`, system font, rebuilt only on open):

```
 Parliq — idle · 18 MB · nemotron-0.6b
 ──────────────────────────────────────
 Start dictation                     ⌥R
 ✓ Paste into app  ○ Editor mode    ⌃⌥E
 ○ Realtime text                    ⌃⌥R
 Style ▸  Light ✓ · As I type · Verbatim
 ──────────────────────────────────────
 Paste last                         ⌃⌥V
 Recover cancelled take             ⌃⌥Z
 Show kept-as-said edits            ⌃⌥H
 ──────────────────────────────────────
 History…    ⌘1        Vocabulary…  ⌘2
 Labs…       ⌘3        Settings…    ⌘,
 Model ▸  nemotron-0.6b ✓ · parakeet-unified
 ──────────────────────────────────────
 ⚠ permissions: fix…        (only when needed)
 Quit Parliq                         ⌘Q
```

After a crash, startup recovery adds `⌁ Paste recovered take   ⌃⌥V` above Quit, and a `⌁` after the status glyph, while a recovered draft is on offer. Both clear after the next delivered Paste Last. The HUD shows nothing at launch (ADR-050). The status line reads `bench 33/50 · ~3 min left` while a bench runs (`bench 33/50 · paused · dictating` while dictation holds it; no time left until this session has finished a unit) and `● recording 0:12` during a take. It updates only when the menu opens, via `menuNeedsUpdate:`; the glyph never changes for a bench (ADR-089).

On Windows and Linux (M7/M8) the same items are a flat Rune `Tray` menu; the status line updates when the menu opens. A warm mic shows as `◌ mic warm` in the status line.

---

## 4. Keyboard shortcuts

### 4.1 Global (agent, via the input tap thread)

[06-delivery.md](06-delivery.md) owns these: matching, consumption and the reducer. This table is what the user sees. "Consumed" means the active tap withholds the key-down and key-up from the focused app. In listen-only mode nothing can be consumed, so every combo also reaches the app; onboarding says so (§2.10).

| Key | Action | When the active tap consumes it |
|---|---|---|
| hold ⌥R | Talk | Never: the bare modifier passes through. A chord during arming cancels silently and reaches the app; it never starts the warm window and cancels any model warm-up it began. |
| double-tap ⌥R | Latch (toggle mode) | Never |
| ⌥R tap while latched | Stop | Never |
| Esc during a take | Cancel | Only while a take is active |
| ⌃⌥V | Paste last | Always (when bound) |
| ⌃⌥E | Editor mode on/off | Always (when bound) |
| ⌃⌥R | Realtime on/off | Always (when bound) |
| ⌃⌥H | Show kept-as-said popover | Only within 10 min of a take with held edits; otherwise passes through |
| ⌃⌥Z | Recover cancelled take | Only within 60 s of a cancel; otherwise passes through |

Conflict policy: every global combo is rebindable or can be unbound in Settings › Talk key.

### 4.2 HUD popover

`↑`/`↓` select · `A` apply · `⌫` dismiss · `Esc` close.

### 4.3 Editor

See §3.2.

### 4.4 Studio

| Scope | Keys |
|---|---|
| Window | `⌘1`–`⌘4` tabs (`⌘4` = Settings), `⌘,` Settings, `⌘W` close (quits Studio), `⌘F` search in the current tab |
| History | `↑↓` `Space` `⏎` `⌘C` `T` `R` `A` `⌘B` `⌫` |
| Vocabulary | `⌘N` `⏎` `⌫` `⌘T`; inbox `⏎` accept, `⌫` reject |
| Labs | `⌘R` run, `⌘.` stop, `⌘E` export, `⏎` drill into the selected row |

---

## 5. Design system

### 5.1 Colour tokens

Four colours. Tints are opacity only. Dark mode swaps the roles of ink and paper and uses slightly brighter variants of ash and ember for contrast.

| Token | Light | Dark | HUD (always) | Use |
|---|---|---|---|---|
| `ink` | `#15130F` | `#15130F` | `#15130F` | Light: text and primary borders. Dark: background. HUD background. |
| `paper` | `#F3ECDD` | `#F3ECDD` | `#F3ECDD` | Light: background. Dark: text. HUD text. |
| `ash` | `#6F685C` | `#9A9283` | `#9A9283` | Secondary text, tentative text, deletions, hairlines (at 40 %) |
| `ember` | `#D9541E` | `#FF6A2B` | `#FF6A2B` | **The one accent:** recording dot, `◆` held badge, critical-word errors, focus ring, caret, Piq's beak |

**Semantic roles:**

| Role | Light | Dark |
|---|---|---|
| `bg` | paper | ink |
| `fg` | ink | paper |
| `muted` | ash | ash (dark) |
| `accent` | ember | ember (dark) |
| `rule` | ash @ 40 % | ash @ 40 % |
| `hover` | fg @ 8 % | fg @ 8 % |
| `selected` | fg background, bg text (inverse) | same |
| `border` | ink 100 % | paper @ 18 % |

**Contrast** (WCAG, computed):

| Pair | Ratio | Verdict |
|---|---|---|
| ink on paper | 15.8 : 1 | AAA |
| ash on paper | 4.7 : 1 | AA for secondary text |
| ember on paper | 3.4 : 1 | **glyphs, fills and ≥ 18 pt only, never body text** |
| ink on ember fill | 4.6 : 1 | AA (error inversion) |
| paper on ink | 15.8 : 1 | AAA |
| ash-dark on ink | 6.0 : 1 | AA |
| ember-dark on ink | 6.5 : 1 | AA |

**Rules:**
- No other hues. No red or green semantics.
  - Success is a glyph (`✓`), not a colour.
  - Errors are an inversion (ember fill, ink text) plus `!`.
  - Deltas are signed text, not colour.
- Ember is never used for body text on paper.
- **Increase Contrast** (`NSWorkspace.accessibilityDisplayShouldIncreaseContrast`): ash becomes fg, `rule` becomes fg at 100 %, and the HUD border becomes paper at 60 %.

### 5.2 CSS custom properties (for the HTML docs and any web surface)

The orchestrator styles the HTML docs with this block verbatim. It's generated from the Rust tokens (§5.3) by `cargo xtask tokens`, so app and docs can't drift.

```css
:root {
  /* palette */
  --pq-ink: #15130F;
  --pq-paper: #F3ECDD;
  --pq-ash: #6F685C;
  --pq-ember: #D9541E;
  --pq-ash-dark: #9A9283;
  --pq-ember-dark: #FF6A2B;

  /* semantic (light) */
  --pq-bg: var(--pq-paper);
  --pq-fg: var(--pq-ink);
  --pq-muted: var(--pq-ash);
  --pq-accent: var(--pq-ember);
  --pq-rule: rgb(111 104 92 / 0.40);
  --pq-hover: rgb(21 19 15 / 0.08);
  --pq-tint-18: rgb(21 19 15 / 0.18);
  --pq-border-color: var(--pq-ink);
  --pq-sel-bg: var(--pq-fg);
  --pq-sel-fg: var(--pq-bg);
  --pq-code-bg: var(--pq-ink);
  --pq-code-fg: var(--pq-paper);

  /* HUD (same in both appearances) */
  --pq-hud-bg: var(--pq-ink);
  --pq-hud-fg: var(--pq-paper);
  --pq-hud-muted: var(--pq-ash-dark);
  --pq-hud-accent: var(--pq-ember-dark);
  --pq-hud-border: rgb(243 236 221 / 0.18);

  /* type */
  --pq-font-sans: "Space Grotesk", "Helvetica Neue", Helvetica, Arial, sans-serif;
  --pq-font-mono: "Departure Mono", "SF Mono", ui-monospace, Menlo, monospace;
  --pq-text-display: 600 28px/32px var(--pq-font-sans);
  --pq-text-title: 600 20px/24px var(--pq-font-sans);
  --pq-text-body: 400 15px/22px var(--pq-font-sans);
  --pq-text-ui: 500 13px/18px var(--pq-font-sans);
  --pq-text-label: 400 11px/16px var(--pq-font-mono);
  --pq-text-num: 400 22px/24px var(--pq-font-mono);
  --pq-label-tracking: 0.08em;

  /* space (4 px grid) */
  --pq-space-1: 4px;
  --pq-space-2: 8px;
  --pq-space-3: 12px;
  --pq-space-4: 16px;
  --pq-space-5: 24px;
  --pq-space-6: 32px;
  --pq-space-7: 48px;

  /* borders, shadow, radius */
  --pq-border: 1px solid var(--pq-border-color);
  --pq-hairline: 1px solid var(--pq-rule);
  --pq-radius: 0;
  --pq-shadow-hard: 2px 2px 0 rgb(21 19 15 / 0.30);
  --pq-focus: 1px solid var(--pq-accent);
  --pq-focus-offset: 1px;

  /* motion */
  --pq-dur-micro: 120ms;
  --pq-dur-reveal: 240ms;
  --pq-dur-scramble: 300ms;
  --pq-ease-out: cubic-bezier(0.2, 0.7, 0.2, 1);
  --pq-sprite-fps: 4;

  /* dither masks (4×4 Bayer, 1 dither px = 1 CSS px; colour comes from background-color) */
  --pq-dither-25: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='4' height='4' shape-rendering='crispEdges'%3E%3Cpath d='M0 0h1v1H0zM2 0h1v1H2zM0 2h1v1H0zM2 2h1v1H2z'/%3E%3C/svg%3E");
  --pq-dither-50: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='4' height='4' shape-rendering='crispEdges'%3E%3Cpath d='M0 0h1v1H0zM2 0h1v1H2zM1 1h1v1H1zM3 1h1v1H3zM0 2h1v1H0zM2 2h1v1H2zM1 3h1v1H1zM3 3h1v1H3z'/%3E%3C/svg%3E");
  --pq-dither-75: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='4' height='4' shape-rendering='crispEdges'%3E%3Cpath d='M0 0h4v1H0zM1 1h1v1H1zM3 1h1v1H3zM0 2h4v1H0zM1 3h1v1H1zM3 3h1v1H3z'/%3E%3C/svg%3E");
}

@media (prefers-color-scheme: dark) {
  :root:not([data-theme="light"]) {
    --pq-bg: var(--pq-ink);
    --pq-fg: var(--pq-paper);
    --pq-muted: var(--pq-ash-dark);
    --pq-accent: var(--pq-ember-dark);
    --pq-rule: rgb(154 146 131 / 0.40);
    --pq-hover: rgb(243 236 221 / 0.08);
    --pq-tint-18: rgb(243 236 221 / 0.18);
    --pq-border-color: rgb(243 236 221 / 0.18);
    --pq-code-bg: rgb(243 236 221 / 0.06);
    --pq-code-fg: var(--pq-paper);
  }
}
:root[data-theme="dark"] {
  --pq-bg: var(--pq-ink);
  --pq-fg: var(--pq-paper);
  --pq-muted: var(--pq-ash-dark);
  --pq-accent: var(--pq-ember-dark);
  --pq-rule: rgb(154 146 131 / 0.40);
  --pq-hover: rgb(243 236 221 / 0.08);
  --pq-tint-18: rgb(243 236 221 / 0.18);
  --pq-border-color: rgb(243 236 221 / 0.18);
  --pq-code-bg: rgb(243 236 221 / 0.06);
  --pq-code-fg: var(--pq-paper);
}

@media (prefers-reduced-motion: reduce) {
  :root { --pq-dur-micro: 0ms; --pq-dur-reveal: 0ms; --pq-dur-scramble: 0ms; --pq-sprite-fps: 0; }
}

/* usage: a dithered fill in the current fg colour */
.pq-dither-50 {
  background-color: var(--pq-fg);
  -webkit-mask-image: var(--pq-dither-50); mask-image: var(--pq-dither-50);
  -webkit-mask-size: 4px 4px; mask-size: 4px 4px;
  image-rendering: pixelated;
}
```

### 5.3 Rust token module (single source of truth)

`crates/parliq-core/src/design.rs`. No platform types; the HUD converts these to `CGColor`/`CTFont`, and the Studio toolkit to its own colour type.

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);
#[derive(Clone, Copy, Debug)]
pub struct Rgba(pub Rgb, pub f32);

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
pub enum Appearance { Light, Dark, Hud }

pub struct Roles { pub bg: Rgba, pub fg: Rgba, pub muted: Rgba, pub accent: Rgba,
                   pub rule: Rgba, pub hover: Rgba, pub border: Rgba, pub shadow: Rgba }

pub const fn roles(a: Appearance) -> Roles { /* table in §5.1 */ unimplemented!() }

pub mod space { pub const S1: f32 = 4.0; pub const S2: f32 = 8.0; pub const S3: f32 = 12.0;
                pub const S4: f32 = 16.0; pub const S5: f32 = 24.0; pub const S6: f32 = 32.0; pub const S7: f32 = 48.0; }
pub mod motion { pub const MICRO_MS: u32 = 120; pub const REVEAL_MS: u32 = 240; pub const SCRAMBLE_MS: u32 = 300;
                 pub const SCRAMBLE_FPS: u32 = 30; pub const SPRITE_FPS_AMBIENT: u32 = 4; pub const SPRITE_FPS_HUD: u32 = 6;
                 pub const BAR_HZ: u32 = 30; pub const RT_MIN_INTERVAL_MS: u32 = 160;
                 pub const SCRAMBLE_CHARSET: &str = "░▒▓#/\\|+*·"; }
pub mod typescale { /* (family, size_pt, line_pt, weight) per role: Display, Title, Body, Ui, Label, Num, RealtimeHud */ }
pub mod hud { pub const W: f32 = 232.0; pub const H: f32 = 36.0; pub const W_RT: f32 = 420.0; pub const H_RT: f32 = 84.0;
              pub const BARS: usize = 15; pub const BAR_W: f32 = 2.0; pub const BAR_GAP: f32 = 2.0;
              pub const BAR_MIN_H: f32 = 2.0; pub const BAR_MAX_H: f32 = 20.0; pub const DOCK_GAP: f32 = 64.0; }
```

### 5.4 Type

- **Grotesk sans: Space Grotesk** (SIL OFL 1.1, variable, 300–700). Used for headlines, UI text, and **all dictated text** (editor, History, realtime HUD, test field).
- **Mono: Departure Mono** (SIL OFL 1.1, a pixel mono on an 11 px grid). Used for labels, the rail, timers, badges, key hints, tables, rule ids and ASCII art. Use it **only at 11 or 22 pt** so it stays pixel-crisp.
- Both fonts, with their OFL texts, are staged by `cargo xtask bundle` into **each** bundle's own `Contents/Resources/Fonts/` (`Parliq.app` and the nested `Parliq Studio.app`), and each process loads them from its own main bundle ([08-platform-build.md](08-platform-build.md)). The agent registers them process-scoped; Studio passes them to Rune's `AppSpec`. No network. Fallback for very long mono blocks (diffs over ~40 lines): SF Mono 12, a system font and the only allowed third face.

| Role | Font | Size / line | Weight / case |
|---|---|---|---|
| Display (onboarding, Labs header) | Space Grotesk | 28 / 32 | 600 |
| Title (tab heading in docs) | Space Grotesk | 20 / 24 | 600 |
| Body / dictated text | Space Grotesk | 15 / 22 | 400 |
| UI small, realtime HUD | Space Grotesk | 13 / 18 | 500 (realtime: 400) |
| Section label, rail, timer, badges, tables | Departure Mono | 11 / 16 | UPPERCASE for section labels only, +0.08 em |
| Big numbers (bench) | Departure Mono | 22 / 24 | — |

**Copy case:**
- Section labels are UPPERCASE mono (`HISTORY`, `KEPT AS SAID`).
- Inline mono labels and HUD status are lowercase (`kept as draft`, `heard nothing`).
- Sentences in UI copy use sentence case. Product names keep their own case.

### 5.5 Spacing, borders, layout

- 4 pt base grid, scale `4 · 8 · 12 · 16 · 24 · 32 · 48`.
- **Square corners everywhere we draw:** HUD, popover, editor, buttons, inputs, chips, focus ring, tables. Only OS window frames keep their corners.
- **1 px borders.**
  - Primary containers: `border` role.
  - Dividers: `rule`.
  - Focus ring: 1 px `accent` outline with a 1 px gap. No glow.
- **No shadows**, except the hard offset shadow (2/2/0, ink 30 %) on the HUD, the popover and the editor.
- **Section headers** use the ASCII rule style `── title ──────────` in Departure Mono 11, with the rule filling the width in `rule` colour.
- **Buttons:** 1 px border, 24 pt high, horizontal padding 8, label in Space Grotesk 13/500. Pressed = 1 px inset (content moves 1 pt down/right). Primary = inverse. Key hints are shown in mono, inside brackets, before the label where useful: `[⌘R run]`.
- **Inputs:** 1 px border, 28 pt high, no fill. Focus = ember 1 px outline with a 1 px offset.
- **Tables:** no zebra stripes, 1 px `rule` row separators, uppercase mono header with a 1 px fg rule below it. Numeric columns keep a fixed width; the label column takes what's left, and a long label is cut with `…` at least 12 pt before the first numeric column.
- **Text that doesn't fit is cut with `…`, never clipped mid-glyph.** Paths and file names are cut in the middle so the root and the last folder stay visible (`/Users/…/results/exports`); a field shows its whole text while it has focus. Labels are cut at the end. Wrapped notes keep the pane's padding on both sides.

### 5.6 Glyphs and icons

There's no icon font. Glyphs come from the two fonts. The set:

| Glyph | Meaning |
|---|---|
| `✓` | done / granted |
| `◆` | held back |
| `⌁` | draft (nothing posted) |
| `→` | sent, not verified |
| `!` | error |
| `⚑` | uncertain word |
| `✎` | edited |
| `×` | cancelled |
| `▣` | pinned |
| `🔒` | latched (the only emoji, system-rendered) |
| `⌫` | dropped / delete |
| `↶` | undo |
| `▶` | play |
| `▌` | caret |
| `·:·` | thinking |
| `▁▂▃▄▅▆▇█` | levels |
| `░▒▓█` | bars / dither |

Glyphs missing from Departure Mono (`✓ ◆ ⌁ ⚑ ▣ ⌫ ↶ ▶ ⌃ ↩ ✎ ✂`) fall back to **Parliq Glyphs**, a bundled OFL subset of Adwaita Mono and Noto Sans Symbols 2 redrawn on Departure Mono's advance and line metrics (`assets/fonts/`, built by `tools/convert/parliq_glyphs.py`, ADR-052). The HUD names it as Departure Mono's Core Text cascade list on macOS and as the second family of `Departure Mono, Parliq Glyphs` in Rune. SF Mono isn't used: it can't be checked from desk-1, isn't ours to bundle, and lacks some of these. `cargo xtask assets --check-glyphs` fails on any glyph a HUD string can draw (every phase, outcome and marker) or that this table lists, when neither font maps it; `🔒` is system-rendered and exempt.

### 5.7 Dithering and ASCII texture

**Technique:**
- 4 × 4 Bayer ordered dither, two palette colours per image (fg on transparent).
- Rendered **at build time** by `cargo xtask assets` from source greyscale art to 1-bit PNGs. Shown at integer scale (1 dither px = 2 device px on Retina) with nearest-neighbour filtering.
- **No runtime dithering in the app.**
- The HTML docs may dither at load with a tiny canvas script (§9) or use the CSS masks in §5.2.

Bayer matrix (threshold = value / 16):

```
 0  8  2 10
12  4 14  6
 3 11  1  9
15  7 13  5
```

| Yes ✓ | No ✗ |
|---|---|
| Onboarding scene; Labs header scene; History empty state (Piq asleep under stars); About | Behind any text, editable or not |
| Progress fills: 50 % dither while in progress, solid when done (downloads, bench bars, HUD processing shimmer) | Bubble background, editor, history rows, diffs, settings forms |
| Piq sprites | The menu bar icon (it must be a template image) |
| ASCII rules for section headers, bench bars `████▌░░`, waveforms `▁▂▅▇`, loading `[··· ]` | ASCII "decoration" that carries no information |

**Calm rule:** at most **one** dithered scene per screen, and **never** in a surface that's open while you dictate. The HUD, popover and editor stay flat.

**Asset budget:** all scenes together ≤ 150 KB as 1-bit PNG. Each scene is ≤ 320 × 120 dither px.

### 5.8 Motion

| Kind | Where | Spec |
|---|---|---|
| Micro | Hover, press, toggle | 120 ms, ease-out, opacity or 1 px inset only |
| Reveal | Panel show/hide, tab switch | 240 ms opacity. The HUD also rises 4 pt. No scale, no blur. |
| Level bars | HUD, `listening`/`latched` only | ≤ 20 Hz timer, present only when a quantised height changes |
| Processing shimmer | HUD `processing` | 4 frames at 8 fps |
| Piq (HUD) | HUD states | Sprite frames at 6 fps, ≤ 8 frames per state, atlas rect stepping |
| Piq (ambient) | Studio only | Blinks every 4–9 s at random, sleep `z Z` drift at 2 fps; frame swaps (`steps()`), never tweened |
| ASCII scramble | Studio section titles on first reveal; tab title change; bench result numbers once when a run finishes | 300 ms at 30 fps. Charset `░▒▓#/\|+*·`. Resolves left to right: char *i* settles at `300·(i+1)/n` ms. ≤ 3 labels at once. |
| Twinkle | Studio empty-state stars only | 1-px stars swap between two dither frames at 2 fps |

**Hard rules:**
1. **Never scramble, type out, fade per letter or otherwise animate dictated text, transcript text, history text, or any number the user must trust.** The single exception is the bench result reveal, once, after the numbers are final. A dictation tool must never look like it's changing your words.
2. Ambient motion runs only while the Studio window is key **and** visible (occlusion state). It stops under Reduce Motion, Low Power Mode, and on battery below 20 %.
3. **Reduce Motion:** reveals are instant, Piq holds a still frame, the bars become a 3-step static meter updated at 4 Hz, and the shimmer becomes a static 50 % dither.

### 5.9 Copy voice

- Calm, short, lowercase in mono contexts, never cute in error states.
- Piq never "speaks" except in the two easter eggs. Copy says "parliq", not "I".
- Say what happened and what to do: `mic busy (FaceTime) · click to pick another`.
- Never use "AI", "smart", "magic" or "oops".
- The guard vocabulary is fixed: "kept as said", "would change a negation", "would add a number" ([07-cleanup-guards.md](07-cleanup-guards.md) §6.6).

### 5.10 Accessibility

- Every custom control has an AX role and label. The HUD is described in §3.1.5.
- Studio is fully keyboard-operable: the rail is reachable with `⌃⇥`; tables and lists use arrow keys.
- Contrast is per §5.1, and Increase Contrast is honoured.
- Reduce Motion is honoured (§5.8).
- Dynamic sizes (deferred, ADR-032): Studio would respect a user setting "text size" (100 %/115 %/130 %), which scales the Space Grotesk roles. Departure Mono switches from 11 to 22 at 130 % so it stays on its pixel grid.

---

## 6. Piq, the creature

### 6.1 Who

Piq (pronounced "peek") is a tiny pixel **parakeet**.
- It's a nod to the Parakeet/NeMo model family that does the listening, and to the end of "Parliq".
- Parakeets repeat what they hear; Piq repeats you *exactly*. That's the product promise.
- It's calm, it never talks over you, and it lives mostly in Studio. In the HUD it's a 24-pt indicator, not a mascot.

### 6.2 Sprite spec

| Property | Value |
|---|---|
| Grid | 12 × 12 art pixels per frame |
| Palette indices | `.` transparent · `#` ink · `o` paper · `e` ember · `a` ash |
| Scale | HUD: 1 art px = 2 pt (24 pt, 4 device px on Retina). Studio scenes: 1 art px = 4 pt (48 pt). Never non-integer. |
| Readability | Paper body with an ink outline. On ink backgrounds (HUD, dark Studio) the outline disappears and the silhouette reads from the paper fill. On paper backgrounds the ink outline defines it. One atlas serves every appearance. |
| Source format | Plain-text grids in `assets/piq/<state>.piq`: one frame per 12-line block, frames separated by a blank line, header `# state fps loop` |
| Build | `cargo xtask assets` packs the grids into `piq_hud.png` (HUD states, ≤ 8 KB) and `piq_studio.png` (all states, ≤ 8 KB) as RGBA atlases, one row per state, frames left to right, plus `piq.json` with frame rects and fps. |
| Runtime | HUD: `contentsRect` stepping on one layer. Studio: image-node source rect. No procedural drawing. |

**Base frame** (`idle`, facing right, perched). It's reference art: refine it freely as long as the grid, palette and frame counts hold.

```
   0 1 2 3 4 5 6 7 8 9 A B
0  . . . . # # # # . . . .
1  . . . # o o o o # . . .
2  . . # o o o o # o # . .
3  . . # o o o o o o # e .
4  . . # o o o o o o # e e
5  . . # o o o o o # . e .
6  . # o o # # # o # . . .
7  . # o # o o o # # . . .
8  . # o o # # # o # . . .
9  . . # o o o o o # . . .
A  . # # . # a # a # . . .
B  # # . . . . . . . . . .
```

- Eye: `#` at (7,2).
- Beak: ember at (A,3), (A,4), (B,4), (A,5).
- Wing: the ink chevron at rows 6–8.
- Tail: rows A–B, cols 0–2.
- Feet: ash at (5,A) and (7,A).

### 6.3 States and frames

| State | Surface | Frames | fps | Loop | Description (delta from base) |
|---|---|---|---|---|---|
| `idle` | Studio | 1 | — | — | base frame |
| `sleep` | Studio empty state, About | 4 | 2 | yes | eye closed (row 2 col 7 → `o`), `z`/`Z` art pixels drift up-right outside the bird (canvas cols A–B, rows 0–2) |
| `blink` | Studio ambient | 2 | 6 | once | eye closed for 1 frame |
| ~~`arming`~~ | — | — | — | — | dropped with the empty `arming` bubble (ADR-038); no Piq before samples flow |
| `listening` | HUD | 3 | — | by RMS bucket | leans 2 px back from the bars; a sound arc `)` in paper at col B: none / short / tall |
| `thinking` | HUD | 3 | 6 | yes | `·:·` dots above the head cycle (rows 0, cols 9–B) |
| `done` | HUD | 4 | 6 | once | hop: body up 1 px, feet off the perch, back down, and stays perched |
| `held` | HUD, popover | 2 | 6 | hold | a tiny ember `◆` above the beak, rows 0–2 ("I kept your words") |
| `error` | HUD | 2 | 6 | yes | feathers ruffled (outline jitter 1 px), `?` in paper above-left of the head |
| `fly` | Studio (Polly egg) | 2 | 6 | yes | feet tucked, wing chevron up / down |
| `egg` | Onboarding, model download | 4 | — | by progress 0/33/66/100 % | Piq pecks an egg; the egg cracks per step; at 100 % a chick Piq |
| `lab` | Labs header | 4 | 2 | yes, while a bench runs | on a stool, goggles (ash), swirling a beaker (ember liquid) |
| `nightcap` (deferred, ADR-032) | Studio, 00:00–05:00 local | overlay | — | — | a 3-px cap in ash on top of any Studio state |

The HUD atlas contains `listening`, `thinking`, `done`, `held` and `error`: 14 frames (`steno` removed in R2, `arming` with ADR-038). The reference frame now has one row of headroom and its beak joins the body (the ink outline vanishes on the HUD's ink, so a beak beyond it floated); the grids are first-pass art, free to refine (ADR-075).

### 6.4 Scenes (dithered, Studio only)

| Scene | Where | Content | Size (dither px) |
|---|---|---|---|
| `perch_night` | History empty state, About | Piq `sleep` on a branch, 1-px stars (twinkle) | 320 × 120 |
| `egg` | Onboarding header | egg on a nest, Piq beside it; the egg frames come from the sprite | 320 × 120 |
| `lab` (deferred, ADR-032) | Labs header | stool, bench, beaker, sine-wave ASCII on a tiny CRT | 320 × 96 |

### 6.5 Menu bar glyph

A template image of 9 × 9 art px at 2 pt per px = 18 × 18 pt (36 × 36 px at @2x). Black = opaque.

```
idle (eye closed)        recording (eye open + dot)
. . # # # # . . .        . . # # # # . . .
. # # # # # # . .        . # # # # # # . .
# # # # # # # # .        # # # # . # # # .
# # # # # # # # #        # # # # . # # # #
# # # # # # # # .        # # # # # # # # .
# # # # # # # . .        # # # # # # # . .
. # # # # # . . .        . # # # # # . . .
. . # # # . . . .        . . # # # . . # #
. . . # . . . . .        . . . # . . . # #
```

The recording dot (bottom right) is part of the template, not coloured. macOS tints the glyph. No animation.

---

## 7. Easter eggs

**Hard rule: no easter egg ever changes pasted text, history text or timing, and none runs in the agent's HUD or editor.** They live in Studio only, so they cost the resident budget nothing.

1. **"Polly" (primary).**
   - **Trigger:** type `polly` into History search and press `⏎`. Or dictate "polly want a cracker" into the Vocabulary test field (the text stays in the test field; it's not a target).
   - **Payoff:** Piq flies across the window at 6 fps, leaving a 2-colour dithered trail that fades in 4 frames. The content area then flips for 6 s into an ASCII **Squawk Report**:

     ```
     ┌─ SQUAWK REPORT ──────────────────────────┐
     │ words you've said to me       48 213     │
     │ most-mangled name             omarchy ×14│
     │ "not"s i protected             1 207     │
     │ edits i kept as said              63     │
     │ fastest key-up→text             41 ms    │
     │ median key-up→text              63 ms    │
     │                        — piq, parakeet   │
     └──────────────────────────────────────────┘
     ```

   - The stats are computed locally from History by a single SQL query, and never leave the machine. The numbers don't scramble; they're shown settled. Any key or click dismisses it.
2. **"Squawk back"** is **deferred to later**. It needed a pitch-shifted playback graph for one joke; Polly alone meets the brief's "at least one hidden easter egg", at no extra plumbing.
3. **Credits** (deferred, ADR-032).
   - **Trigger:** click Piq in About 7 times.
   - **Payoff:** the egg cracks into a slow credits scroll (2 fps line steps) thanking Hex (anomalyco) and Inlay, with their MIT licences linked to the bundled files, plus the font authors.
4. **Night owl** (deferred, ADR-032; ambient, not hidden). Between 00:00 and 05:00 Piq wears a nightcap in Studio.
5. **Docs egg** (deferred for the app's own docs, ADR-032; the planning site already has it). Typing `piq` anywhere on a docs page makes Piq hop once across the page header. Typing `polly` shows a Squawk Report of the docs themselves (word count, number of decisions, number of `[unverified]` tags). It's off under `prefers-reduced-motion`.

---

## 8. UI performance constraints

[10-performance.md](10-performance.md) owns every budget and how it's measured; this table names the 10 row each surface must meet and the design choices that meet it. The [UI spike](../_reviews/S-ui-spike.md) column is evidence from bare fixtures on the M1 Pro, not a substitute for the 10 gates.

| Mode | Budget (10 row) | How it's achieved | Spike evidence |
|---|---|---|---|
| Idle: HUD hidden, Studio closed | `parliq` Idle (`Parked`): 0 UI wakeups/s; prewarmed HUD surface memory reported | HUD hidden, no presents, no Rune timers or animation alive; menu glyph static; menu status updated only in `menuNeedsUpdate:` | Rune prewarmed HUD hidden: 0.02 % CPU, 0.4 interrupt wakeups/s, 14.8 MiB footprint, 1.2 MiB graphics |
| HUD first frame | HUD first frame on key-down | Overlay built at launch; key-down only sets state and shows it. Measured from the physical key-down timestamp to the overlay's first appearance in `CGWindowListCopyWindowInfo` (WindowServer ordering), with Rune's first present as a secondary marker. | Rune prewarmed 18.6 ms (single probe); AppKit fallback 14.3 ms |
| Ready cue | key-down → listening cue (10), measured as `ready_cue_us` (the renderer's first presented `listening` frame, not the ingress timestamp) | Warm: `listening` on the first frame. Cold: flips on the first frame after the first valid sample, no extra hop through the engine; bubble-level change costs one state change | — (S8, S-UI2) |
| HUD visible, listening | HUD Bubble visible delta (footprint) and HUD Bubble animating (CPU) | ≤ 20 Hz timer, present only on quantised change, no allocation, no blur/vibrancy, no offscreen passes; skip ticks under load (§3.1.3) | Rune at 30 Hz continuous: 18.5 MiB, 5.7 % CPU (target ≤ 2 % with change-only presents, S-UI2) |
| Realtime text | Active Dictation `RT = on` delta | Applies the session's existing updates, at most one per 160 ms; whole-line layout. Never changes decoding. | — |
| Editor open, idle (M6b) | No Parliq timers | Autosave is event-driven: 2 s after the last edit, and after each take; preview element only while a take is live; redraw only on input | not measured; Rune `TextArea` IME documented, live check at M6b |
| Studio launch → first frame | Studio first frame (10) | Lazy tab construction; History list paged (first 100 rows); scenes are small PNGs. Needs a packaged, process-cold test. | Rune median 233 ms, first trial 612 ms (fixture, unpackaged) |
| Studio open, idle | `parliq-studio` open | Redraw only on input/IPC/sprite tick; ≤ 4 fps sprite ticks while key and visible; ≤ 3 concurrent scrambles; no continuous render loop | Rune 36.5 MiB, < 0.01 % CPU at 30 s |
| Studio closed | `parliq-studio` open: 0 MiB after close | Process exits on last window close | all three fixtures exited cleanly |
| Dictation during a bench | `dictation-during-bench` scenario (10) | Studio and HUD unaffected; the bench pauses cooperatively (§2.13) | — |
| Assets | asset report (`xtask assets --report`) | Fonts ≈ 200 KB `[unverified]`; dither scenes ≤ 150 KB total; Piq atlases ≤ 8 KB each; 1-bit / indexed PNGs | — |

**Rules the code must keep:**
1. Nothing in the agent animates while the HUD is hidden.
2. The audio thread never touches UI; it publishes one atomic. AX work stays on the AX worker. The input tap runs on its own `CFRunLoop` thread and only sends intents and HUD-show requests to main ([02-architecture.md](02-architecture.md), D-resolutions item 2). The main thread never blocks on the audio, engine, tap or store threads.
3. No UI work in the agent allocates per frame.
4. The agent links Rune (through `parliq-ui`) and, on macOS, no optional inference runtime, enforced by the `cargo tree` check in `xtask lint` ([08-platform-build.md](08-platform-build.md)). The HUD presents nothing while hidden; the editor releases its GPU surface when hidden.
5. The `listening` cue never shows before real samples are flowing, and every partial-coverage take carries a marker (01 F1a).

## 9. HTML docs styling guide (for the orchestrator)

The final HTML docs use the same design language. They must be self-contained: no network fonts, scripts or images.

- **Tokens:** paste the §5.2 block at the top of the shared `<style>`.
- **Fonts:** embed Departure Mono and Space Grotesk as base64 `woff2` in `@font-face` (OFL allows embedding with the licence; include a comment with the OFL notice). Sizes are roughly 20–90 KB each `[unverified]`. If size matters, embed only Departure Mono and let the sans fall back to Helvetica Neue.
- **Layout:** a fumadocs-style left rail (220 px, mono 11 uppercase section links, inverse for the active page) and a content column of max 760 px. Tables may break out to 1 040 px.
- **Headings:**
  - `h1`: display (28/32, 600).
  - `h2`: an ASCII rule header, mono 11 uppercase with `── ` before it and a `rule`-coloured line filling the row (`display: flex` plus an `::after` with a border-top).
  - `h3`: title (20/24).
- **Body:** 15/22 Space Grotesk, `fg` on `bg`. Links are `fg` with a 1 px underline; hover inverts.
- **Code:** `pre` gets `--pq-code-bg` and `--pq-code-fg`, Departure Mono 11/16 or SF Mono 12 for long blocks, 1 px border, square corners, 12 px padding.
- **Tables:** mono 11 uppercase header, 1 px `rule` row lines, no zebra, numbers right-aligned in mono.
- **Callouts:** `.pq-note` (1 px border, mono label `NOTE`), `.pq-decision` (inverse label `DECISION`), `.pq-unverified` (ember `◆` plus mono `UNVERIFIED`).
- **Diagrams:** Mermaid rendered to inline SVG at build time (no runtime script), re-coloured to tokens: strokes `fg`, fills `bg`, accent only for the critical path. Square nodes.
- **Hero:** each page may have one dithered banner (≤ 760 × 120), made with the `.pq-dither-*` masks over a few rectangles, or a static canvas dither of a gradient drawn once on load. Piq is drawn from the §6.2 grid as inline SVG `<rect>`s (12 × 12, `shape-rendering: crispEdges`).
- **Motion:** h2 titles scramble once when scrolled into view (IntersectionObserver, 300 ms, charset from §5.8). Never on body text, code or numbers. Disabled under `prefers-reduced-motion`.
- **Easter egg:** optional, §7 item 5.

## R2 changes

- HUD, popover and floating editor are Rune (prewarmed overlay behind `HudSurface`; `rune-kit` `TextArea`); menu bar is `NSStatusItem` via objc2 on macOS and Rune `Tray` on Windows/Linux; AppKit HUD is the macOS-only fallback (§1.1, §3.1, §3.2, §8).
- Truthful ready cue: `arming` (hollow ash dot, flat ash bars, `…`) → `listening` (ember dot, live bars) on the first valid sample; warm mic goes straight to `listening` (§2.1, §3.1.2).
- `◆ start may be cut` outcome suffix and `✂?` History badge for `onset_clip_suspected`; warm-mic choice in onboarding and Settings › Microphone (`audio.warm_window`).
- Steno removed: notation, §2.4 (reserved), wireframe, chip, shortcut, badge, Settings key, `steno` sprite.
- New §1.3 Rune vs GPUI and feature trimming; new §1.4 Windows/Linux surfaces (layer-shell overlay, Rune `Tray`, Right Ctrl default).
- Bars present only on change at ≤ 20 Hz (§3.1.3, §5.8); retention defaults confirmed.
- R2b (Astra/Fable): bubble-level cue (outline arming with hidden bars → filled listening with a 300 ms ember border; `mic starting…`), ember `start may be cut` shown during the take, ash `◆ cold start` for partial coverage, one-`◆` marker priority, `too short · discarded`, Bluetooth skips the warm window, nudges by state, talk-key conflict test in onboarding, optional warm menu glyph.
- R2b: windowless Rune app with overlays registered before `try_run`; editor overlay options; AX stays on the AX worker; Linux chips via Rune hit regions; `cleanup.lists` in Settings; editor and realtime in M6b; inbox, experiment cards, re-run versions, credits, night owl, lab scene, text size and docs egg deferred (ADR-032).

- R2c: `◆ cold start` replaced by the ash `✂?` glyph in its own slot; one `◆` item (`start may be cut` › `◆ N kept as said`); the nudge counts only flagged takes, never on Bluetooth or with `always`.

## M0 changes

- `arming` is an empty ink bubble with a dashed paper@55% border and no shadow, replacing the unfilled ash outline, which was hard to see on a bright wallpaper (S-UI2 on mini-m4). It stays free of ember: ember still appears only once real samples flow. The `arming` Piq frames are no longer shown; drop them when the atlas is built (§3.1.2, ADR-038).

## M1 changes

- Cancel shows `cancelled` (2 s) without `⌃⌥Z recover` until M6b builds recovery (ADR-053).
- `processing` reads "warming model" when the model was still loading (`HudPhase::Warming`).
- Glyph fallback is the bundled Parliq Glyphs, not SF Mono, checked by `xtask assets --check-glyphs` (ADR-052).
- The ember ready dot shows only on the `listening` bubble; outcome lines no longer keep it.
- The Rune HUD (Windows/Linux) shows the in-take onset warning (`◆` + `start may be cut`, 2 s) through the shared `parliq_platform::hud::OnsetWarning`, as the macOS HUD does.

## M4 changes

- Studio's History is built (ADR-064): the rail, the header, the list (takes, newest first, grouped by day, badges `◆N ✎ ⌁ → ✂? × ▣ +n`), search (prefix words over raw and final text; `is:held is:draft is:sent is:pinned is:edited is:cancelled is:partial app:<name>`), and the detail pane (outcome line in 06's words, a START line naming which coverage mark applied and `start_uncovered_us`, the raw → clean diff, kept-as-said items, the ASCII waveform and playback, metadata). Vocabulary, Labs and Settings are placeholders in the rail.
- With the agent's socket (ADR-066), History, playback, re-run (`R`), pin (`⌘B`), delete (`⌫⌫`) and apply (`A`) go through the agent, and the header shows its status (`agent · warm · mic off · settings r3`). Apply stores the override as a new version and Studio copies its text (the notice reads `applied the held edit · copied`). A second Menu › Open Studio switches the running Studio's tab over IPC (`Navigate`). On close, tab, selection and query go to the agent and come back at the next launch. Without an agent that answers, the header reads `history · N takes · agent status needs IPC`, History is read from the store read-only, and the actions answer `needs the agent`.
- The outcome line shows `key-up→transcript` (the stored version timing) rather than `key-up→text`, because the store doesn't record when the text was observed.
- The menu item is `Open Studio… ⌘1`; the per-tab items (`History… ⌘1`, `Vocabulary… ⌘2`, …) come when those tabs exist and IPC can switch a running Studio's tab.
- Not built yet: the empty-state dither scene (the line shows alone), hover tooltips on patches, and the Increase Contrast variant.
- Studio › Vocabulary is built (ADR "Studio Vocabulary and teach from History"): the term table (TERM, TYPED, SOUNDS LIKE, `⚠ risky`, `exact case`) with search, `⌘N` new, `⏎` edit, `⌫⌫` delete, an ash line under a row for what the gates decide (`⚠ "ruin" is a common word: too common to snap; applies only when the model is unsure`, `"GPU" was heard as an acronym: never snapped; replaced only as typed here`, a common term name), the rules listed read-only, and the test field (`⌘T`, cleanup in-process, Light style, patches and time). Every save goes to the agent and applies from the next take. The USED column, `[import csv]`, editing rules and the suggestions inbox (ADR-032) aren't built.
- Teach (`T`, or `[T teach]`) opens the teach sheet over the window, prefilled with the text selected in the take's final text or raw → clean diff (double-click selects a word; a double-click alone doesn't open the sheet). It shows `would change N earlier takes (of M replayed)`, `[preview]` with − before / + after lines, the taught take after the edit, the gate's safety line, compile errors (they block `[teach ⏎]`), and the note that the preview is cleanup over stored transcripts: the engine's spelling bias needs audio and starts with the next take.

**Manual checklist (Studio, mini-m4 dev bundle; `e2e studio-history` covers 2 and quitting; `e2e studio-actions` covers 6 and the window close in 3 through Studio's own close call, not the close button):**
1. Menu › Open Studio… opens one Studio window on History; choosing it again brings the same window forward (no second process: `pgrep -f parliq-studio` shows one).
2. The newest take is selected; its detail shows the final text, outcome line and any `✂?` / `◆` marks.
3. ⌘W (or the close button) quits Studio within 1 s, and the agent's menu item still works.
4. ↑/↓ move the selection; Space plays the take and the waveform fills in fg as it plays; Space pauses.
5. ⌘F focuses search; `is:partial` keeps only `✂?` rows; clearing the box restores the list.
6. With the agent running, ⌘B pins (▣), A applies the first held edit and copies it, R adds a re-run version, ⌫⌫ deletes the take; with the agent quit, they show `needs the agent`. ⌘C copies the final text.
7. Light and dark appearance both follow the system, with no colour besides ink, paper, ash and ember.

## M5 changes

- Studio › Labs is built (ADR-073): the Bench card and the Cleanup A/B card (13 §3.3.5). Bench: corpus (History `pinned`/`golden`/stored corpora with `last N` and reviewed-references-only filters, or the fixture clips), models from the registry, cleanup style, passes; `⌘R` starts the run **in the agent** (13 §2.13 step 2; Studio spawns no worker), `⌘.` stops it, the progress row reads `model [▒▒▒░░] 3/12 · candidate 1/2 · paused · dictating` and the header `bench 3/12`. The scorecard table has the columns `NER WER CWER HELD% P50 P95 RTF PEAK CPU/min PB E/min` with `n/K` rows when not every take was measured, `—` for unmeasured, the single best value per column inverse (no highlight for a tie or a lone value) and `Δ vs first` text rows. A footnote names what P50/P95, HELD%, CPU/min and process-billed energy are. `⌘E` writes `<stem>.md`, `<stem>-takes.csv` and `<stem>-scorecard.csv` into the directory typed beside it (default `~/Parliq/labs`, outside the folders macOS guards with a Files and Folders prompt). Past runs list newest first; `compare` on a row shows run-to-run deltas per candidate (matched on model and cleanup style). `⏎` opens the per-take drill-down (reference | delivered, `[NEG]`/`[NUM]`/`[NAME]` in ember).
- Cleanup A/B: source = the selected run's raw texts or a History corpus's raw transcripts; A and B styles; per rule `A/B applied · held · survival · hold-back` and the guards that held it; clicking a rule shows its example takes (raw | A | B, `◆ rule by guard`), else the takes that differ.
- Not built: the one-time ASCII scramble of result numbers (AGENTS.md: trusted numbers are never animated or scrambled, so the rule here yields), the lab scene, Make active, Import, two-model reference | A | B drill-down columns, user Pause/Resume (09 pauses only for dictation), corpus editing (`SaveBenchCorpus`).
- Without an agent, Labs reads stored runs read-only and can export them; Start, Stop and Cleanup A/B say they need the agent.

## M6a changes

- Tokens: `parliq_core::design` gained the type scale, shape, tints, scramble motion and the Bayer matrix; `cargo xtask tokens` generates §5.2 from it (`assets/tokens.css`) and `xtask lint` fails if the file or §5.2 drifts (ADR-074).
- Piq: grids in `assets/piq/`, atlases built by `cargo xtask assets`. The macOS HUD shows Piq at (6, 6, 24, 24) in every state but `arming`; the ready dot moves to x = 34 and the bars to x = 46. Time-driven states play as a discrete Core Animation keyframe animation on `contentsRect` (render server, no agent work); `listening` swaps frames only when the RMS bucket changes. Piq gives way when an outcome line wouldn't fit beside it (e.g. `✓ 132 w   ◆ start may be cut`); Reduce Motion holds a still frame. The Rune HUD (Windows/Linux) gets Piq with M7 (ADR-075).
- Polly (§7.1) is built in History search; the report reads `key-up→transcript` (the stored timing, as History's outcome line does) and shows `—` where History has no number. The Vocabulary-test trigger waits for the Vocabulary tab's test field.
- Not built yet: the processing shimmer strip, the dither scenes (`perch_night`, `egg`), Studio's ambient Piq.

## M6b changes

- **The floating editor is built** (`parliq_ui::editor::RuneEditor`, ADR-085): a Rune overlay with a `rune-kit` `TextArea` (no syntax feature), registered before `try_run` with `prewarm: false`, `KeyPolicy::OnDemand`, `OverlayInput::All` and the floating window level (3), bottom right, 520 × 360 pt, 24 pt from the edges. **It keeps its window after the first show rather than `release_gpu_when_hidden()`**, because Rune's macOS release path leaks +2.25 MiB per show/hide at the pinned rev (ADR-087); the §1.1 table and §3.2 row describe the target once Rune is fixed. Other threads feed it owned messages through `parliq_platform::EditorSurface`; it answers with `EditorEvent`s (autosave, Send, copy, visibility).
- **Draft surface (§2.7).** A take whose delivery posted nothing (`Draft`, `Failed` with text) is appended to the editor's draft as its own paragraph and the editor shows without focus. The HUD says `⌁ kept as draft · ⌘↩ insert` for 3 s. `Unconfirmed` never reaches it. Without a usable editor (the overlay reported `Unavailable`), the M1 path stays: a History draft, `⌁ kept as draft · ⌃⌥V`.
- **Editor mode (§2.8).** `⌃⌥E`, the menu item or Settings › Output `destination = editor` turn it on; the frontmost app is frozen as the destination (`→ <name>`). Each take is cleaned against the editor's own text before the caret (S9) and inserted there as one undo step; nothing is posted; the HUD says `✎ in editor · N w`. A take never replaces a selection: it lands after it.
- **Recovered and cancelled takes (§2.5, AC-21.2).** Startup recovery's drafts are inserted into the editor (shown), never pasted. An accepted take cancelled with Esc shows `cancelled · ⌃⌥Z recover` when History and the spool exist; `⌃⌥Z` (consumed only for 60 s) or Menu › Recover cancelled take re-reads its spool through the engine (the recovery path, same zero lead-in) into the editor.
- **One draft.** The editor's document is one `drafts` row with `reason = editor`, autosaved 2 s after the last edit and after each take, with every inserted take as a `draft_sources` row (so a recovered take's `Unconfirmed` still marks Paste Last as possibly duplicate). `⌘⌫` discards with `discarded · ↶ undo (⌘Z)` for 5 s, then tombstones the row (`DraftClosed { Discarded }`). `⌘N` starts a new draft and leaves the old one in History. An unsent editor draft reopens, hidden, at the next launch.
- **Send (`⌘↩`).** Saves, hides the editor, activates the destination (the one activation Parliq performs: `yieldActivationToApplication:` then `activateWithOptions:` with no options, ≤ 500 ms for it to be frontmost), then runs the ordinary delivery transaction with a fresh target. `Inserted`/`Unconfirmed` close the draft as sent (`sent_at_ms`; it stays a Paste Last candidate) and start a new one; anything else keeps the draft and shows the editor again with `couldn't send · kept`. With no destination (a draft opened without one), the app the user is in is still frontmost, because the editor never activates Parliq, and Send delivers there.
- **Realtime (§2.9).** `⌃⌥R`, the menu item or Settings › Output `realtime_visible`. The engine thread builds a preview by reading what the session has decoded (`EngineSession::preview`), at most every 160 ms and only while subscribed; the HUD (Core Animation) grows to 420 × 84 pt around its bottom centre with two wrapped lines above the meter row, stable in paper and tentative in ash, plus the ember `▌`; in editor mode the editor shows the same line between the document and the footer. It is never part of the document, its undo or autosave. The 600 ms final-text beat is built (below).
- **Destination picker (`→ <destination> ▾`, ADR-105).** Clicking the title lists the running apps with a Dock icon (never Parliq's own), by name, the current destination marked `→` and highlighted; a click (or ↑/↓ and ↩ once the editor is key) picks, Esc or a second click on the title closes it. The list is read from the OS only when it opens; nothing observes app launches. The pick is the draft's destination from then on: the coordinator stores it as the draft's target, and later takes (editor mode, unposted drafts) don't replace it until the draft is sent or a new one starts. A Send whose activation or delivery fails keeps the draft, shows `couldn't send · kept` and opens the picker by itself (§2.8 `⌘↩`).
- **Preview at the caret (§3.2, AC-8.6, ADR-105).** While shown, the editor's field holds Rune's input focus (not the keyboard: the panel still becomes key only on a click), so its ember caret is drawn and Rune reports the caret rect. The realtime preview is a separate element drawn on the panel background at that rect: right of the caret when at least 140 pt are left, else from the start of the next line, wrapped, clipped above the footer, the newest 160 characters of the stable text in the text colour, the tentative word in ash and the ember `▌`. Right of the caret it starts with the separator the insertion will add (the S9 join: one space after a word or closing punctuation, nothing after whitespace, an opener or at the start), so `…Thanks.` previews as `Thanks. Please…`, as it will be inserted; from a line start there's none. Display only: the delivered text is unchanged. It is never the document, its undo or autosave. With the picker open (or a discard pending) there's no caret, and the preview falls back to the line under the text.
- **Final-text beat (§2.9 step 4, ADR-105).** With realtime on, when the delivered text's words differ from the last live preview the bubble showed (they usually do: cleanup adds case and punctuation), the bubble shows the final text, without the caret, for 600 ms, then the outcome line. It starts after the take settled, so the paste never waits for it. A newer take's press ends it unseen; turning realtime off ends it at once. Only a bubble that draws live text runs it (the Core Animation HUD; the Rune HUD has no realtime text).
- **Differences from §3.2:** the text is Space Grotesk 15 on rune-kit's fixed 13 × 1.35 line (17.5 pt), not 22; the HUD `ED`/`RT` chips aren't built (the HUD is a click-through Core Animation panel on macOS, ADR-040), so the shortcuts and the menu are the toggles. The toggles change the mode for the session; Settings › Output holds the default across launches.

**Flow coverage (14 M6b exit: every flow in §2 has a fixture or a manual checklist entry).**

| Flow | Covered by |
|---|---|
| §2.1 hold-to-talk, edge states | M1–M5 e2e (`hello`, `first-word-*`, `onset-cold`, `warming-model`, …); unchanged |
| §2.2 latched | `parliq-deliver` hold reducer fixtures; physical double-tap on the MBP (S8 checklist) |
| §2.3 append | not built (M2 continuation is reducer-only); in editor mode the editor is the dump (`editor-draft`) |
| §2.5 cancel and recover | `e2e cancel`, `e2e editor-recover` (Esc → `cancelled · ⌃⌥Z recover` → editor); `parliq-platform` HUD copy test |
| §2.6 kept as said | `e2e cleanup-fillers`, `studio-actions` |
| §2.7 draft | `e2e editor-draft` (secure field → editor, copy), `draft-secure-field` (no editor path stays), `parliq-deliver` `route` table (Unconfirmed never a draft) |
| §2.8 long dump | `e2e editor-draft` (editor mode take at the caret, Send), `e2e editor-picker` (the picker, Send to the picked app, a failed Send opens the picker), `e2e editor-preview` (the preview at the caret with the insertion's separator, never in the document), `parliq-ui` `editor::doc` tests (one undo step per take, S9 join, no selection replaced, autosave revisions); manual list below for typing, IME, VoiceOver, keys |
| §2.9 realtime | `e2e realtime-parity` (with the 600 ms final-text beat), `parliq-coreml` `realtime_parity` (preview reads never change the transcript) |
| §8 editor cost | `perf editor-open-close` (no editor vs hidden vs shown vs hidden again, eight cycles, the release-on-hide series) |
| §2.10–2.13 | Studio agents' scenarios (M4/M5) |

**Manual checklist (editor and realtime; mini-m4 over Screen Sharing or the MBP, the dev bundle; IME and VoiceOver are human-only):**
1. `⌃⌥E` with TextEdit in front: the editor appears bottom right without taking focus (TextEdit keeps the caret and typing goes there); the title reads `→ textedit`. `⌃⌥E` again hides it.
2. Hold ⌥R and speak twice: each take appears at the editor's caret; click into the editor and `⌘Z` removes the last take whole, `⇧⌘Z` brings it back. Typing between takes works; the next take joins with one space.
3. Select a word in the editor and dictate: the selection stays, the take lands after it.
4. `⌘⇧C` copies the whole draft (the footer flashes `copied`); `Esc` hides the editor and TextEdit is key again.
5. `⌘↩` in the editor: it hides, TextEdit comes forward and receives the draft once; the editor reopens empty next time. Quit TextEdit first and repeat: the draft stays, the footer says `couldn't send · kept` and the destination picker opens.
5a. Click the title `→ textedit ▾`: the running apps are listed; click another app (or ↑/↓, ↩): the title follows; `⌘↩` delivers there. Esc closes the list without a change.
6. `⌘⌫`: `discarded · ↶ undo (⌘Z)`; `⌘Z` within 5 s restores the text; after 5 s it's gone and ⌃⌥V no longer offers it.
7. Kill the agent (`pkill -9 -f "Parliq Dev"`) with text in the editor; relaunch, `⌃⌥E`: the text is back.
8. `⌃⌥R`, then dictate 10 s: the bubble grows and shows two lines of live text, stable in paper and the last word in ash; on release it shows the final (cleaned) text for about half a second, then shrinks back for the outcome line; the pasted text matches what the same take gives with `⌃⌥R` off. In editor mode the live text sits at the editor's caret.
9. **IME (human-only):** in the editor, switch to Japanese – Romaji and type `nihongo`, convert with Space, commit with Return: the preedit is underlined at the caret, the candidate window sits at the caret, and the committed text is one undo step. Repeat with the emoji picker (`⌃⌘Space`) and a dead key (`⌥E` then `e` → `é`). Dictating while a composition is open doesn't break it (the take lands after the commit).
10. **VoiceOver (human-only):** with VoiceOver on, `⌃⌥E`: VoiceOver can reach the "Parliq editor" dialog and its "Parliq draft" text area (VO-arrows read the text, the caret position is announced); a dictated take is read when VoiceOver's cursor is in the field; `Esc` returns VoiceOver to the previous app. The HUD isn't announced as focusable (click-through panel).
11. Belgian AZERTY: `⌃⌥Z` is the physical key at the ANSI Z position (labelled W on AZERTY), as `⌃⌥V` uses the physical V; check it doesn't swallow a typed character outside the 60 s window.

## Models: choose, add, re-run with (ADR-110, ADR-111, after M6b)

- **Settings › Model (§2.11)** opens with `IN USE` (the daily model's name and id), a `LANGUAGE` row of chips when the model takes a hint and offers more than one choice (`auto` first when it detects the language), and, for a model that doesn't stream, the note `transcribes after you release; long takes take longer`. Then `ADD`: a paste field for a Hugging Face link and `[↵ look up]`, which lists the repository at its commit (`org/repo @ 9dd46e0 · apache-2.0`) and one row per `.gguf` file (`whisper-tiny.en-Q8_0.gguf · 45 MB · q8_0 [↓ add]`); `FROM DISK`: a path field and `[+ add file]`. A non-Hugging Face link says `only Hugging Face links can be added (… isn't huggingface.co); for another source, download the .gguf and add it from disk`.
- **The model list** (`MODELS`) shows the model in use, then what is on disk (installed, paused, downloading) and the user's adds, then the rest of the catalogue, so an add or a download stays in view. Each row is named by the model's display name (`Whisper Tiny (English, Q8_0) · in use`, never the `custom-<16hex>` id); under it a muted line reads `id · family · languages · streams|batch · license · first published figure · how it was added`; clicking it opens every published figure with its source, the speed figure with its source, the card's pinned page, the batch note and what the model needs. Installed runnable models get `[● use]`; the daily row reads `· in use` and `in use · can't delete`; an installed model no daily engine runs says why (`no adapter for it in this build`, `labs only: ONNX Runtime runs in the bench worker`); GGUF models run in the daily worker (ADR-108) and get `[● use]` like the rest. `[use]` switches at the next take, never mid-take.
- **History (§2.12 step 5):** with two or more installed models a `RE-RUN WITH` row offers `model in use` and each other installed model by name; `R` re-runs with the chosen one (another model runs in a fresh worker), with the take's own language. The `META` line names the model as `model <name> (<id> <sha>…)`, or `model <id> <sha>…` once it's no longer listed.
- **Labs (§2.13 step 5):** `make active:` lists the bench's models by name: the daily one reads `<name> · in use`, a runnable one is a `● <name>` chip (the same `SelectDailyModel`), others say what they need.
- Not built: an agent-owned native file picker for `FROM DISK` (a typed path for now), per-model RAM-when-warm and speed class from our own measurements, and the GGUF engine itself (the transcribe.cpp branch).

## M4 leftovers (built after M6b)

- **Settings › Model (§2.11):** each catalogue row shows its state (`downloading 12% · 301 of 2515 MB · 41.3 MB/s`, `paused · 301 of 2515 MB`, `installed`, `not installed`) and the actions that apply: `[↓ get]`, `[‖ pause]` while downloading, `[↓ resume]` for a paused or interrupted download, `[✓ verify]` and `[⌫ delete]` for an installed model. Delete asks inline after the state (`installed · delete? frees 663 MB [⏎ delete] [esc cancel]`), then the notice reads `deleted <id> · 663 MB freed` and the row reads `not installed` in the same frame. State and controls share the row's control column after the name and size columns; when they don't fit they wrap inside that column, never under the name. The daily model reads `in use · can't delete` and has no delete; the agent refuses one anyway (ADR-098). Not built: the egg animation and the one-time ANE compile line (the Core ML compile runs at the first load, not at install).
- **Settings › Microphone live meter (§3.3.4):** a `LEVEL` row under the device picker, a 30-cell bar over −60…0 dBFS of the peak plus the peak in dB (`silence` below −60), with the note `the meter opens the mic only while settings is open · it never starts the warm window`. Studio holds a `StartMicTest` lease while the Settings tab is shown and stops it when another tab is chosen; quitting Studio ends it with the socket. Levels arrive at about 10 Hz and the row repaints only when one arrives. Onboarding's microphone row shows the same meter once the grant passes, until the checklist reaches "try it" or onboarding closes (ADR-103). Studio's scroll viewports fade an edge with content under it (24 pt), so a row the edge cuts fades out rather than losing glyph parts. Onboarding's checklist scrolls under a fixed footer (`something stuck?`, `[↵ finish later]`) and keeps the current step, or an open repair confirmation, in view.
- **Settings › Output per-app table, `[+ frontmost app]` (§3.3.4):** asks the agent for the app the user was in before Studio and adds its exact bundle ID as an As I type rule; the notice names it (`add TextEdit (com.apple.TextEdit): saved · revision N`), or says it already has a rule. With no app window behind Studio the agent answers `no app window behind Studio: click into the app, then back here`.
- **Stale-grant repair (§2.10, AC-17.3):** a grant the agent reads as possibly stale shows `this may be a permission from an older parliq build` and `[⚠ repair…]` (onboarding rows and Settings › Permissions); `[? fix stale grant]` in Settings and onboarding's `something stuck? → [? fix stale permissions]` offer `[repair…]` on every failing Microphone, Accessibility or Input Monitoring row too. The confirmation names the service and bundle (`repair accessibility for app.parliq.agent.dev: parliq removes its own accessibility entry (tccutil reset Accessibility app.parliq.agent.dev) and asks again. other apps keep theirs.`) and says what follows (`then allow parliq in the prompt, or switch it on in system settings › privacy & security. the row turns green by itself.`). After the repair the row's line reads `reset (tccutil reset …) · allow parliq in the prompt or in System Settings › Privacy & Security › Accessibility` until the grant passes. The status item's menu shows `⚠ permissions` while a probe sees a possibly stale grant. Active tap and posting have no reset of their own: their rows keep `[open settings]` (ADR-101).
- **Vocabulary USED (§3.3.3):** a right-aligned numeric column: how many takes with stored text the term changed in their latest version, by a cleanup patch (S5/S6, `Reason::Term`) or by the decoder's vocabulary shadows (a run of `VOCAB_BIASED` words spelling the name or typed form). It comes from History's derived rows (`history_search_rows.terms_text`, written with each transcript version), so the column is one small query (ADR-102).
- **Vocabulary `[import csv]` (§3.3.3):** opens a panel with a paste field (`paste rows: term, typed, sounds like (; between spellings), keep case · a header row may name the columns`). The preview updates as the text changes: a summary (`5 rows · 2 new · 0 add spellings · 2 already there · 1 error`; counts of one read `1 row`, `1 adds spellings`, `1 error`) and one line per row, `+` new, `~ adds …`, `= already there` / `= merged into line N`, `! line N: …`, with the gate lines under new spellings. `[⌘⏎ import N]` saves the edits as one rule revision; `[esc cancel]` closes. Every row gets the form's checks (a name, the gates, the candidate library compiled); a row that doesn't compile is dropped with its message; rows that collide block the import. Studio reads no file and doesn't read the clipboard itself (ADR-102).
