//! The agent's SQLite store (02b): schema v1 and migrations, one asynchronous
//! writer, read-only query connections, and startup recovery.
//!
//! Hard rule (AGENTS.md): no disk sync or SQLite wait between key-up and the
//! paste. Callers post owned [`StoreCmd`]s with [`StoreHandle::try_post`], which
//! never blocks. One writer thread owns the read-write connection and applies the
//! commands in order, each in its own transaction, and reports commits through
//! an optional [`StoreEvent`] sink. Queries (Paste Last, recent drafts) use a
//! separate read-only connection from [`Store::reader`].

pub mod bench;
mod cmd;
mod codes;
pub mod delivery;
mod history;
mod lease;
pub mod models;
mod mutate;
mod read;
mod recover;
pub mod retention;
mod schema;
mod settings;
mod squawk;
pub mod usage;
pub mod vocab;
mod writer;

pub use cmd::{
    AttemptResult, AudioEnd, DraftEnd, ModelRef, NewAttempt, NewDraftRevision, NewTake,
    NewTranscript, StoreCmd, TakeEnd, TargetApp,
};
pub use codes::{
    AttemptSource, AudioRowState, Code, OutputRowState, TakeRowState, TranscriptPurpose,
};
pub use history::{
    AttemptDetail, AudioInfo, CleanData, HistoryBadge, HistoryCursor, HistoryFilter, HistoryRow,
    TakeDetail, VersionDetail,
};
pub use lease::{AudioLease, AudioLeases, LeaseHolder, MAX_LEASE_TTL};
pub use mutate::{DeleteImpact, Edited, HeldEdit, HeldEditAction, HistoryEdit, VersionInputs};
pub use read::{AudioMeta, DraftSummary, PasteLast, PasteLastSource, StoreReader, TakeSummary};
pub use recover::{RecoveredTake, RecoveryReport};
pub use retention::{
    Keep, MarkReport, PassReport, PurgeKey, PurgeKind, RetentionJob, RetentionPolicy,
    RetentionWake, Schedule,
};
pub use schema::{APPLICATION_ID, SCHEMA_VERSION, default_settings_v1, migrate};
pub use settings::{CurrentSettings, RECEIPT_WINDOW_MS, RequestReceipt, SettingsSaved};
pub use squawk::SquawkReport;
pub use vocab::{Compile, Dictionary, RuleRevision, VocabularySaved};

use parliq_core::{
    DeliveryAttemptId, DraftId, DumpId, Profile, SettingsRevision, SettingsV1, TakeId,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::thread::JoinHandle;

/// The database file name inside the profile's private root.
pub const DB_FILE: &str = "parliq.db";
/// 02b: accepted authoritative text is bounded to 1 MiB UTF-8 per version or draft.
pub const MAX_TEXT_BYTES: usize = 1 << 20;
/// Default writer queue depth. A burst of a few takes is ~10 commands each.
pub const DEFAULT_QUEUE_CAPACITY: usize = 1024;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("not a Parliq database (application_id {0:#x})")]
    Foreign(i32),
    #[error("database schema v{0} is newer than this build (v{1})")]
    Newer(i64, i64),
    #[error("database schema v{0} is older than this build (v{1}); start the agent to migrate it")]
    Older(i64, i64),
    #[error("inconsistent store: {0}")]
    Inconsistent(String),
    #[error("unknown code {value:?} in {column}")]
    BadCode { column: &'static str, value: String },
    #[error("{0} not found")]
    NotFound(&'static str),
    /// The row exists but is past the state this command applies to (e.g. a
    /// second `TakeClosed`). Nothing was written.
    #[error("{0} is not in a state this command applies to")]
    Stale(&'static str),
    /// Deleted (tombstoned) or never written; a late writer can't bring it back (02b rule 5).
    #[error("{0} was deleted")]
    Gone(&'static str),
    /// Retention expired the take's audio (02b rule 3); its text is kept.
    #[error("audio expired")]
    AudioExpired,
    /// A delete revoked the read lease (02b rule 2).
    #[error("lease revoked")]
    LeaseRevoked,
    #[error("the store writer has stopped")]
    Closed,
    /// A compare-and-set lost: another revision is current (02b `Conflict`).
    #[error("revision conflict; current is {current}")]
    Conflict { current: u64 },
    /// A request ID was reused with a different request digest (02b `DuplicateId`).
    #[error("request ID reused with a different request")]
    DuplicateId,
    /// The value failed validation; nothing was written.
    #[error("invalid: {0}")]
    Invalid(String),
}

/// Why [`StoreHandle::try_post`] gave the command back. The caller keeps it and
/// decides (retry off the paste path, or surface the persistence failure, 02b R6).
/// Boxed so the `Ok` path stays small; the box is allocated only on refusal.
#[derive(Debug, thiserror::Error)]
pub enum PostError {
    #[error("store writer queue is full")]
    Full(Box<StoreCmd>),
    #[error("the store writer has stopped")]
    Closed(Box<StoreCmd>),
    #[error("text is {bytes} bytes; the limit is 1 MiB")]
    TooLarge { bytes: usize, cmd: Box<StoreCmd> },
}

/// What the writer reports after each command (02 `StoreAck`).
#[derive(Debug)]
pub enum StoreEvent {
    Committed {
        commit_revision: u64,
        kind: &'static str,
        ids: CommitIds,
    },
    Failed {
        kind: &'static str,
        ids: CommitIds,
        error: StoreError,
    },
}

/// The stable IDs a command touched, so the coordinator can address its Take.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommitIds {
    pub take: Option<TakeId>,
    pub dump: Option<DumpId>,
    pub draft: Option<DraftId>,
    pub attempt: Option<DeliveryAttemptId>,
    /// The settings revision a `settings_saved` commit made current.
    pub settings: Option<SettingsRevision>,
    /// The take's row revision after the commit (02b `TakeCommitted`); `None` when the
    /// command touched no take or the take is gone.
    pub take_revision: Option<u64>,
    /// The `rule_revisions` id a `vocabulary_saved` commit made current.
    pub rules: Option<u64>,
}

/// Called on the writer thread after every command. Keep it cheap and
/// non-blocking (forward into the coordinator's queue).
pub type EventSink = Box<dyn FnMut(StoreEvent) + Send + 'static>;

pub struct StoreOptions {
    /// Settings revision 1, written only when bootstrapping an empty DB.
    pub seed_settings: serde_json::Value,
    pub queue_capacity: usize,
    pub events: Option<EventSink>,
}

impl Default for StoreOptions {
    fn default() -> Self {
        Self {
            seed_settings: default_settings_v1(),
            queue_capacity: DEFAULT_QUEUE_CAPACITY,
            events: None,
        }
    }
}

/// The profile's private store directory under the per-user application-support
/// root (08: `~/Library/Application Support/Parliq Dev` for the dev bundle). The
/// root comes from the platform `Paths` trait.
pub fn data_dir(profile: Profile, app_support_root: &Path) -> PathBuf {
    app_support_root.join(profile.store_dir_name())
}

pub(crate) enum Msg {
    Cmd(StoreCmd),
    Flush(SyncSender<()>),
    /// The retention decide step (02b rule 3), serialized with every other write.
    Retention {
        now_ms: i64,
        limit: u32,
        reply: SyncSender<Result<MarkReport, StoreError>>,
    },
    SaveSettings(settings::SaveSettings),
    /// A Labs bench write (02b §Bench schema).
    Bench(Box<bench::BenchMsg>),
    Edit(mutate::EditMsg),
    SaveVocabulary(vocab::SaveVocabulary),
    Shutdown,
}

/// Owner of the writer thread. Not `Clone`: the agent keeps one and hands out
/// [`StoreHandle`]s. Dropping it drains the queue and joins the writer.
pub struct Store {
    db_path: PathBuf,
    tx: SyncSender<Msg>,
    quiet: Arc<AtomicBool>,
    leases: AudioLeases,
    writer: Option<JoinHandle<()>>,
}

/// Cheap, `Send + Clone` handle that posts writes without waiting.
#[derive(Clone)]
pub struct StoreHandle {
    pub(crate) tx: SyncSender<Msg>,
    quiet: Arc<AtomicBool>,
}

impl Store {
    /// Open (creating if needed) `dir/parliq.db`, migrate it, run startup
    /// recovery and start the writer. Runs at startup, never on the paste path.
    /// The caller holds the agent instance lock (02b) before calling this.
    pub fn open(dir: &Path, opts: StoreOptions) -> Result<(Store, RecoveryReport), StoreError> {
        std::fs::create_dir_all(dir)?;
        let db_path = dir.join(DB_FILE);
        let mut conn = schema::open_writer(&db_path)?;
        schema::migrate(&mut conn, &opts.seed_settings)?;
        let report = recover::recover(&mut conn, now_ms())?;
        let (tx, rx) = mpsc::sync_channel(opts.queue_capacity.max(1));
        let quiet = Arc::new(AtomicBool::new(false));
        let q = quiet.clone();
        let leases = AudioLeases::default();
        let l = leases.clone();
        let writer = std::thread::Builder::new()
            .name("parliq-store-writer".into())
            .spawn(move || writer::run(conn, rx, opts.events, &q, &l))?;
        Ok((
            Store {
                db_path,
                tx,
                quiet,
                leases,
                writer: Some(writer),
            },
            report,
        ))
    }

    pub fn handle(&self) -> StoreHandle {
        StoreHandle {
            tx: self.tx.clone(),
            quiet: self.quiet.clone(),
        }
    }

    /// The audio lease table (02 `lease_audio`), shared with the writer's retention step.
    pub fn leases(&self) -> AudioLeases {
        self.leases.clone()
    }

    /// A new read-only query connection (one per reading thread).
    pub fn reader(&self) -> Result<StoreReader, StoreError> {
        StoreReader::open(&self.db_path)
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        // Quit path: waiting here is fine (bounded by the queued work).
        let _ = self.tx.send(Msg::Shutdown);
        if let Some(w) = self.writer.take()
            && w.join().is_err()
        {
            tracing::error!("store writer panicked");
        }
    }
}

impl StoreHandle {
    /// Enqueue a write without blocking. On `Full`/`Closed` the command comes back.
    pub fn try_post(&self, cmd: StoreCmd) -> Result<(), PostError> {
        if let Err(bytes) = cmd.check_size() {
            return Err(PostError::TooLarge {
                bytes,
                cmd: Box::new(cmd),
            });
        }
        match self.tx.try_send(Msg::Cmd(cmd)) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(Msg::Cmd(c))) => Err(PostError::Full(Box::new(c))),
            Err(TrySendError::Disconnected(Msg::Cmd(c))) => Err(PostError::Closed(Box::new(c))),
            // Only `Msg::Cmd` was sent above.
            Err(_) => unreachable!("try_send returned a different message"),
        }
    }

    /// While set, the writer starts no idle WAL checkpoint (it retries once cleared). The
    /// coordinator sets it from key-up until the paste (M1: no disk wait on the paste
    /// path); queued commands are deferred by the coordinator itself.
    pub fn set_quiet(&self, on: bool) {
        self.quiet.store(on, Ordering::Release);
    }

    /// Enqueue a write, waiting for queue space. **Never on the paste path**: background
    /// jobs (retention) only.
    pub fn post_blocking(&self, cmd: StoreCmd) -> Result<(), StoreError> {
        if cmd.check_size().is_err() {
            return Err(StoreError::Inconsistent("text over the 1 MiB limit".into()));
        }
        self.tx.send(Msg::Cmd(cmd)).map_err(|_| StoreError::Closed)
    }

    /// The retention decide step (see [`retention`]): in the writer, after every command
    /// posted before it. Blocks the calling thread until it commits. **Never on the paste
    /// path**: the retention job's thread only.
    pub fn retention_mark(&self, now_ms: i64, limit: u32) -> Result<MarkReport, StoreError> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.tx
            .send(Msg::Retention {
                now_ms,
                limit,
                reply,
            })
            .map_err(|_| StoreError::Closed)?;
        rx.recv().map_err(|_| StoreError::Closed)?
    }

    /// Block until every command posted before this call is committed (or
    /// failed). **Never on the paste path**: tests, Quit, and Studio-style
    /// "acknowledged mutation" flows only.
    pub fn flush_blocking(&self) -> Result<(), StoreError> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.tx
            .send(Msg::Flush(tx))
            .map_err(|_| StoreError::Closed)?;
        rx.recv().map_err(|_| StoreError::Closed)
    }
}

impl StoreHandle {
    /// Saves `settings` as the next revision if `expected` is still current (02b
    /// compare-and-set), recording `receipt` in the same transaction. Waits for the
    /// writer: **IPC and Studio threads only, never the paste path**. The commit is also
    /// reported to the event sink as `settings_saved`.
    pub fn save_settings_blocking(
        &self,
        expected: SettingsRevision,
        settings: SettingsV1,
        receipt: Option<RequestReceipt>,
    ) -> Result<SettingsSaved, StoreError> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.tx
            .send(Msg::SaveSettings(settings::SaveSettings {
                expected,
                settings: Box::new(settings),
                receipt,
                reply: tx,
            }))
            .map_err(|_| StoreError::Closed)?;
        rx.recv().map_err(|_| StoreError::Closed)?
    }

    /// Applies `edits` to the vocabulary library if rule revision `expected` is still
    /// current (02b compare-and-set), runs `compile` on the result and writes the next
    /// complete `rule_revisions` snapshot, all in one transaction. A compile error is
    /// `Invalid` and writes nothing. Waits for the writer: **IPC, Studio and startup
    /// only, never the paste path**. Reported to the event sink as `vocabulary_saved`.
    pub fn save_vocabulary_blocking(
        &self,
        expected: u64,
        edits: Vec<parliq_core::text::VocabularyEdit>,
        compile: Compile,
        receipt: Option<RequestReceipt>,
    ) -> Result<VocabularySaved, StoreError> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.tx
            .send(Msg::SaveVocabulary(vocab::SaveVocabulary {
                expected,
                edits,
                compile,
                receipt,
                reply: tx,
            }))
            .map_err(|_| StoreError::Closed)?;
        rx.recv().map_err(|_| StoreError::Closed)?
    }
}

impl StoreHandle {
    /// Applies one History mutation (02b `SetPin`, `DeleteHistory`, a re-run's version,
    /// `ResolveHeld`) with its request receipt, after every command posted before it.
    /// Waits for the writer: **IPC threads only, never the paste path**. The commit is
    /// reported to the event sink with the take's new revision.
    pub fn edit_blocking(
        &self,
        edit: HistoryEdit,
        receipt: Option<RequestReceipt>,
    ) -> Result<Edited, StoreError> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.tx
            .send(Msg::Edit(mutate::EditMsg {
                edit,
                receipt,
                reply,
            }))
            .map_err(|_| StoreError::Closed)?;
        rx.recv().map_err(|_| StoreError::Closed)?
    }
}

/// Wall time in Unix milliseconds (02b integer wall times).
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

pub(crate) fn sha256(bytes: &[u8]) -> [u8; 32] {
    use sha2::Digest;
    sha2::Sha256::digest(bytes).into()
}
