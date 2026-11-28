//! 02b §Studio IPC messages: handshake, request/reply/event envelopes and the typed
//! enums. Tagged snake-case JSON (`{"type": …, "data": …}`).
//!
//! Only the requests the agent serves are defined (status, subscribe, settings, History,
//! audio leases, re-run, held edits, navigation). The rest of 02b's `IpcRequest` arrives
//! with its owner (drafts with the editor, vocabulary with M3, bench with Labs); until
//! then an unknown request type gets `Error { code: Unsupported }`, which keeps 1.x
//! clients forward compatible.

use crate::bench::{
    BenchAction, BenchAttemptView, BenchChoices, BenchProgressView, BenchRunSummary, BenchRunView,
    BenchSpec, BenchTakeResultView, CleanupAbSpec, CleanupAbView, ExportFormat,
};
use parliq_core::history::{HistoryFilter, HistoryRow, TakeDetail};
use parliq_core::settings::{DeviceSelection, OutputStyle, SettingsPatch, SettingsV1};
use parliq_core::text::{RulesWarning, VocabularyEdit, VocabularyEntry};
use parliq_core::{
    AudioArtifactId, DraftId, DumpId, LeaseId, ModelId, PatchId, ResidencyState, SampleIndex,
    SettingsRevision, Sha256, TakeId, TranscriptVersionId,
};
use serde::{Deserialize, Serialize};

pub const PROTOCOL_MAJOR: u16 = 1;
pub const PROTOCOL_MINOR: u16 = 0;
/// 02b: nonce length limit in the client `Hello`.
pub const MAX_NONCE: usize = 64;
/// 02b: initial limit of outstanding requests per connection.
pub const MAX_OUTSTANDING: usize = 16;
/// 02b: query page limit.
pub const MAX_PAGE: u16 = 50;
/// 02b: `ReadAudio` returns at most this many samples.
pub const MAX_AUDIO_FRAMES: u32 = 32_768;
/// Edits one `ImportVocabulary` may carry (a CSV import), so the frame stays small.
pub const MAX_IMPORT_EDITS: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    Studio,
    Xtask,
    Ctl,
}

/// The first client frame.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ClientHello {
    Hello {
        major: u16,
        minor: u16,
        client: ClientKind,
        nonce: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Welcome {
    pub major: u16,
    pub minor: u16,
    pub nonce: String,
    pub instance_id: String,
    pub commit_revision: u64,
    pub status_revision: u64,
    pub capabilities: Vec<String>,
}

/// The server's answer to `Hello`; after an `Error` the server closes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ServerHello {
    Welcome(Welcome),
    Error { code: ErrorCode, message: String },
}

/// Highest common version: same major, `min` of the minors. `Err` names why not.
pub fn negotiate(hello: &ClientHello) -> Result<(u16, u16), (ErrorCode, String)> {
    let ClientHello::Hello {
        major,
        minor,
        nonce,
        ..
    } = hello;
    if nonce.len() > MAX_NONCE {
        return Err((ErrorCode::InvalidArgument, "nonce exceeds 64 bytes".into()));
    }
    if *major != PROTOCOL_MAJOR {
        return Err((
            ErrorCode::VersionMismatch,
            format!("server speaks {PROTOCOL_MAJOR}.x, client {major}.{minor}"),
        ));
    }
    // PROTOCOL_MINOR is 0 in 1.0; the `min` starts to matter with 1.1.
    #[allow(clippy::unnecessary_min_or_max)]
    let minor = (*minor).min(PROTOCOL_MINOR);
    Ok((PROTOCOL_MAJOR, minor))
}

/// `{ "request_id": ULID, "request": IpcRequest }`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RequestFrame {
    pub request_id: String,
    pub request: IpcRequest,
}

/// A reply (`{ request_id, response }`) or an unsolicited event (`{ event }`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ServerFrame {
    Reply {
        request_id: String,
        response: IpcResponse,
    },
    Event {
        event: IpcEvent,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum IpcRequest {
    GetStatus,
    Subscribe {
        after_status_revision: Option<u64>,
        topics: Vec<Topic>,
    },
    /// The running Studio took the `Navigate` ticket (02b): the agent drops it from status.
    AckNavigation {
        ticket: u64,
    },
    GetSettings,
    UpdateSettings {
        expected: SettingsRevision,
        patch: Box<SettingsPatch>,
    },
    ListHistory {
        query: HistoryFilter,
        page: Page,
    },
    /// One take's detail; its delivery attempts come inside the view (one page).
    GetTake {
        take: TakeId,
        page: Page,
    },
    SetPin {
        entity: HistoryEntity,
        expected: u64,
        pinned: bool,
    },
    PreviewDelete {
        entity: HistoryEntity,
    },
    DeleteHistory {
        entity: HistoryEntity,
        expected: u64,
        impact: Sha256,
    },
    AcquireAudio {
        take: TakeId,
    },
    ReadAudio {
        lease: LeaseId,
        start: SampleIndex,
        frames: u32,
    },
    ReleaseLease {
        lease: LeaseId,
    },
    Rerun {
        take: TakeId,
        expected: u64,
        spec: RerunSpec,
    },
    /// `expected` is the take's revision (the `TakeView` the client acted on).
    ResolveHeld {
        version: TranscriptVersionId,
        expected: u64,
        patch: PatchId,
        action: HeldAction,
    },
    /// 13 §3.3.1: Studio's UI state, sent on close, restored at the next launch.
    SaveStudioState {
        state: StudioUiState,
    },
    GetStudioState,
    /// Settings › Vocabulary (02b): the library, terms then rules, by id.
    ListVocabulary {
        page: Page,
    },
    /// One edit, compare-and-set on the current rule revision; saves the next revision.
    EditVocabulary {
        expected_rules: u64,
        edit: VocabularyEdit,
    },
    /// Labs (09, 13 §3.3.5): the corpora and models a bench can use now.
    ListBenchCorpora {
        page: Page,
    },
    ListBenchRuns {
        page: Page,
    },
    /// Freezes the corpus and starts the run in the agent's bench thread (09 §1).
    StartBench {
        spec: BenchSpec,
    },
    /// A run, its attempts (one page) and live progress.
    GetBenchRun {
        run: String,
        page: Page,
    },
    GetBenchResults {
        attempt: String,
        page: Page,
    },
    /// `expected` is the run's commit revision when the client last read it; 0 = any.
    ControlBench {
        run: String,
        expected: u64,
        action: BenchAction,
    },
    /// Renders an export of the stored run; read it with `ReadExport`.
    ExportBench {
        run: String,
        expected: u64,
        format: ExportFormat,
    },
    ReadExport {
        lease: LeaseId,
        offset: u64,
        limit: u32,
    },
    /// 09 §5.1 over frozen raw transcripts; text-only, answered inline.
    RunCleanupAb {
        spec: CleanupAbSpec,
    },
    /// 13 §2.12 teach preview: replays stored raw transcripts through cleanup with the
    /// library at `expected_rules` plus `edit`, and pages the takes whose text changes.
    /// `focus` (additive to 02b): the take being taught from, returned whole whether it
    /// changes or not.
    TeachPreview {
        edit: VocabularyEdit,
        expected_rules: u64,
        page: Page,
        #[serde(default)]
        focus: Option<TakeId>,
    },
    /// Onboarding and Settings › Permissions (13 §2.10): probe, request a grant (the
    /// agent asks, so TCC attributes it to the agent), or open the System Settings pane.
    /// Every action answers with the fresh [`PermissionSnapshot`].
    PermissionAction {
        capability: PermissionCapability,
        action: PermissionAction,
    },
    /// Settings › Microphone: the inputs the agent can open now.
    ListInputDevices,
    /// Settings › Model and onboarding's model row: the catalogue with registry state.
    ListModels {
        page: Page,
    },
    /// Download (pinned HTTPS, SHA-256 checked) or verify a catalogue model. `expected`
    /// is the [`ModelView::revision`] the client acted on; progress arrives as
    /// [`IpcEvent::ModelProgress`].
    ModelAction {
        model: ModelKey,
        expected: u64,
        action: ModelAction,
    },
    /// Settings › Microphone's live meter (13 §3.3.4): `MicMeter` events at about 10 Hz
    /// for the input the agent captures from (`device` is the selection Studio shows; the
    /// meter follows `audio.device`). The lease ends with `StopMicTest` or the connection.
    /// It never starts the warm window or the engine (03).
    StartMicTest {
        device: DeviceSelection,
    },
    StopMicTest {
        lease: LeaseId,
    },
    /// Vocabulary USED (13 §3.3.3): takes with stored text each term changed (cleanup
    /// patches and decoder biasing), from History's derived rows. Additive to 02b.
    TermUsage,
    /// Vocabulary `[import csv]` (13 §3.3.3): the previewed and confirmed edits, saved as
    /// one rule revision (compare-and-set on `expected_rules`), at most
    /// [`MAX_IMPORT_EDITS`]. Additive to 02b.
    ImportVocabulary {
        expected_rules: u64,
        edits: Vec<VocabularyEdit>,
    },
    /// Settings › per-app style "add the frontmost app" (13 §3.3.4, 02b "the UI can add a
    /// verified frontmost bundle ID with one action"): the app the user was in before
    /// Studio, as the agent sees it. Additive to 02b.
    FrontmostApp,
    /// Settings › General "open at login" (13 §3.3.4, ADR-106): read the OS's login-item
    /// state (`enable: None`), or register / unregister the agent's own bundle. The agent
    /// does it, so the entry names the agent. Answers [`IpcResponse::LoginItem`]. Additive
    /// to 02b.
    LoginItem {
        #[serde(default)]
        enable: Option<bool>,
    },
    /// `cargo xtask update` / `bundle --install` (08 §Install): quit as soon as no take is
    /// held, in flight or being delivered, through the menu's Quit drain (06 Quit). Answers
    /// [`IpcResponse::Quitting`] at once; the connection closes when the agent exits.
    /// Additive to 02b.
    QuitWhenIdle,
    /// 02b `SelectDailyModel` (13 §2.11 `[use]`, Labs `Make active`): makes an installed
    /// model the one dictation runs, as a settings revision (compare-and-set on
    /// `expected`). The agent refuses a model it can't run (`ModelUnavailable`, naming the
    /// engine it needs) and resets `engine.language` when the new model can't take it.
    /// The switch applies at the next take, never mid-take. Answers `Ack { revision }`.
    SelectDailyModel {
        model: ModelKey,
        expected: SettingsRevision,
    },
    /// Settings › Model › add (ADR-111): resolves a Hugging Face link to a commit and lists
    /// its `.gguf` files. Answers [`IpcResponse::HfListing`]. Additive to 02b.
    ResolveHfLink {
        link: String,
    },
    /// Adds one file of a resolved listing: the agent re-reads its pins from Hugging Face,
    /// checks the GGUF header (one `Range` read), saves the pins and starts the download.
    /// Answers `Ack`; [`IpcEvent::ModelAdded`] and `ModelProgress` follow. Additive.
    AddHfModel {
        repo: String,
        commit: String,
        path: String,
    },
    /// Settings › Model › add from disk (ADR-111): a `.gguf` file the user named. The agent
    /// only reads it (a regular file with a GGUF header), hashes it and copies it into the
    /// registry. Answers `Ack`; [`IpcEvent::ModelAdded`] follows. Additive to 02b.
    ImportModelFile {
        path: String,
    },
}

impl IpcRequest {
    /// Mutating requests carry a dedupe receipt (02b: ID + canonical request digest).
    pub fn is_mutation(&self) -> bool {
        matches!(
            self,
            IpcRequest::UpdateSettings { .. }
                | IpcRequest::SetPin { .. }
                | IpcRequest::DeleteHistory { .. }
                | IpcRequest::Rerun { .. }
                | IpcRequest::ResolveHeld { .. }
                | IpcRequest::EditVocabulary { .. }
                | IpcRequest::ImportVocabulary { .. }
                | IpcRequest::StartBench { .. }
                | IpcRequest::ControlBench { .. }
                | IpcRequest::ModelAction { .. }
                | IpcRequest::SelectDailyModel { .. }
        )
    }
}

/// 02b `Page`: an opaque keyset cursor bound to the query, and at most [`MAX_PAGE`] items.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page {
    pub cursor: Option<String>,
    pub limit: u16,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PageOf<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
    pub commit_revision: u64,
}

/// Delete and pin name their scope (02b). Until append-to-dump ships every Dump has one
/// Take, and the agent serves `Take` scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum HistoryEntity {
    Take(TakeId),
    Dump(DumpId),
}

/// 02 `ModelKey`: registry slug and content digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelKey {
    pub id: ModelId,
    pub sha256: Sha256,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RerunKind {
    /// Re-transcribe the take's audio, then clean up.
    Speech,
    /// Clean up the stored raw transcript again.
    CleanupOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingsBasis {
    /// The settings the take was resolved with.
    Original,
    /// The current settings (for the take's app).
    Current,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RerunSpec {
    pub kind: RerunKind,
    pub basis: SettingsBasis,
    pub source_version: Option<TranscriptVersionId>,
    pub model: Option<ModelKey>,
    pub style: Option<OutputStyle>,
}

/// 02b `HeldAction`. History's apply is `Copy`: the override becomes a new version and the
/// client copies its text (13 §2.6 step 4); nothing is re-pasted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum HeldAction {
    Dismiss,
    Copy,
    NewDraft,
    Editor {
        draft: DraftId,
        expected_head: u64,
        content_epoch: u64,
        selection_epoch: u64,
    },
}

/// 02b `DeleteImpact`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteImpact {
    pub entity: HistoryEntity,
    pub revision: u64,
    pub drafts: u32,
    pub takes: u32,
    pub benches: u32,
    /// Digest of the resolved dependency IDs; `DeleteHistory` must send it back.
    pub digest: Sha256,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StudioTab {
    History,
    Vocabulary,
    Labs,
    Settings,
    Onboarding,
    About,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PurgeScope {
    Audio,
    Text,
    Entity,
}

/// 13 §3.3.1 "state to restore": tab, selection and query. Scroll and column widths join
/// when Studio has resizable columns.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StudioUiState {
    pub tab: Option<StudioTab>,
    pub selected: Option<TakeId>,
    #[serde(default)]
    pub query: String,
}

/// 02b `TeachChange`: one take a teach edit changes, with before/after excerpts (the
/// focus take's are whole). `before` is the take cleaned with the current rules.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeachChange {
    pub take: TakeId,
    pub version: TranscriptVersionId,
    pub before: String,
    pub after: String,
}

/// A pending tab switch for the running Studio (02b: kept in status until acknowledged).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Navigation {
    pub ticket: u64,
    pub tab: StudioTab,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum IpcResponse {
    Status(StatusSnapshot),
    Subscribed {
        status_revision: u64,
        commit_revision: u64,
    },
    Ack {
        entity: Option<EntityRef>,
        revision: Option<u64>,
    },
    Settings {
        revision: SettingsRevision,
        rules_revision: u64,
        settings: Box<SettingsV1>,
    },
    History(PageOf<HistoryRow>),
    Take {
        view: Box<TakeDetail>,
    },
    DeletePreview(DeleteImpact),
    AudioLease {
        lease: LeaseId,
        artifact: AudioArtifactId,
        end: SampleIndex,
        /// The sealed canonical digest; `None` for a partial prefix.
        digest: Option<Sha256>,
    },
    AudioChunk {
        start: SampleIndex,
        frames: u32,
        pcm_s16le_base64: String,
        end: bool,
    },
    StudioState(Option<StudioUiState>),
    Vocabulary(PageOf<VocabularyEntry>),
    VocabularySaved {
        rules_revision: u64,
        warnings: Vec<RulesWarning>,
    },
    Corpora(BenchChoices),
    BenchRuns(PageOf<BenchRunSummary>),
    BenchAccepted {
        run: String,
    },
    BenchRun {
        run: Box<BenchRunView>,
        attempts: PageOf<BenchAttemptView>,
    },
    BenchResults(PageOf<BenchTakeResultView>),
    ExportLease {
        lease: LeaseId,
        suggested_name: String,
        length: u64,
        digest: Sha256,
    },
    ExportChunk {
        offset: u64,
        bytes_base64: String,
        next_offset: Option<u64>,
    },
    CleanupAb(Box<CleanupAbView>),
    /// `matches`: takes whose cleaned text the edit changes, of `scanned` replayed (the
    /// newest takes with stored text, up to the agent's bound). Cleanup only: the engine's
    /// decoder bias needs audio and isn't replayed.
    TeachPreview {
        matches: u64,
        changes: PageOf<TeachChange>,
        warnings: Vec<RulesWarning>,
        #[serde(default)]
        scanned: u64,
        #[serde(default)]
        focus: Option<Box<TeachChange>>,
    },
    Permissions(PermissionSnapshot),
    Devices(Vec<InputDeviceView>),
    Models(PageOf<ModelView>),
    /// `TermUsage`: takes per term; terms that changed no take are left out.
    TermUsage {
        counts: Vec<TermUse>,
    },
    /// `FrontmostApp`: the running app's exact bundle ID and its display name.
    FrontmostApp {
        bundle_id: String,
        name: String,
    },
    /// `StartMicTest`: the lease `MicMeter` events carry.
    MicTest {
        lease: LeaseId,
    },
    /// `ModelAction::Delete` (additive to 02b): the bytes the delete freed.
    ModelDeleted {
        model: ModelKey,
        freed_bytes: u64,
    },
    /// `LoginItem`: the state after the request.
    LoginItem {
        state: LoginItemState,
    },
    /// `QuitWhenIdle`: accepted; `busy` says a take is still running (the quit waits for it).
    Quitting {
        busy: bool,
    },
    /// `ResolveHfLink` (additive): the repository at a commit and its model files.
    HfListing(HfListingView),
    Error {
        code: ErrorCode,
        current_revision: Option<u64>,
        message: String,
    },
}

impl IpcResponse {
    pub fn error(code: ErrorCode, message: impl Into<String>) -> Self {
        IpcResponse::Error {
            code,
            current_revision: None,
            message: message.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum IpcEvent {
    StatusChanged {
        status_revision: u64,
        delta: StatusDelta,
    },
    /// A take's row changed in a commit (new take, new version, settled output, pin).
    TakeCommitted {
        commit_revision: u64,
        dump: DumpId,
        take: TakeId,
        take_revision: u64,
    },
    /// An entity was deleted or purged: drop cached copies, including fetched audio.
    Tombstoned {
        commit_revision: u64,
        entity: EntityRef,
        scope: PurgeScope,
    },
    /// Switch the running Studio to `tab` and acknowledge `ticket` (02b).
    Navigate { ticket: u64, tab: StudioTab },
    /// A committed store change: re-query the named topics (02b invalidations).
    StoreChanged {
        commit_revision: u64,
        topics: Vec<Topic>,
    },
    /// A bench run's progress (coalescible; the store has the durable results).
    BenchProgress {
        status_revision: u64,
        run: String,
        state: BenchProgressView,
    },
    /// A probe saw a capability change (02b): the whole snapshot, newest wins.
    PermissionChanged {
        status_revision: u64,
        snapshot: PermissionSnapshot,
    },
    /// A model download or verification moved on (02b).
    ModelProgress {
        status_revision: u64,
        model: ModelKey,
        state: ModelProgressView,
    },
    /// `AddHfModel` / `ImportModelFile` finished its checks (additive, `Topic::Models`):
    /// the new model's key (its download, if any, reports as `ModelProgress`), or why it
    /// was refused. `source` is the link's repository or the file name.
    ModelAdded {
        status_revision: u64,
        source: String,
        model: Option<ModelKey>,
        error: Option<String>,
    },
    /// The live meter (02b): peak and RMS since the last event, PCM16 magnitudes
    /// (0..=32767), about 10 Hz while the lease is held. Coalescible.
    MicMeter { lease: LeaseId, peak: u16, rms: u16 },
    /// Events were dropped (slow client): re-query everything from these revisions.
    Resnapshot {
        status_revision: u64,
        commit_revision: u64,
    },
}

/// The agent's live status (02b `StatusSnapshot`). Groups not yet served (permissions,
/// bench, navigation, latest delivery) are added as optional fields in a 1.x minor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusSnapshot {
    pub status_revision: u64,
    pub commit_revision: u64,
    pub instance_id: String,
    pub residency: ResidencyState,
    pub settings_revision: SettingsRevision,
    /// The input unit is running (warm or capturing): the orange mic dot.
    pub mic_live: bool,
    /// A tab switch the running Studio hasn't acknowledged yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub navigation: Option<Navigation>,
}

/// Only the changed groups of a [`StatusSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusDelta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub residency: Option<ResidencyState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_revision: Option<SettingsRevision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mic_live: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Topic {
    Status,
    History,
    Drafts,
    Settings,
    Vocabulary,
    Models,
    Permissions,
    Bench,
    Jobs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum EntityRef {
    Take(TakeId),
    Dump(DumpId),
    Draft(DraftId),
    Transcript(TranscriptVersionId),
}

/// 02b `PermissionCapability`: the five capabilities the agent probes separately (08).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionCapability {
    Microphone,
    Ax,
    Listen,
    ActiveTap,
    Post,
}

impl PermissionCapability {
    pub const ALL: [PermissionCapability; 5] = [
        PermissionCapability::Microphone,
        PermissionCapability::Ax,
        PermissionCapability::Listen,
        PermissionCapability::ActiveTap,
        PermissionCapability::Post,
    ];
}

/// 02b `PermissionAction`. `Repair` is the explicit bundle-scoped reset of one service
/// (08), then a fresh request; it answers the snapshot like the others.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionAction {
    Probe,
    Request,
    OpenSettings,
    Repair,
}

/// What the OS says about one grant. AX, listen and post can't tell "denied" from "never
/// asked"; the agent reports `NotAsked` until it has asked in this instance, then `Denied`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantState {
    Granted,
    Denied,
    NotAsked,
    Restricted,
    Unknown,
}

/// One capability in a [`PermissionSnapshot`] (02b: grant state, observed capability,
/// last probe time, failure reason, possible-stale flag).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityView {
    pub capability: PermissionCapability,
    pub grant: GrantState,
    /// The functional probe (the tap runs, AX answers); `None` when there is none yet.
    pub working: Option<bool>,
    pub probed_at_ms: Option<i64>,
    pub reason: Option<String>,
    pub possibly_stale: bool,
    /// What an explicit `Repair` resets (13 §2.10: it names the service and bundle);
    /// `None` when this capability has no bundle-scoped reset. Additive to 02b.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair: Option<RepairHint>,
}

/// One term's USED count (13 §3.3.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermUse {
    pub term: parliq_core::text::TermId,
    pub takes: u64,
}

/// The service and app a `Repair` resets (08: `tccutil reset <service> <bundle>`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepairHint {
    pub service: String,
    pub bundle_id: String,
}

impl CapabilityView {
    /// The onboarding row's tick: granted, and the functional probe (if any) passes.
    pub fn ok(&self) -> bool {
        self.grant == GrantState::Granted && self.working != Some(false)
    }
}

/// Always all five capabilities, in [`PermissionCapability::ALL`] order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionSnapshot {
    pub items: Vec<CapabilityView>,
}

impl PermissionSnapshot {
    pub fn get(&self, c: PermissionCapability) -> Option<&CapabilityView> {
        self.items.iter().find(|v| v.capability == c)
    }
}

/// The OS's login-item state for the agent (13 §3.3.4 "open at login").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginItemState {
    Enabled,
    Off,
    /// Registered, waiting for the user in System Settings › General › Login Items.
    RequiresApproval,
    /// The OS can't find this bundle (moved, or not signed).
    NotFound,
}

/// 02b `InputDeviceView`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputDeviceView {
    pub uid: String,
    pub name: String,
    /// Four-character transport code (`bltn`, `usb `, `blue`, …).
    pub transport: String,
    pub bluetooth: bool,
    pub input_channels: u32,
    pub available: bool,
    pub selected: bool,
    pub default: bool,
}

/// 02b `ModelAction` (13 §2.11). `Resume` continues a paused or interrupted download from
/// the bytes on disk (every file still SHA-256 checked); `Pause` stops the running one at
/// its next chunk; `Delete` removes an installed model or a download's prefix (never the
/// model in use) and answers [`IpcResponse::ModelDeleted`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelAction {
    Download,
    Pause,
    Resume,
    Verify,
    Delete,
}

/// The registry's view of one model, without hashing (04 §6).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ModelAvailability {
    /// Installed and verified; `receipt_current` false means the next open re-hashes.
    Ready {
        receipt_current: bool,
    },
    /// Installed against other pins: a download replaces it.
    Outdated,
    Partial {
        present_bytes: u64,
        total_bytes: u64,
    },
    Missing,
    /// A download or verification is running in the agent.
    Busy,
}

/// 02b `ModelView`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelView {
    pub model: ModelKey,
    pub display_name: String,
    /// Bumped by the agent when the model's registry state changes.
    pub revision: u64,
    pub runtime: String,
    pub languages: Vec<String>,
    pub bytes: u64,
    pub availability: ModelAvailability,
    /// The agent's daily engine runs this model.
    pub daily: bool,
    /// The agent can run it (its adapter is built in); others are Labs-only.
    pub runnable: bool,
    /// Why it can't be the daily model (`no adapter for it in this build`); `None` when it
    /// can. Additive (ADR-110), like every field below.
    #[serde(default)]
    pub needs: Option<String>,
    #[serde(default)]
    pub adapter_id: String,
    /// The model family (`Whisper`, `fastconformer-rnnt`).
    #[serde(default)]
    pub family: String,
    /// Transcribes while the key is held; a batch model transcribes after release.
    #[serde(default)]
    pub streams: bool,
    /// What Settings offers under the model (`auto` first when offered); empty when there
    /// is nothing to choose.
    #[serde(default)]
    pub language_choices: Vec<String>,
    #[serde(default)]
    pub license: String,
    /// Published error rates as labels (`1.60 % WER (en)`), each with its source.
    #[serde(default)]
    pub published: Vec<PublishedView>,
    /// An upstream speed figure (`~33x`) and its source.
    #[serde(default)]
    pub speed: Option<PublishedView>,
    /// The pinned page the card's facts come from.
    #[serde(default)]
    pub source_url: Option<String>,
    /// How the user added it (`hugging face org/repo @ 9dd46e0`, `from disk`); `None`
    /// for catalogue models.
    #[serde(default)]
    pub added: Option<String>,
}

/// A published figure and where it comes from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedView {
    pub label: String,
    pub source: String,
}

/// `ResolveHfLink`'s answer: a Hugging Face repository pinned to a commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HfListingView {
    pub repo: String,
    /// 40 hex digits: the pin every download of this add uses.
    pub commit: String,
    pub license: Option<String>,
    pub files: Vec<HfFileView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HfFileView {
    pub path: String,
    pub bytes: u64,
    /// The quantization from the file name (`q8_0`), when it names one.
    pub quant: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelStage {
    Queued,
    Downloading,
    Verifying,
    Ready,
    Failed,
    /// Paused by the user (13 §2.11); `completed_bytes` stay on disk for `Resume`.
    Paused,
}

/// 02b `ModelProgressView`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelProgressView {
    pub stage: ModelStage,
    pub completed_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub bytes_per_second: Option<u64>,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    VersionMismatch,
    Malformed,
    TooLarge,
    Unauthorized,
    Busy,
    Timeout,
    Unsupported,
    InvalidArgument,
    Missing,
    Gone,
    AudioExpired,
    Conflict,
    DuplicateId,
    ExpiredRequest,
    LeaseRevoked,
    PermissionDenied,
    ModelUnavailable,
    Precondition,
    ReadOnly,
    Io,
}

/// Why a request frame couldn't be decoded, so the server can answer before closing.
#[derive(Debug, PartialEq, Eq)]
pub enum RequestDecodeError {
    /// Not `{ request_id, request: { type, … } }` at all: close the connection.
    Malformed(String),
    /// A well-formed envelope with an unknown or unserved `type`, or bad fields.
    Rejected {
        request_id: String,
        code: ErrorCode,
        message: String,
    },
}

/// Decodes one request body, separating a bad envelope from a bad request.
pub fn decode_request(body: &[u8]) -> Result<RequestFrame, RequestDecodeError> {
    let v: serde_json::Value =
        serde_json::from_slice(body).map_err(|e| RequestDecodeError::Malformed(e.to_string()))?;
    let Some(id) = v.get("request_id").and_then(|i| i.as_str()) else {
        return Err(RequestDecodeError::Malformed("missing request_id".into()));
    };
    let request_id = id.to_owned();
    let Some(kind) = v
        .get("request")
        .and_then(|r| r.get("type"))
        .and_then(|t| t.as_str())
    else {
        return Err(RequestDecodeError::Malformed("missing request.type".into()));
    };
    let known = [
        "get_status",
        "subscribe",
        "ack_navigation",
        "get_settings",
        "update_settings",
        "list_history",
        "get_take",
        "set_pin",
        "preview_delete",
        "delete_history",
        "acquire_audio",
        "read_audio",
        "release_lease",
        "rerun",
        "resolve_held",
        "save_studio_state",
        "get_studio_state",
        "list_bench_corpora",
        "list_bench_runs",
        "start_bench",
        "get_bench_run",
        "get_bench_results",
        "control_bench",
        "export_bench",
        "read_export",
        "run_cleanup_ab",
        "list_vocabulary",
        "edit_vocabulary",
        "teach_preview",
        "permission_action",
        "list_input_devices",
        "list_models",
        "model_action",
        "start_mic_test",
        "stop_mic_test",
        "frontmost_app",
        "term_usage",
        "import_vocabulary",
        "login_item",
        "quit_when_idle",
        "select_daily_model",
        "resolve_hf_link",
        "add_hf_model",
        "import_model_file",
    ];
    if !known.contains(&kind) {
        return Err(RequestDecodeError::Rejected {
            request_id,
            code: ErrorCode::Unsupported,
            message: format!("request {kind:?} is not served by this agent"),
        });
    }
    serde_json::from_value(v).map_err(|e| RequestDecodeError::Rejected {
        request_id,
        code: ErrorCode::InvalidArgument,
        message: e.to_string(),
    })
}

/// The opaque `Page.cursor` for History's keyset (`accepted_at_ms`, take ID).
pub fn encode_history_cursor(c: &parliq_core::history::HistoryCursor) -> String {
    format!("{}:{}", c.accepted_at_ms, c.take)
}

/// `None` for a cursor this agent didn't issue (the client resnapshots).
pub fn decode_history_cursor(s: &str) -> Option<parliq_core::history::HistoryCursor> {
    let (ms, take) = s.split_once(':')?;
    Some(parliq_core::history::HistoryCursor {
        accepted_at_ms: ms.parse().ok()?,
        take: TakeId(ulid::Ulid::from_string(take).ok()?),
    })
}

/// Milliseconds since the Unix epoch encoded in a ULID request ID, if it is one.
pub fn request_id_time_ms(id: &str) -> Option<u64> {
    ulid::Ulid::from_string(id).ok().map(|u| u.timestamp_ms())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Protects the 02b wire contract Studio and xtask code against: the exact envelope
    // JSON for a request, a reply and an event (tagged snake-case, `type`/`data`).
    #[test]
    fn wire_contract() {
        let req: RequestFrame = serde_json::from_value(json!({
            "request_id": "01JA0000000000000000000000",
            "request": { "type": "update_settings", "data": {
                "expected": 3,
                "patch": { "audio": {
                    "device": { "type": "system_default", "data": { "prefer_non_bluetooth": true } },
                    "channel": "auto", "warm_window": "off" } }
            } }
        }))
        .unwrap();
        assert!(
            matches!(req.request, IpcRequest::UpdateSettings { ref patch, .. }
            if patch.audio.as_ref().is_some_and(|a| a.warm_window == parliq_core::settings::WarmWindow::Off))
        );
        let get: RequestFrame = serde_json::from_value(json!({
            "request_id": "x", "request": { "type": "get_settings" }
        }))
        .unwrap();
        assert_eq!(get.request, IpcRequest::GetSettings);

        let reply = ServerFrame::Reply {
            request_id: "x".into(),
            response: IpcResponse::Ack {
                entity: None,
                revision: Some(4),
            },
        };
        assert_eq!(
            serde_json::to_value(&reply).unwrap(),
            json!({ "request_id": "x", "response": { "type": "ack", "data": { "entity": null, "revision": 4 } } })
        );
        let event = ServerFrame::Event {
            event: IpcEvent::StoreChanged {
                commit_revision: 9,
                topics: vec![Topic::Settings],
            },
        };
        let v = serde_json::to_value(&event).unwrap();
        assert_eq!(
            v,
            json!({ "event": { "type": "store_changed", "data": { "commit_revision": 9, "topics": ["settings"] } } })
        );
        // The client tells replies from events by shape.
        assert_eq!(serde_json::from_value::<ServerFrame>(v).unwrap(), event);

        // History: a page request with the query's badges, and its keyset cursor.
        let list: RequestFrame = serde_json::from_value(json!({
            "request_id": "y",
            "request": { "type": "list_history", "data": {
                "query": { "text": ["ship"], "app": null, "badges": ["held", "pinned"] },
                "page": { "cursor": null, "limit": 50 } } }
        }))
        .unwrap();
        assert!(
            matches!(list.request, IpcRequest::ListHistory { ref query, .. }
            if query.badges == [parliq_core::history::HistoryBadge::Held, parliq_core::history::HistoryBadge::Pinned])
        );
        let c = parliq_core::history::HistoryCursor {
            accepted_at_ms: 1_700_000_000_000,
            take: TakeId::new(),
        };
        assert_eq!(decode_history_cursor(&encode_history_cursor(&c)), Some(c));
        for bad in ["", "12", "x:01JA0000000000000000000000", "12:not-a-ulid"] {
            assert_eq!(decode_history_cursor(bad), None, "{bad:?}");
        }
        let committed = serde_json::to_value(ServerFrame::Event {
            event: IpcEvent::TakeCommitted {
                commit_revision: 3,
                dump: DumpId(ulid::Ulid::nil()),
                take: TakeId(ulid::Ulid::nil()),
                take_revision: 2,
            },
        })
        .unwrap();
        assert_eq!(committed["event"]["type"], "take_committed");
        assert_eq!(
            committed["event"]["data"]["take"],
            "00000000000000000000000000"
        );
    }

    // Protects 02b version negotiation: same major → min minor; another major or an
    // oversized nonce is refused with its code.
    #[test]
    fn negotiation() {
        let hello = |major, minor, nonce: &str| ClientHello::Hello {
            major,
            minor,
            client: ClientKind::Xtask,
            nonce: nonce.into(),
        };
        assert_eq!(negotiate(&hello(1, 7, "n")), Ok((1, PROTOCOL_MINOR)));
        assert_eq!(
            negotiate(&hello(2, 0, "n")).unwrap_err().0,
            ErrorCode::VersionMismatch
        );
        assert_eq!(
            negotiate(&hello(1, 0, &"n".repeat(65))).unwrap_err().0,
            ErrorCode::InvalidArgument
        );
    }

    // Protects 02b forward compatibility: an unknown request type is `Unsupported` with its
    // request ID (the connection stays up); a broken envelope is malformed (close).
    #[test]
    fn request_decoding() {
        let unknown = br#"{"request_id":"r1","request":{"type":"list_drafts","data":{}}}"#;
        assert!(matches!(
            decode_request(unknown),
            Err(RequestDecodeError::Rejected { code: ErrorCode::Unsupported, ref request_id, .. }) if request_id == "r1"
        ));
        let bad_field = br#"{"request_id":"r2","request":{"type":"update_settings","data":{"expected":0,"patch":{}}}}"#;
        assert!(matches!(
            decode_request(bad_field),
            Err(RequestDecodeError::Rejected {
                code: ErrorCode::InvalidArgument,
                ..
            })
        ));
        assert!(matches!(
            decode_request(br#"{"request":{"type":"get_status"}}"#),
            Err(RequestDecodeError::Malformed(_))
        ));
    }
}
