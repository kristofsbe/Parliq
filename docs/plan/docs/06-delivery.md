# 06 · Hotkey, prepared delivery and receipts

The agent owns one current capture gesture and an ordered queue of completed output attempts. Hold-to-talk submits one Take. A Dump can acquire later Takes under an explicit editor session or a verified continuation. The clipboard is a temporary transport. History preserves the payload and the evidence for what happened to it. [Architecture](02-architecture.md) · [Audio clocks](03-audio.md) · [Cleanup](07-cleanup-guards.md) · [UI](13-ui-design.md)

Timing, retry and memory values marked **initial** or **target** await validation on M1 Pro/macOS. The default route is ordinary focused-app paste. This doc specifies the macOS implementation behind the `HotkeySource`, `ClipboardTxn`, `PasteSender` and `TargetObserver` traits ([02](02-architecture.md#workspace-and-public-api)). The reducer, transaction and outcome rules are portable. [Ports (M7/M8)](#ports-m7m8) lists the Windows and Linux mechanisms.

## Hotkey state machine

Own the session head-insert `CGEventTapCreate`, `CFMachPortCreateRunLoopSource` and enable/disable lifecycle on a dedicated user-interactive `CFRunLoop` thread. Active mode uses `kCGEventTapOptionDefault`. A separately probed listen-only tap supports observation with distinct posting eligibility. The callback only reduces sided physical key state, copies scalar event fields including the original `CGEventGetTimestamp` and offers generation-stamped intents to bounded nonblocking queues. Carbon TIS, pasteboard and posting stay on main, which is the agent's Rune/winit loop. AX work stays on its worker. Main forwards workspace activation/invalidation and publishes an immutable shortcut-eligibility snapshot to the tap.

Use physical virtual key code, flags and tested sided bits. Reconcile with `CGEventSourceKeyState(kCGEventSourceStateCombinedSessionState, key)` after reinstall or uncertain edges. Ignore repeats for action admission and pair consumption across repeat/up. Preserve normal Option chords and ignore synthetic events tagged with `kCGEventSourceUserData = 0x5041_524C_4951_0001`. Keep a monotonic input ordinal and an activity/focus generation. Publish latest physical state and its ordinal before returning from the callback. Main drains the ordered controls through the watermark used to prepare the final grant and rechecks it immediately before the native post pair. Expected edges for the active gesture may advance that watermark only through the coordinator; conflicting edges, overflow or a newer incompatible generation revoke the grant. An OS focus race after the last check remains possible and is classified by the receipt.

```rust
pub struct InputIntent {
    pub ordinal: u64,
    pub gesture: Option<GestureId>,
    pub host_ns: u64,
    pub kind: InputKind,
}
pub enum InputKind {
    Down, Accepted, Release, Cancel, Chord, Invalidated, Shortcut(GlobalShortcut),
}
pub enum GlobalShortcut { PasteLast, ToggleEditor, ToggleRealtime, ShowHeld, RecoverCancelled }
```

| State / event | Transition and action |
| --- | --- |
| Idle + configured bare talk key down | Start Arming at physical timestamp, instantiate provisional Take, start mic/model, prepare target and show the HUD in its **arming** state. The HUD flips to **listening** only on 03's first-valid-sample notice for this gesture, which inside the warm window is the HUD's first frame. On toggle-default mode accept immediately into Latched. |
| Arming + elapsed 300 ms (**initial**), key still down and gesture still eligible | Accept into Held. If a clean up was delivered before the timer fired, compare physical down/up timestamps to make the same hold decision. |
| Arming + short up | Discard without delivery or History, except the existing accepted latch flow. If the HUD had already shown `listening`, it shows `too short · discarded` so the discard is visible (the first-word promise covers accepted gestures only). An abandoned press never starts the warm window and cancels any model warm-up it began. Save a short-lived clean-tap candidate and return Idle. |
| Idle + second bare press starts within 350 ms of the first press (**initial**), first tap fully released, no intervening chord/input | Start a fresh accepted Latched Take at the second press. The entry press's release never stops the latch. Clear the candidate on timeout, new unrelated input, focus change, lock or tap failure. |
| Arming/Held + unrelated chord or second modifier | Preserve chord and normal event delivery. If Arming, discard and wait for talk key up. If Held, preserve accepted audio, invalidate auto-paste and close as interrupted draft at the chord timestamp. |
| Held + talk key up | Enter Closing with the physical release time. The audio owner computes the ReleaseFence. |
| Latched + next bare standalone talk tap | Use first down of stop tap as release time after the up confirms no chord. If online audio has overshot, the exact-fence replay path applies. A non-bare sequence does not stop a latch. At **initial** 15 min auto-stop, issue a synthetic release timestamp from the same monotonic clock and display warning **initial** 30 s earlier. |
| Arming, Held, Latched or Closing + Esc | Reserve the key event for cancel with both key-down and matching key-up withheld when using the active tap. In listen-only mode Esc can also reach the destination. Expose this mode and offer HUD cancel. Discard if Arming, otherwise mark accepted Take canceled and seal its useful prefix. Cancellation is effective until dispatch eligibility is consumed. |
| Closing + new talk key down | Admit fresh Arming/Latched Take without waiting for pipeline, and bound old tail by this press. Old release/cancel events stay generation-scoped. |
| Tap disabled/invalid, secure input loss, lock/sleep, input owner change | Interrupt and close at last reliable edge or audio prefix, with no auto-paste. Re-enable once on `kCGEventTapDisabledByTimeout`, and re-probe/rebuild on user-input disable, invalidation or permission loss. The tap thread also checks `CGEventTapIsEnabled` every 2 s and treats a tap found disabled without any event like a timeout disable (Hex 7737701: a tap can be disabled silently, which left the talk key dead until restart). Require reconciled key-up before rearming. |

Lone Right Option is the macOS default and configurable. Windows and Linux default to lone Right Ctrl ([Ports](#ports-m7m8)). Conflicts with shortcuts, Option-based typing (Right ⌥ types `{ } [ ] | \` on Belgian AZERTY) and keyboards with incomplete sided state are tested in onboarding, and the conflict test offers another key when a conflict shows up. A chord-abandoned press is cheap by rule: no warm window, warm-up cancelled. Allow a configurable spare key or chord. A configured key has explicit consume/pass-through behavior: the default bare modifier passes through. Additional shortcuts require exact match and have owned down/up pairs only when the active tap can consume them. For v1 ship hold and default-on-request toggle with double-tap-to-latch in hold mode. [Hex sided/disabled tap handling](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/src/suppression/tap.rs#L336) · [Inlay sided modifier and debounce](https://github.com/davis7dotsh/inlay/blob/738312067838b723ae89dfcceca4528ba7406e76/Sources/Inlay/System/HotkeyMonitor.swift#L254)

| Exact shortcut | Admission in active tap |
| --- | --- |
| ⌃⌥V | Consume only when Paste Last has an eligible payload and an explicit action can be admitted. |
| ⌃⌥E | Consume to toggle editor mode when the local command can be admitted. |
| ⌃⌥R | Consume to toggle the display subscription when the local command can be admitted. |
| ⌃⌥H | Consume for the last held-edit popover within 10 min and while its source remains available. |
| ⌃⌥Z | Consume for the most recent recoverable cancelled Take within 60 s. The explicit menu/History action can recover while retained. |

Pass unmatched or ineligible shortcuts through. In active mode pair any consumed key-down with its corresponding key-up, even if eligibility changes between them. In listen-only mode all five shortcuts and Esc pass through to the foreground app. Onboarding and diagnostics expose that behavior. Recheck the command at execution once it leaves the tap.

There is no in-take phrase-drop shortcut (steno removed in R2). Esc cancels the whole Take, and spoken self-repairs stay a cleanup rule ([07](07-cleanup-guards.md)).

## Plan preparation, context and validation

```rust
// Portable plan (parliq-deliver). Native handles stay in tables owned by the platform crate.
// IDs are process-local. Nothing here assumes macOS posting.
pub struct DeliveryPlan {
    pub gesture: GestureId,
    pub take: Option<TakeId>, // explicit draft/clipboard UI may have no capture
    pub output_seq: u64,
    pub plan_generation: u64,
    pub target: TargetIdentity,
    pub activity_revision: u64,
    pub validated_input_ordinal: u64,
    pub route: PasteRoute,
    pub op: PreparedOpId,                   // opaque; the platform PasteSender owns its contents
    pub clipboard: Option<ClipboardBaseline>, // None for clipboard-free routes (InputMethod)
    pub caret: Option<CaretContext>,
    pub deadline_host_ns: u64,
}
pub struct TargetIdentity {
    pub app_id: Option<String>,             // bundle ID, process image path or Wayland app_id
    pub destination: DestinationIdentity,   // platform-specific; revalidated before any side effect
    pub front_app_generation: u64,
    pub evidence: TargetEvidence,           // what this platform can prove about the target
}
pub enum DestinationIdentity {
    Process { pid: i32, launch_identity: ProcessLaunchIdentity }, // macOS, Windows, X11
    WaylandTextInput { toplevel: Option<ToplevelId>, text_input_serial: u32 }, // no PID on Wayland
}
pub enum TargetEvidence {
    MacAx { focus: Option<AxFocusId> },
    WinUia { hwnd: u64, element: Option<UiaElementId>, elevated: bool },
    WaylandToplevel { toplevel: Option<ToplevelId>, text_input_active: bool },
    X11Window { window: u32 },
    AppOnly,                                // identity without field-level evidence
}
pub struct ClipboardBaseline { pub id: ClipboardBaselineId, pub ownership: ClipboardOwnership }
pub enum ClipboardOwnership {
    MacChangeCount(i64),
    WinSequence(u32),                       // 0 = unavailable: never restore
    WaylandDataControl { serial: u64 },
    X11Selection { timestamp: u32 },
    Unavailable,                            // restore is skipped and History says so
}
// Serialized into delivery_attempts.route (02b); extensible by migration.
#[serde(rename_all = "snake_case")]
pub enum PasteRoute {
    ToPid, Hid, SendInput, VirtualKeyboard, InputMethod, Portal,
    #[serde(rename = "xtest")] XTest, // snake_case alone would give "x_test"
}
pub enum DeliveryOutcome { Inserted, Unconfirmed, Failed, Draft }
pub struct CaretContext {
    pub selected_utf16: std::ops::Range<u64>,
    pub before: String,
    pub after: String,
    pub single_line: bool,
}
pub struct DeliveryReceipt {
    pub attempt: DeliveryAttemptId,
    pub outcome: DeliveryOutcome,
    pub evidence: DeliveryEvidence,
    pub clipboard: ClipboardDisposition,
}
pub enum DeliveryEvidence {
    ExactText, CaretAndSelection, DispatchOnly, ObservedMismatch, CrashUncertain, NotDispatched,
}
pub enum ClipboardDisposition { Unchanged, Restored, Superseded, RestoreFailed }
```

The plan handles are opaque process-local keys. The portable reducer only compares generations, revisions and evidence variants. It never interprets `PreparedOpId`. On macOS, `PreparedOpId` names a `parliq-macos` record holding the layout generation, layout source ID, Command-layer `paste_keycode` and the owned CGEvent source with its Command-V down/up templates. On Windows it names the prepared `SendInput` array, and on Wayland the virtual-keyboard keymap and keycodes or the input-method commit string. `ClipboardBaselineId` names a snapshot and its ownership token. The route actually used is persisted in `delivery_attempts.route`. `AxFocusId` is a generation-bound AX-worker identity with its owning PID. `ProcessLaunchIdentity` includes the process start identity so PID reuse fails revalidation. On Wayland a text-input context has no PID, so `DestinationIdentity::WaylandTextInput` carries the toplevel and the text-input serial instead. If revalidation of either variant fails, the outcome is **Draft**. Explicit Send/Paste Last allocate synthetic gesture/sequence identities in the same coordinator order.

1. On physical press freeze the target from `NSWorkspace.sharedWorkspace.frontmostApplication` (PID, bundle identifier and process/launch identity). Cache front-app generation, user activity, input-source ID and layout generation. UI toggles from the nonactivating HUD preserve this target. Track `kAXFocusedUIElementChangedNotification` via `AXObserverCreate` and `AXObserverAddNotification` when supported. Store native handles only on the relevant owner.
2. On the AX worker use `AXUIElementCreateApplication`, `AXUIElementCopyAttributeValue` for `kAXFocusedUIElementAttribute`, role/subrole, selection, suitable edit/write flags and protected state. Read `kAXSelectedTextRangeAttribute` via `AXValueGetValue(kAXValueCFRangeType)`. For context use `AXUIElementCopyParameterizedAttributeValue(kAXStringForRangeParameterizedAttribute)` for a bounded UTF-16 span around the selection. Get enough code units to derive the preceding two and following one characters without splitting surrogate pairs. Read a bounded extra prefix to find the preceding context before an opener. Missing, invalid, protected or expensive context becomes absent. Avoid whole-tree walks and full rich documents. `AXUIElementSetMessagingTimeout` applies to the worker's AX handles with an **initial** 40 ms per-call bound and a bounded overall preparation budget. Ignore late or stale results.
3. In parallel prepare keyboard layout and clipboard baseline. Use `TISCopyCurrentKeyboardLayoutInputSource`, `kTISPropertyUnicodeKeyLayoutData`, `UCKeyTranslate` with Command layer and no dead keys, and `LMGetKbdType`. Key codes come from the active layout's Command-v translation. For input methods without layout data, use a tested current ASCII-capable Command mapping or return unsupported. Observe `kTISNotifySelectedKeyboardInputSourceChanged`, rebuild any stale mapping or draft if unavailable, and precreate the two `CGEventCreateKeyboardEvent` templates and source. Apply `kCGEventFlagMaskCommand`, tag event source user data, and prefer down/up via `CGEventPostToPid` to the verified process. Select `Hid` via `CGEventPost(kCGHIDEventTap, …)` only for a target bundle/layout combination qualified by the native fixture table ([Route fixture table (S10)](#route-fixture-table-s10)), with the target still foreground. Record bundle, route and layout in the test results and receipt. A route change is a pre-post decision. Never try the other route after either call may have started. Check physical modifier state before dispatch, with at most an **initial** 60 ms event-driven grace for the owned talk key or other held modifiers to clear, then draft on conflict.
4. Clean from a generation-matched caret context. The editor supplies its own text/selection for editor insert. An append context can supply the verified preceding text if still current. Without a safe context treat the passage as standalone, using no guessed spaces or mid-sentence case. Invalidate the plan on observed physical typing/click, app or element focus change, target termination, lock, input-source change (refresh route), or clipboard change (refresh snapshot). Confirm process and frontmost state immediately before side effects. For an AX-readable plan, refresh selection and focus after relevant invalidation and near dispatch on the AX worker, comparing with the prepared target and context. A detected focus/caret mutation forces draft. If only context became unavailable, wait for the bounded worker result and either produce standalone text with independently valid identity or draft when field identity is now uncertain. AX-opaque targets can use app-level identity and activity evidence when posting is permitted, with neither caret text nor a claim of confirmed insertion. Programmatic focus can change between the last check and dispatch; match the target again for verification.
5. When protected subrole (`kAXSecureTextFieldSubrole`), `IsSecureEventInputEnabled()`, lock or unverified process identity makes dispatch ineligible, keep a draft. Do not inspect secure field contents. If focus really moved, keep draft without activating the old app. Activation is reserved for the editor's explicit Send to Destination. A material change after a grant was issued retires that grant before posting. Preparation can return an updated plan within the deadline and ordering rules. Only the main owner can consume it, once, against the exact payload, plan generation and expiry.

The Command-layer mapping adapts Hex, and bounded preparation/field checks adapt Inlay. [Hex keyboard translation](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/src/keyboard.rs#L94) · [Hex keyboard layout fixtures](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/tests/keyboard_layout.rs#L126) · [Inlay insertion preparation](https://github.com/davis7dotsh/inlay/blob/738312067838b723ae89dfcceca4528ba7406e76/Sources/Inlay/System/InsertionPreparation.swift#L55) · [Inlay AX checks](https://github.com/davis7dotsh/inlay/blob/738312067838b723ae89dfcceca4528ba7406e76/Sources/Inlay/System/TextInserter.swift#L239)

## Clipboard transaction

One clipboard owner serializes leases, including those made by Paste Last. Staging, posting, the ownership check and restore run on main, and none of them reads a foreign provider. **Snapshot reads run on the clipboard snapshot worker, off the UI-critical turn** (02), because a lazy provider can block a read indefinitely. Each read carries a hard deadline: **initial** 150 ms per attempt, and none after the release deadline. A read that misses it is abandoned by generation. A stuck worker thread is detached, never joined from main, and counted: **at most 1 abandoned (stalled) read may be outstanding** (initial cap). While the cap is reached, no new reader thread is spawned and every take that needs a baseline ends as **Draft**, until the stalled read returns or the provider changes. If no safe snapshot exists when the take is ready, the outcome is **Draft**. Access `NSPasteboard.general` only through this owner. Use native item/flavor APIs. The snapshot records item order, type order, and exact copied data. Empty clipboard is represented explicitly. File URLs and text retain all original advertised representations. Skip only system-synthesized duplicate flavors when identified by native flavor metadata, and unfulfilled file promises (`kPasteboardFlavorPromised` on the `promised-file-*` / `NSFilePromiseItemMetaData` flavors): reading one makes the source app write the file, and a restored copy can't be fulfilled (Hex e45e2a3). An item left with no flavor is dropped. Prepare while speaking with a size cap (**initial** 32 MiB total). Compare `changeCount` before and after snapshot. If data is unavailable, promised/lazy and cannot be safely materialized, oversized or count-racy, classify it as unsnapshotable and preserve the old board. Use `PasteboardGetItemFlavorFlags` for promised/synthesized detection if needed. Limit materialization to viable data and profile delayed providers on target macOS. The API gives no hard per-read deadline, which is why the deadline is enforced by abandoning the read on the snapshot worker. **The baseline follows the board while the take is live** (ADR-092). The press starts the first read. While the take is held, its owner checks `changeCount` every **initial** 250 ms (≈0.5 µs per check on mini-m4) and starts a new read whenever the board moved since the newest snapshot. At release it checks once more, and if the board moved since the newest snapshot it starts one catch-up read with an **initial** 10 ms deadline. An eager board reads in ~0.2 ms for typical text and ≤ 6 ms at 30 MiB on mini-m4, so only a lazy or promised provider misses that deadline. The newest safe snapshot is the baseline, so a copy made during the hold (the user, Universal Clipboard, a clipboard manager) is what the restore puts back, and the take is still delivered. A board that changed and could not be read (unsnapshotable, missed deadline, or 3 failed reads of the same generation) means **no baseline → Draft**. While a stalled read is outstanding, the outcome is **Draft (saturated)**. Main still compares the baseline's generation with the board immediately before staging. A change after the release check is the real clobber race and stays a Draft (`clipboard_changed`), and a change after staging makes the restore yield. Main never snapshots.

```text
BaselineReady → SlotConsumed → Stage → Posted → Observe → RestoreOrYield → Receipt
                    │               └→ stage fault → RestoreOrYield → Failed
                    └→ validation fault → Draft
```

- Immediately before staging verify original count and target eligibility, then atomically consume the process-local attempt grant. Just before the down/up pair perform the final target, input and lease checks. The main owner marks a possible post before calling the first void posting API, so a failure between down and up cannot reopen the slot. The store receives the exact payload and transition asynchronously. Record monotonic times for slot consumption, native calls, observation and restoration. Construct one `NSPasteboardItem` with UTF-8 text (`NSPasteboardTypeString`), `org.nspasteboard.TransientType`, `org.nspasteboard.AutoGeneratedType`, and a Parliq-private marker containing the attempt nonce. Call `clearContents` and keep its returned revision. Check that revision before a single `writeObjects:` for the staged item. If ownership was lost after the clear, yield immediately. Record the final `changeCount` and confirm the marker matches before posting. The clear plus publish pair is one logical staged selection and has no atomic compare-and-swap in public macOS API. A stage failure may leave a proven owned empty board. Restore only when the clear's revision and empty state still match. Otherwise yield.
- Post once. A successful function return from the void CoreGraphics API is evidence of dispatch, never target acknowledgment. Use a single coalesced main-run-loop timer for restoration. Restore after reliable consumption evidence or an **initial** 500 ms lease floor for unobservable targets (tune with Electron/browser fixtures). The next delivery may prepare meanwhile, but cannot overwrite staged bytes before consumption/expiry. The capture/audio path is unaffected.
- At restore compare current `changeCount` and ownership marker (or the recorded owned-empty state for a failed stage). Restore the original items with clear plus a single bulk `writeObjects:`, rechecking the revision returned by the clear before writing. For an originally empty board, clear alone completes restoration. New external changes take precedence. A writer can still race the final count check and native write. Record generation and test the narrow window. A restore failure after dispatch is a separate clipboard status and does not trigger a second paste.
- Keep the prior clipboard snapshot in memory only. A process crash between stage and restore can leave transient text on the clipboard. Recovery preserves possible-post evidence and any known payload. The old board was process-local. Normal Quit waits for a bounded restore or yields if ownership has changed. As built (M1, ADR-050), Quit drains first. A take still held is interrupted and kept as a draft, and one already finalizing is delivered. Then the spool seals, the store flushes and closes, and a main-queue timer terminates at 2 s whatever is left. See the asynchronous receipt and recovery contract. [Data and IPC](02b-data-ipc.md#recovery-and-retention)

Adapt the Hex marker/change-count flow and Inlay's bounded flavor snapshot. [Hex staged paste and guarded restore](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/src/paste/macos.rs#L342) · [Hex restoration generation](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/src/paste/clipboard_restore.rs#L1) · [Inlay pasteboard snapshot](https://github.com/davis7dotsh/inlay/blob/738312067838b723ae89dfcceca4528ba7406e76/Sources/Inlay/System/TextInserter.swift#L689)

## Verification and outcome

With same-element AX and a pre-dispatch selection `[start, end)`, expected post-paste caret is `start + payload.encode_utf16().count()` with collapsed selection. If readable and bounded, compare the entire inserted range with the exact payload, and confirm nearby anchors to distinguish existing identical text or a moved field. A reliable caret/selection transition without a readable payload is weaker evidence. Poll only within an **initial** 700 ms observation deadline, with small bounded rechecks, after dispatch and without blocking the next audio gesture. A deadline measuring post-dispatch evidence is separate from time to first observed target text. Record evidence strength and only count exact text as proof of content in performance acceptance. [Inlay verification](https://github.com/davis7dotsh/inlay/blob/738312067838b723ae89dfcceca4528ba7406e76/Sources/Inlay/System/TextInserter.swift#L483)

| Observable result | Outcome and next action |
| --- | --- |
| Same field and exact text/range, or a reliable matching transition with unchanged local identity | `Inserted` with `ExactText` or `CaretAndSelection`. Show “pasted.” Only populate continuation when a stable caret anchor and intervening activity checks are available. |
| Post dispatched, AX absent, timeout, activity invalidated proof or content differs after post | `Unconfirmed`, including `ObservedMismatch` where applicable. Keep payload and facts in History. Show “sent” for `DispatchOnly` and “sent · couldn't verify” for `ObservedMismatch`. Those states grant no continuation, automatic draft or automatic retry. |
| Restart finds an unfinished accepted attempt whose post state cannot be proved | `Unconfirmed` with `CrashUncertain`. Keep any available payload/audio for History review and label it “sent · couldn't verify.” Earlier durable evidence can establish a known no-post case. Startup recovery saves the re-transcribed text as a new draft; the take stays `Unconfirmed`, and Paste Last flags the draft as possibly duplicate. The menu bar offers it (`⌁ Paste recovered take ⌃⌥V`, ADR-050). |
| Known pre-post staging or dispatch-precondition failure | Record a `Failed` attempt with `NotDispatched` and recover to a `Draft` when text is available. Link the failed attempt to its draft and show “kept as draft” when text is retained. |
| Editor requested, interrupted/recovered take, invalid target, output deadline elapsed | `Draft`, with reason. Show “kept as draft” once the text is retained. No synthetic post. If the editor cannot open, keep the durable draft in History and show a recoverable error. |
| Silence/no usable text | Show the empty result and disposition without acquiring a clipboard lease. Retain audio by policy. |

## Route fixture table (S10)

Qualified by `cargo xtask s10` on mini-m4 (macOS 27.2.1, U.S. layout, Parliq Dev from LaunchServices; `results/s10/`, summarized in [`bench/spikes/s10-s11.json`](../../../bench/spikes/s10-s11.json)). Each row pasted five payloads per route: ASCII, accents with combining marks, emoji with surrogate pairs, ZWJ and a flag, four lines with a tab, and a 2,023-byte paragraph. The landing was checked by a readback independent of the deliverer: the focused AX value (TextEdit, Notes), raw tty bytes (Terminal, Ghostty), the page's own value hash reported in its title (Safari, Chrome) or the auto-saved file (VS Code). The sentinel clipboard came back identical after every attempt, and each attempt posted exactly once.

| Target (bundle) | Route | Landed as sent (ToPid / Hid) | Field normalization | Outcome · evidence |
| --- | --- | --- | --- | --- |
| TextEdit (`com.apple.TextEdit`) | `ToPid` | 5/5 / 5/5 | none | Inserted · ExactText |
| Notes (`com.apple.Notes`) | `ToPid` | 5/5 / 5/5 | none | Inserted · ExactText |
| Terminal (`com.apple.Terminal`) | `ToPid` | 5/5 / 5/5 | LF → CR inside bracketed paste | Unconfirmed · ObservedMismatch |
| Ghostty (`com.mitchellh.ghostty`) | `ToPid` | 5/5 / 5/5 | none (bracketed paste) | Unconfirmed · ObservedMismatch |
| Safari `<textarea>`, `<input>`, `contenteditable` (`com.apple.Safari`) | `ToPid` | 5/5 / 5/5 each | NFC composition; `<input>` LF → space | Inserted · ExactText, except the NFC and `<input>` multi-line payloads: Unconfirmed · ObservedMismatch |
| Chrome `<textarea>`, `<input>`, `contenteditable` (`com.google.Chrome`) | `ToPid` | 5/5 / 5/5 each | `<input>` LF → space | Unconfirmed · DispatchOnly (web AX off) |
| Visual Studio Code (`com.microsoft.VSCode`) | `ToPid` | 5/5 / 5/5 | none | Unconfirmed · DispatchOnly (Electron AX off) |

- **Route decision:** `ToPid` everywhere. `Hid` landed in every target too, but no target needs it, so the qualified `Hid` list (`parliq_macos::deliver::route`) is empty and the first-row fallback (a per-bundle route table) stays unused.
- **Layouts:** Belgian AZERTY, Dvorak–QWERTY⌘ and Dvorak, both routes, into TextEdit: exact text. The Command-layer key code is 9 for the first two and 47 for Dvorak. The original input source and enabled set were restored.
- **HID modifier state:** an HID ⌘V must post Command down and up around the V pair. A bare ⌘-flagged pair leaves Command held in the HID system state, so the next take's modifier check drafts and later chords carry ⌘ (fixed; ADR-048).
- **Held modifier:** a synthetic HID Shift is visible to the pre-post check. That take ended as Draft (`modifiers_held`) with nothing posted.
- **Stalled provider (acceptance test 6):** a provider that never answers. The first press drafted with `no_baseline` in 155 ms; the next four drafted with `baseline_saturated` in 26 ms each. One abandoned reader at most, nothing posted, the AX worker kept answering, and the stuck read returned when the provider died. The next take was Inserted · ExactText.
- **Not run here:** Slack and T3 Code (not installed on mini-m4), physical modifiers and real key timing (MBP sessions).

## Continue, revise and re-deliver

- After a reliably confirmed insertion, keep DumpId, target identity, caret, input/activity revision, preceding insertion and an **initial** 10 s continuation deadline. New press can append a Take to that Dump if identity and anchor are still current and no intervening user input invalidated context. Only send the new cleaned insertion. If proof fails before dispatch, save a standalone result or draft as appropriate. D7 serial output and synthetic event tags keep Parliq's own posting from resetting the continuation. New app-generated edits, clicks and focus changes invalidate it when observed. [Hex continuation](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/src/continuation.rs#L1) · [Inlay caret rebase](https://github.com/davis7dotsh/inlay/blob/738312067838b723ae89dfcceca4528ba7406e76/Sources/Inlay/System/ConfirmedInsertionRebases.swift#L1)
- The HUD editor toggle switches output destination for the current uncommitted Take, and persists as the default for later Takes. Once dispatch eligibility is consumed it changes only the next Take. Realtime toggle updates UI subscription only. The editor uses the Rune `TextArea` selection/range plus its document revision. Insert one undoable Take into the current editor caret with fresh S9 context. Render preview in a separate view/overlay outside the native document, undo and autosave model. Recompute caret context using the current document and selection revisions. Autosave after each inserted Take and within 2 s of the last edit. A fallback panel appears without stealing focus. User intent may make it key for editing. [Revision contract](02b-data-ipc.md#transcript-and-draft-revisions)
- Editor Send (`⌘↩`) is explicit: retain/save exact editor text, hide the editor if needed, revalidate saved destination and use cooperative activation (on macOS `NSApp.yieldActivationToApplication:` followed by `NSRunningApplication.activateWithOptions:` with empty options, scheduled on the Rune loop). Verify actual frontmost app and field before preparing and posting. The deprecated ignoring-other-apps flag is excluded. Wait at most **initial** 500 ms for verified foreground activation. A changed document/field or failed activation keeps the draft and prompts for explicit destination selection. Every Send attempt records the selected editor revision and actual evidence. Release the lease independently of the draft UI.
- Paste Last (`⌃⌥V` or menu) picks the latest eligible final payload: explicitly kept/editor-saved final text when applicable, else the latest completed clean payload, including a failed eligible draft. Exclude silent, canceled and unfinished Takes unless explicitly recovered and saved. Capture a fresh destination and use the same single-shot transaction with a new attempt ID. Preserve the saved bytes. A Studio History action requests an explicit agent destination action or opens an independently user-requested draft. For selected Unconfirmed text, show that posting again may duplicate existing text. Offer no automatic paste or automatic editor opening when the original status is uncertain. [Hex Paste Last](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/src/dictation/paste_last.rs#L1)

### Worked trace · six seconds into Ghostty

Illustrative: the snapshot worker snapshots the original clipboard and the keyboard owner resolves the Command-V event pair during the hold. After the +4 ms quiet fence, final ASR and cleanup are ready at +35 ms. Main tests the last activity watermark, lease count and foreground and posts at +43 ms. The instrumented Ghostty fixture records exact bytes at +53 ms. In an ordinary AX-opaque field the receipt instead records dispatch only and the HUD says “sent.” The clipboard then restores on its lease floor if the count and marker still match. [Coordinator trace](02-architecture.md#worked-trace--six-seconds-into-ghostty)

## Ports (M7/M8)

Windows (M7) and Linux (M8) implement the same traits. The reducer, ordered output, clipboard-transaction rules and the outcomes `Inserted`/`Unconfirmed`/`Failed`/`Draft` don't change. Only the mechanisms and the evidence available to them do. Weaker verification means more `Unconfirmed`. `Unconfirmed` still never becomes a draft. [R2 brief](../_brief/02-revision-r2.md) · [Platform and build](08-platform-build.md)

| Concern | Windows (M7) | Linux, Wayland (M8; Hyprland/wlroots first) | Linux, X11 |
| --- | --- | --- | --- |
| Talk key default | Lone Right Ctrl | Lone Right Ctrl | Lone Right Ctrl |
| Hotkey source | `WH_KEYBOARD_LL` on a dedicated thread with its own message loop; the hook callback does constant-time bookkeeping only. No permission needed. UIPI hides keys typed into elevated windows. | GlobalShortcuts portal with press and release where the desktop offers it. Otherwise a compositor bind: Hyprland `bind` + `bindr` running `parliq ctl down` / `parliq ctl up` over the agent socket, with the CLI's own monotonic timestamp. evdev with the `input` group is an opt-in fallback that shows a privacy note, because it reads every key. | XInput2 raw key events |
| Clipboard transaction | Win32 clipboard. `GetClipboardSequenceNumber` is the `changeCount` analogue for restore-if-unchanged. | `wlr-data-control` / `ext-data-control` where offered. Otherwise restore is best-effort and History says so. | X11 CLIPBOARD selection ownership |
| Paste route | `SendInput` Ctrl+V, tagged through `dwExtraInfo` so the hook ignores its own events | Virtual-keyboard protocol Ctrl+V (wlroots). `zwp_input_method_v2` commit as a clipboard-free alternative on wlroots for single-line text. RemoteDesktop portal on KDE/GNOME. | XTest Ctrl+V |
| Target identity and verify | Foreground HWND, PID and process image. UI Automation `TextPattern`/`ValuePattern` read-back where exposed. | Toplevel identity from the compositor where available (Hyprland IPC). AT-SPI read-back is rarely available, so `Unconfirmed` is the common outcome. | `_NET_ACTIVE_WINDOW` plus AT-SPI where available |
| Secure fields | UIA `IsPassword` produces a draft | Not detectable in general. Draft only on explicit signals. | Not detectable in general |
| Elevated or privileged target | UIPI blocks `SendInput` into a higher-integrity window, and hook visibility doesn't qualify posting. `TargetEvidence::WinUia { elevated: true }` produces **Draft** plus the message "admin window · kept as draft · ⌃⌥V". Never attempt the post. | Compositor policy. A refused virtual-keyboard or portal grant produces Draft. | n/a |
| Terminal targets | Ctrl+V is correct in Windows Terminal; qualify per app. | Terminals need Ctrl+Shift+V. A per-`app_id` terminal chord table is qualified by fixture, and an unknown terminal produces Draft/Copy rather than a guessed chord. | Same per-app chord table |

**Windows clipboard rules.** `OpenClipboard` fails while another process holds the clipboard open. Retry with bounded backoff within the deadline, then Draft. Never stage blind. Compare the sequence number and replace contents **only while Parliq holds its own successful `OpenClipboard`**, never while another process has it open. A `GetClipboardSequenceNumber` of 0 or an unavailable value maps to `ClipboardOwnership::Unavailable`: the paste may proceed, restore is skipped, and History says so. WASAPI capture belongs to 03 and isn't a delivery concern.

### Linux control edges (M8)

When the talk key reaches Parliq through a compositor bind or a portal, rather than an in-process hook, the edges are an explicit protocol:
- **Typed and authenticated.** `parliq ctl down|up` sends a typed `ControlEdge { epoch: InstanceId, kind: Down|Up, seq: u64, cli_monotonic_ns: u64, source: Bind|Portal|Harness }` (wire format in 02b, Studio IPC; `Harness` only in `dev-harness` dev bundles, where the same protocol drives `cargo xtask e2e` on macOS from M1 ([08](08-platform-build.md#end-to-end-harness-cargo-xtask-e2e)); harness edges never count as physical key timing) over the `IpcTransport` (Unix socket plus `SO_PEERCRED`, same UID only).
- **Producer-ordered paired edges (R2c).** This is the one counter spec; 08 links here.
  - Every edge carries the agent's **instance epoch** (the `instance_id` from `Welcome`), so an edge from before an agent restart is rejected.
  - The CLI stamps `cli_monotonic_ns` (`CLOCK_MONOTONIC`) at process start, *before* it takes any lock, and then takes `seq` from one per-user counter file under `flock`.
  - The agent pairs a `Down` with the next `Up` of the same epoch. A pair is accepted only if `seq` order and `cli_monotonic_ns` order agree. A delayed `Down` process that wins the lock after its `Up` makes the two orders disagree, so the pair is **ambiguous** and cancelled: no take, or a Draft if audio was already captured.
  - Portal edges are produced in-process on the agent's own D-Bus connection, so they're already ordered. Their timestamps have an undefined base and are only a hint; the agent's arrival stamp anchors the fence with an `estimated` flag.
  - Clock provenance (CLI stamp, arrival stamp, source) is kept in `trace_json`. Bind edges use the CLI stamp for the fence.
- **Lost release.** If no `Up` arrives within **initial** 60 s of a `Down`, the take closes as a latched cancel and its audio becomes a Draft. A duplicate or stale edge is ignored by `seq`.
- **Reconnect.** A CLI that can't connect retries once within 50 ms and then exits non-zero. An agent restart invalidates the old `seq` epoch, and stale edges are rejected.
- **Route preference (one order, shared with 08).** The GlobalShortcuts portal comes first **where it grants the talk key with both `Activated` and `Deactivated`**, because its edges arrive in-process and ordered. Otherwise use a compositor bind (`bind` + `bindr` → `parliq ctl down|up`). The portal may not grant a bare Right Ctrl and doesn't report the unrelated keys needed to cancel a chord. When neither route can bind the talk key, onboarding offers a tested non-modifier key (for example F13 or Pause). evdev stays opt-in.
- **Portal grants.** Binding a portal shortcut shows the desktop's own approval dialog once. The user can revoke or rebind it in the desktop's settings. Parliq reads the bound trigger back from the portal and shows it, plus "not granted", in Settings and onboarding. On Hyprland the portal's shortcuts are themselves bound in `hyprland.conf` with `global` dispatches `[unverified]`.
- **Per-route paste grading.** Each route is qualified separately in P2 and recorded in the receipt:
  - virtual keyboard: needs the protocol plus a matching keymap;
  - input method: needs an activated text-input context, and is unavailable when another IME (fcitx, ibus) owns the seat;
  - RemoteDesktop portal: may prompt, needs a keyboard grant, and clipboard access is a separate capability;
  - XTest.
  If ownership or destination safety can't be established, the outcome is **Draft**, with an explicit Copy action.
- **HUD chips.** The Rune overlay sets a hit region covering only the toggle chips. An empty input region would make them unusable, and everything outside the chips stays click-through.

Port acceptance reuses acceptance tests 1–6 below, with fixtures on desk-1 (Windows: KVM VM for functional runs, dual-boot drive for timings) and Omarchy desk-1 (Hyprland). It adds:
- the clipboard held open by another process, sequence number 0, and an elevated target (Draft, no post);
- a Wayland text-input target whose serial changed before dispatch (Draft);
- out-of-order and duplicate `ControlEdge`s, a delayed `Down` process that takes the counter after its `Up` (ambiguous, cancelled), a lost `Up`, an agent restart mid-take (stale epoch rejected);
- each Linux paste route with and without its capability;
- terminal chord qualification;
- HUD chip clicks through the hit region.

## Acceptance tests

1. Pure reducer tests cover early tap, timer/event ordering, exact hold boundary, sided modifiers, repeats, normal Option chords, latch entry release, stop tap vs chord, maximum duration, a lone Right Shift tap that is ignored and passes through, Esc during every state and overlap of second press with first tail. Tap invalidation and screen lock restart only after physical key-up. A stale first-valid-sample notice never flips a newer gesture's HUD to listening.
2. Validate Belgian AZERTY, US and Dvorak–QWERTY Command plus a layout switch during capture and an input method without Unicode layout data. Assert ordinary Option chords reach apps and Parliq's tagged events cannot recurse.
3. Run both ToPid and HID route fixtures, choosing supported combinations by measured evidence. Paste into a native text view, a selection inside multiline text, Safari or Chromium and an Electron field. Include surrogate pairs, combining marks, existing identical text, unavailable AX, protected field, app PID reuse, target quit and same-app focus/caret change. Only a same-field observation may confirm. A delayed read cannot cause a duplicate insertion.
4. Snapshot and restore an empty board and multiple items with text, RTF, binary data and file URLs. Cover unreadable/promised/oversize content, count changes before stage, external copy after post, a failing write and two rapid ordered attempts. Verify markers and exact restored bytes. Kill before staging, after stage, while posting and before outcome persistence. Recovery exercises known pre-post and possible-post states with zero automatic repeats.
5. A failed/uncertain/partial/recovered take is accessible without automatic insertion. Paste Last preserves exact persisted text. Editor autosave survives kill, undo treats one inserted take as one command, and explicit send has bounded activation. A verified second take shares DumpId. Scope continuations to a current, confirmed, unchanged caret.
6. Trace actual target text, independent AX receipt and clipboard restore. Measure slow AX and board providers under contention and confirm capture remains independent, with bounded fallback after release on supported pathways. Stall a pasteboard provider indefinitely during a new press: the tap, HUD, capture and the AX worker are unaffected, the snapshot read is abandoned at its deadline, and the take ends as Draft. Repeat the stall across five consecutive presses: only one abandoned reader thread ever exists, every take while it is outstanding ends as Draft, and no read happens after any release.

7. Stress the tap with a 10,000-word editor, live HUD animation, open menu and slow pasteboard provider. Compare original edge time to the tap observation clock and audio projection, with an initial ≤2 ms edge-to-tap target under load. Require zero tap timeouts or lost release intents. Test active/listen-only shortcut consumption and generation invalidation just before staging/post.

## R2 changes

- Steno removed: no Right ⇧ tap, no `InputKind::Steno`, no drop-fence rules, no steno exception for chords.
- Key-down shows the HUD in **arming**; 03's first-valid-sample notice flips it to **listening**.
- Talk key defaults: macOS lone Right ⌥; Windows/Linux lone Right Ctrl (Right Alt is AltGr on Belgian AZERTY).
- New "Ports (M7/M8)" section: per-OS hotkey, clipboard, paste and verify mechanisms with unchanged outcome semantics.
- The floating editor is a Rune `TextArea`; main is the agent's Rune/winit loop.

## R2b changes

- `DeliveryPlan` is portable: an opaque `PreparedOpId`, `TargetEvidence` and `ClipboardOwnership` variants, and an extensible `PasteRoute` (`to_pid | hid | send_input | virtual_keyboard | input_method | portal | xtest`) persisted as the route actually used.
- Clipboard snapshot reads move to the snapshot worker with a hard deadline, and a missing safe snapshot produces Draft. Main never reads a foreign provider.
- Windows rules (clipboard held open, sequence number 0, UIPI on elevated targets produces Draft), Linux control edges (typed, authenticated, ordered by `seq`, clock provenance, lost-release timeout, reconnect), per-route grading, terminal chords, Draft/Copy fallback and HUD hit regions.
- Short gestures show `too short · discarded` after `listening`, and abandoned presses don't start the warm window. Hex/Inlay links are pinned to commit SHAs.

## R2c changes

- `TargetIdentity` carries a platform `DestinationIdentity` (process, or Wayland text-input context with no PID); failed revalidation produces Draft. `PasteRoute::XTest` serializes as `xtest`.
- Clipboard: snapshot worker only, at most one abandoned stalled read, Draft while saturated, no read after release; repeated-stall test added. *(Superseded by ADR-092: the baseline is refreshed during the hold and by one bounded catch-up read at release.)* Windows compare/replace only under Parliq's own successful `OpenClipboard`.
- Linux: producer-ordered paired edges with an instance epoch, ambiguous pairs cancelled; portal first where it grants press and release, else compositor bind; portal grants documented.
