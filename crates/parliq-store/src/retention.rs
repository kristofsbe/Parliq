//! Retention (02b §Recovery and retention, rules 3–5; 01 AC-13.2; M4).
//!
//! Text is kept forever; audio expires after `retention.audio` (30 days by default);
//! pinned takes keep audio for `retention.pinned_audio` (forever by default); unrecovered
//! cancelled takes are deleted after 24 h.
//!
//! A pass has two halves, so file work never runs inside a write transaction (rule 5):
//!
//! 1. **Decide** ([`crate::StoreHandle::retention_mark`]), in the writer, in one immediate
//!    transaction serialized with every edit, pin and delete, while holding the lease
//!    table's lock. Deadlines come from `accepted_at_ms` and the *current* settings
//!    revision. A take whose audio is still open, whose capture or output is unresolved,
//!    that a live lease, a running/paused job or an active bench run holds, or that is
//!    pinned inside its pinned interval, is skipped. Every other expired take has its
//!    audio marked `gone` and a purge key (`purge_queue` `audio`) queued in the same
//!    commit. An expired cancelled take is deleted like an explicit delete (`take` key).
//! 2. **Unlink** ([`RetentionJob::pass`]), outside the writer: every pending purge key's
//!    spool directory is removed through the caller's unlinker (the agent derives paths
//!    from IDs), then the key is marked unlinked. The key row stays as the tombstone. A
//!    crash anywhere leaves the key pending, and the next pass (or the startup pass)
//!    finishes it.
//!
//! The decide step is bounded ([`PASS_LIMIT`] takes) and the job yields to dictation
//! between every file operation, so it never competes with a take.

use crate::codes::{Code, codes};
use crate::lease::Table as LeaseTable;
use crate::{AudioLeases, StoreError, StoreHandle, StoreReader};
use parliq_core::TakeId;
use parliq_core::settings::{RetentionPeriod, RetentionSettings};
use rusqlite::{OptionalExtension, Transaction, params};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub const DAY_MS: i64 = 86_400_000;
/// 02b §Settings defaults (ADR-020): audio 30 days. Used when the settings revision
/// carries no readable `retention.audio`.
pub const DEFAULT_AUDIO_DAYS: u32 = 30;
/// 02b: unrecovered cancelled Takes expire at 24 h.
pub const CANCELLED_EXPIRY_MS: i64 = DAY_MS;
/// Takes decided per pass, and purge keys unlinked per pass.
pub const PASS_LIMIT: u32 = 32;

/// How long something is kept (02b: typed options with an explicit Forever).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    Forever,
    Days(u32),
}

impl Keep {
    /// The newest `accepted_at_ms` that has expired at `now_ms`; `None` = never expires.
    fn cutoff(self, now_ms: i64) -> Option<i64> {
        match self {
            Keep::Forever => None,
            Keep::Days(d) => Some(now_ms.saturating_sub(i64::from(d) * DAY_MS)),
        }
    }
}

impl From<RetentionPeriod> for Keep {
    fn from(p: RetentionPeriod) -> Self {
        match p {
            RetentionPeriod::Forever => Keep::Forever,
            RetentionPeriod::Days(d) => Keep::Days(u32::from(d.max(1))),
        }
    }
}

/// The retention settings a pass applies (02b §Settings).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetentionPolicy {
    pub audio: Keep,
    pub text: Keep,
    pub pinned_audio: Keep,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            audio: Keep::Days(DEFAULT_AUDIO_DAYS),
            text: Keep::Forever,
            pinned_audio: Keep::Forever,
        }
    }
}

impl RetentionPolicy {
    /// Fail-safe policy used when stored retention settings cannot be decoded: never
    /// shrink an unreadable policy to 30 days and risk deleting "forever" data.
    fn fail_safe() -> Self {
        Self {
            audio: Keep::Forever,
            text: Keep::Forever,
            pinned_audio: Keep::Forever,
        }
    }

    /// The typed `retention` group (02b, validated by `SettingsV1::validate`).
    pub fn from_settings(r: &RetentionSettings) -> Self {
        Self {
            audio: r.audio.into(),
            text: r.text.into(),
            pinned_audio: r.pinned_audio.into(),
        }
    }

    /// The current settings revision's policy. Parses `retention` independently of
    /// unrelated settings groups, and fails safe to `Forever` for any unreadable field
    /// so a corrupt or newer settings field never expires "forever" data.
    fn current(conn: &rusqlite::Connection) -> Self {
        let json: String = match conn.query_row(
            "SELECT r.settings_json
             FROM store_state s JOIN settings_revisions r ON r.id = s.current_settings_id",
            [],
            |r| r.get(0),
        ) {
            Ok(j) => j,
            Err(error) => {
                tracing::warn!(%error, "retention settings unreadable; keeping everything");
                return Self::fail_safe();
            }
        };
        let val: serde_json::Value = match serde_json::from_str(&json) {
            Ok(v) => v,
            Err(error) => {
                tracing::warn!(%error, "retention settings JSON unreadable; keeping everything");
                return Self::fail_safe();
            }
        };
        let Some(ret) = val.get("retention") else {
            tracing::warn!("retention settings group missing; keeping everything");
            return Self::fail_safe();
        };
        let field = |name: &str| match ret.get(name) {
            Some(v) => match serde_json::from_value::<RetentionPeriod>(v.clone()) {
                Ok(p) => Keep::from(p),
                Err(error) => {
                    tracing::warn!(
                        field = name,
                        %error,
                        "retention field unreadable; keeping forever"
                    );
                    Keep::Forever
                }
            },
            None => {
                tracing::warn!(field = name, "retention field missing; keeping forever");
                Keep::Forever
            }
        };
        Self {
            audio: field("audio"),
            text: field("text"),
            pinned_audio: field("pinned_audio"),
        }
    }
}

/// What a purge key removes. Both name the take's spool directory (`takes/<TakeId>/`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PurgeKind {
    /// The take row was deleted (explicit delete or cancelled expiry).
    Take,
    /// Only the audio expired; the row and its text stay.
    Audio,
}
codes!(PurgeKind, "purge_queue.kind", {
    PurgeKind::Take => "take",
    PurgeKind::Audio => "audio",
});

/// One queued unlink (02b "purge key").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PurgeKey {
    pub kind: PurgeKind,
    pub take: TakeId,
}

/// The decide half's result.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MarkReport {
    pub policy: Option<RetentionPolicy>,
    /// Audio marked `gone`, purge key queued.
    pub audio_expired: Vec<TakeId>,
    /// Text purged (`text_purged_at_ms` set, derived text/drafts/bench rows dropped).
    pub text_expired: Vec<TakeId>,
    /// Unrecovered cancelled takes deleted (row removed, tombstone queued).
    pub cancelled_deleted: Vec<TakeId>,
    /// Expired, but a live lease holds it: renewal is now withheld; a later pass expires it.
    pub held_by_lease: Vec<TakeId>,
    /// A limit was reached and progress was made; run another pass soon.
    pub more: bool,
}

/// Writer side of [`crate::StoreHandle::retention_mark`]. The caller holds the lease
/// table lock until after commit.
pub(crate) fn mark(
    tx: &Transaction<'_>,
    leases: &mut LeaseTable,
    now_ms: i64,
    limit: u32,
) -> Result<MarkReport, StoreError> {
    let policy = RetentionPolicy::current(tx);
    let mut report = MarkReport {
        policy: Some(policy),
        ..MarkReport::default()
    };
    let now = Instant::now();

    // Cancelled expiry: never recovered (no transcript, draft or recovery job), not pinned.
    let cancelled = select_ids(
        tx,
        "SELECT t.id FROM takes t
         WHERE t.state = 'cancelled' AND t.output_state = 'cancelled'
           AND t.accepted_at_ms <= ?1 AND t.pinned_at_ms IS NULL
           AND NOT EXISTS (SELECT 1 FROM transcript_versions v WHERE v.take_id = t.id)
           AND NOT EXISTS (SELECT 1 FROM draft_sources s WHERE s.take_id = t.id)
           AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.take_id = t.id
                           AND j.state IN ('queued', 'running', 'paused', 'ready'))
           AND NOT EXISTS (SELECT 1 FROM bench_corpus_snapshot_items i
                           JOIN bench_runs r ON r.snapshot_id = i.snapshot_id
                           WHERE i.take_id = t.id
                             AND r.status IN ('queued', 'running', 'paused'))
         ORDER BY t.accepted_at_ms, t.id LIMIT ?2",
        params![now_ms.saturating_sub(CANCELLED_EXPIRY_MS), limit],
    )?;
    let cancelled_len = cancelled.len() as u32;
    let mut cancelled_done = 0u32;
    for take in cancelled {
        if leases.holds(take, now) {
            leases.request_expiry(take);
            report.held_by_lease.push(take);
        } else {
            delete_take(tx, leases, take, now_ms)?;
            report.cancelled_deleted.push(take);
            cancelled_done += 1;
        }
    }
    report.more |= cancelled_len == limit && cancelled_done > 0;

    // Audio expiry. Pinned takes use the later of the two deadlines (rule 3: once the
    // pinned interval has elapsed, the ordinary thresholds apply).
    if let Some(cutoff) = policy.audio.cutoff(now_ms) {
        let pinned_cutoff = policy.pinned_audio.cutoff(now_ms);
        let expired = select_ids(
            tx,
            "SELECT t.id FROM takes t
             WHERE t.audio_state IN ('sealed', 'partial') AND t.accepted_at_ms <= ?1
               AND t.state != 'capturing' AND t.output_state != 'pending'
               AND (t.pinned_at_ms IS NULL OR (?2 IS NOT NULL AND t.accepted_at_ms <= ?2))
               AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.take_id = t.id
                               AND j.state IN ('running', 'paused'))
               AND NOT EXISTS (SELECT 1 FROM bench_corpus_snapshot_items i
                               JOIN bench_runs r ON r.snapshot_id = i.snapshot_id
                               WHERE i.take_id = t.id
                                 AND r.status IN ('queued', 'running', 'paused'))
             ORDER BY t.accepted_at_ms, t.id LIMIT ?3",
            params![cutoff, pinned_cutoff, limit],
        )?;
        let expired_len = expired.len() as u32;
        let mut audio_done = 0u32;
        for take in expired {
            if leases.holds(take, now) {
                leases.request_expiry(take);
                report.held_by_lease.push(take);
                continue;
            }
            let id = take.to_string();
            tx.execute(
                "UPDATE takes SET audio_state = 'gone', revision = revision + 1,
                                  updated_at_ms = ?2
                 WHERE id = ?1 AND audio_state IN ('sealed', 'partial')",
                params![id, now_ms],
            )?;
            // Rule 3: expiry retires pending replay of this audio in the same transaction.
            tx.execute(
                "UPDATE jobs SET state = 'cancelled', error_code = 'audio_expired',
                                 revision = revision + 1, updated_at_ms = ?2
                 WHERE take_id = ?1 AND kind = 'rerun' AND state = 'queued'",
                params![id, now_ms],
            )?;
            queue_purge(tx, PurgeKind::Audio, take, now_ms)?;
            report.audio_expired.push(take);
            audio_done += 1;
        }
        report.more |= expired_len == limit && audio_done > 0;
    }

    // Text expiry (02b rule 4): purge transcript versions, delivery payloads/receipts,
    // held overrides, search rows, suggestion observations, linked drafts and affected
    // bench runs, leaving the take row with `text_purged_at_ms` set. Bench-pinned takes
    // keep text forever (13 §3.3.4).
    if let Some(cutoff) = policy.text.cutoff(now_ms) {
        let expired = select_ids(
            tx,
            "SELECT t.id FROM takes t
             WHERE t.text_purged_at_ms IS NULL AND t.accepted_at_ms <= ?1
               AND t.state != 'capturing' AND t.output_state != 'pending'
               AND t.pinned_at_ms IS NULL
               AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.take_id = t.id
                               AND j.state IN ('running', 'paused'))
               AND NOT EXISTS (SELECT 1 FROM bench_corpus_snapshot_items i
                               JOIN bench_runs r ON r.snapshot_id = i.snapshot_id
                               WHERE i.take_id = t.id
                                 AND r.status IN ('queued', 'running', 'paused'))
             ORDER BY t.accepted_at_ms, t.id LIMIT ?2",
            params![cutoff, limit],
        )?;
        let expired_len = expired.len() as u32;
        for take in expired {
            purge_take_text(tx, take, now_ms)?;
            report.text_expired.push(take);
        }
        report.more |= expired_len == limit && !report.text_expired.is_empty();
    }
    Ok(report)
}

/// Drops bench runs, snapshots, corpus references, linked drafts and orphaned suggestions
/// tied to `take_id` (shared by full delete and text-only expiry, 02b rule 4).
fn purge_derived_for_take(tx: &Transaction<'_>, id: &str) -> Result<Vec<String>, StoreError> {
    let runs = select_strings(
        tx,
        "SELECT r.run_id FROM bench_runs r
         JOIN bench_corpus_snapshot_items i ON i.snapshot_id = r.snapshot_id
         WHERE i.take_id = ?1
         UNION
         SELECT a.run_id FROM bench_attempts a
         JOIN bench_take_results x ON x.attempt_id = a.attempt_id
         WHERE x.take_id = ?1",
        id,
    )?;
    let snapshots = select_strings(
        tx,
        "SELECT DISTINCT snapshot_id FROM bench_corpus_snapshot_items WHERE take_id = ?1",
        id,
    )?;
    let suggestions = select_strings(
        tx,
        "SELECT DISTINCT suggestion_id FROM suggestion_observations WHERE take_id = ?1",
        id,
    )?;
    for run in &runs {
        tx.execute(
            "DELETE FROM entity_revisions WHERE kind = 'bench_run' AND entity_id = ?1",
            [run],
        )?;
        tx.execute("DELETE FROM bench_runs WHERE run_id = ?1", [run])?;
    }
    for snapshot in &snapshots {
        tx.execute(
            "DELETE FROM bench_corpus_snapshots WHERE snapshot_id = ?1
               AND NOT EXISTS (SELECT 1 FROM bench_runs WHERE snapshot_id = ?1)",
            [snapshot],
        )?;
    }
    // Linked drafts, including mixed-source copies (their content can't be separated).
    tx.execute(
        "DELETE FROM drafts WHERE id IN (SELECT draft_id FROM draft_sources WHERE take_id = ?1)",
        [id],
    )?;
    Ok(suggestions)
}

fn cleanup_orphaned_suggestions(
    tx: &Transaction<'_>,
    suggestions: &[String],
) -> Result<(), StoreError> {
    for suggestion in suggestions {
        tx.execute(
            "DELETE FROM vocab_suggestions
             WHERE id = ?1 AND state IN ('collecting', 'pending')
               AND (SELECT count(*) FROM suggestion_observations WHERE suggestion_id = ?1) < 2",
            [suggestion],
        )?;
    }
    Ok(())
}

/// Rule 4 text-only expiry: removes all derived text, receipts, drafts and bench evidence
/// for `take`, retaining the take row and its audio metadata with `text_purged_at_ms` set.
fn purge_take_text(tx: &Transaction<'_>, take: TakeId, now_ms: i64) -> Result<(), StoreError> {
    let id = take.to_string();
    let suggestions = purge_derived_for_take(tx, &id)?;
    tx.execute("DELETE FROM bench_corpus_takes WHERE take_id = ?1", [&id])?;
    tx.execute(
        "DELETE FROM bench_corpus_snapshot_items WHERE take_id = ?1",
        [&id],
    )?;
    tx.execute("DELETE FROM bench_take_results WHERE take_id = ?1", [&id])?;
    tx.execute("DELETE FROM held_overrides WHERE take_id = ?1", [&id])?;
    tx.execute("DELETE FROM delivery_attempts WHERE take_id = ?1", [&id])?;
    tx.execute("DELETE FROM history_search_rows WHERE take_id = ?1", [&id])?;
    tx.execute(
        "DELETE FROM suggestion_observations WHERE take_id = ?1",
        [&id],
    )?;
    tx.execute("DELETE FROM transcript_versions WHERE take_id = ?1", [&id])?;
    tx.execute(
        "UPDATE jobs SET state = 'cancelled', error_code = 'text_expired',
                         revision = revision + 1, updated_at_ms = ?2
         WHERE take_id = ?1 AND state = 'queued'",
        params![id, now_ms],
    )?;
    cleanup_orphaned_suggestions(tx, &suggestions)?;
    tx.execute(
        "UPDATE takes SET text_purged_at_ms = ?2, revision = revision + 1, updated_at_ms = ?2
         WHERE id = ?1 AND text_purged_at_ms IS NULL",
        params![id, now_ms],
    )?;
    Ok(())
}

fn select_ids(
    tx: &Transaction<'_>,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<TakeId>, StoreError> {
    let mut stmt = tx.prepare(sql)?;
    let rows = stmt.query_map(params, |r| r.get::<_, String>(0))?;
    rows.map(|id| crate::recover::parse_id(&id?, TakeId))
        .collect()
}

fn select_strings(tx: &Transaction<'_>, sql: &str, id: &str) -> Result<Vec<String>, StoreError> {
    let mut stmt = tx.prepare(sql)?;
    let rows = stmt.query_map([id], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn queue_purge(
    tx: &Transaction<'_>,
    kind: PurgeKind,
    take: TakeId,
    now_ms: i64,
) -> Result<(), StoreError> {
    tx.execute(
        "INSERT OR IGNORE INTO purge_queue(kind, entity_id, created_at_ms) VALUES (?1, ?2, ?3)",
        params![kind.as_sql(), take.to_string(), now_ms],
    )?;
    Ok(())
}

/// Rule 4 for one Take (explicit delete and cancelled expiry): revoke its leases, drop
/// affected bench runs and snapshots, linked drafts, the row with every derived row
/// (versions, attempts and payloads, search rows, held edits, observations, jobs, by
/// cascade), suggestions left without two observations, and an emptied Dump; then queue
/// the final unlink under the same ID. Delete wins over any pin or lease. Returns false
/// if the take does not exist (already deleted or never written); nothing is recreated.
pub(crate) fn delete_take(
    tx: &Transaction<'_>,
    leases: &mut LeaseTable,
    take: TakeId,
    now_ms: i64,
) -> Result<bool, StoreError> {
    let id = take.to_string();
    let dump: Option<String> = tx
        .query_row("SELECT dump_id FROM takes WHERE id = ?1", [&id], |r| {
            r.get(0)
        })
        .optional()?;
    let Some(dump) = dump else {
        return Ok(false);
    };
    leases.revoke(take);

    let suggestions = purge_derived_for_take(tx, &id)?;
    tx.execute("DELETE FROM takes WHERE id = ?1", [&id])?;
    // 02b: an inbox item needs two distinct observations; accepted terms stay user-authored.
    cleanup_orphaned_suggestions(tx, &suggestions)?;
    // Drop an empty Dump with no drafts.
    tx.execute(
        "DELETE FROM dumps WHERE id = ?1
           AND NOT EXISTS (SELECT 1 FROM takes WHERE dump_id = ?1)
           AND NOT EXISTS (SELECT 1 FROM drafts WHERE dump_id = ?1)",
        [&dump],
    )?;
    queue_purge(tx, PurgeKind::Take, take, now_ms)?;
    Ok(true)
}

/// What one [`RetentionJob::pass`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PassReport {
    pub mark: MarkReport,
    /// Purge keys whose directory is gone and whose key is now marked unlinked.
    pub unlinked: Vec<PurgeKey>,
    /// Purge keys whose unlink failed; they stay queued for the next pass.
    pub unlink_failed: Vec<PurgeKey>,
    /// Dictation became busy; the pass stopped early.
    pub yielded: bool,
    /// More work is waiting (a limit was reached or the pass yielded).
    pub more: bool,
}

impl PassReport {
    pub fn is_empty(&self) -> bool {
        self.mark.audio_expired.is_empty()
            && self.mark.text_expired.is_empty()
            && self.mark.cancelled_deleted.is_empty()
            && self.mark.held_by_lease.is_empty()
            && self.unlinked.is_empty()
            && self.unlink_failed.is_empty()
    }
}

/// Removes the files a purge key names (the agent: `spool::remove_take`). Must be
/// idempotent: an already missing directory is success.
pub type Unlinker = Box<dyn FnMut(PurgeKey) -> std::io::Result<()> + Send>;
/// True while dictation is active or in flight; the job yields.
pub type Busy = Box<dyn Fn() -> bool + Send>;

/// When the job runs (ADR "retention job as built").
#[derive(Clone, Copy, Debug)]
pub struct Schedule {
    /// After startup recovery has finished.
    pub first_delay: Duration,
    /// Between passes while work remains or after a yield.
    pub between_batches: Duration,
    /// Between passes once caught up.
    pub period: Duration,
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            first_delay: Duration::from_secs(5),
            between_batches: Duration::from_secs(1),
            period: Duration::from_secs(3_600),
        }
    }
}

/// The retention job: one thread, bounded passes, never on the release path.
pub struct RetentionJob {
    store: StoreHandle,
    reader: StoreReader,
    unlink: Unlinker,
    busy: Busy,
    wake: RetentionWake,
    pub limit: u32,
}

/// Cuts the job's wait short, so an explicit delete's queued unlink (rule 5) runs within a
/// second instead of at the next hourly pass. `Clone + Send + Sync`; waking is a flag and a
/// condvar notify, never blocking.
#[derive(Clone, Debug, Default)]
pub struct RetentionWake(Arc<(Mutex<bool>, Condvar)>);

impl RetentionWake {
    pub fn wake(&self) {
        let (flag, cv) = &*self.0;
        if let Ok(mut f) = flag.lock() {
            *f = true;
        }
        cv.notify_one();
    }

    /// Sleeps up to `d`, or until woken.
    fn wait(&self, d: Duration) {
        let (flag, cv) = &*self.0;
        let Ok(guard) = flag.lock() else {
            std::thread::sleep(d);
            return;
        };
        if let Ok((mut f, _)) = cv.wait_timeout_while(guard, d, |woken| !*woken) {
            *f = false;
        }
    }
}

impl RetentionJob {
    pub fn new(store: StoreHandle, reader: StoreReader, unlink: Unlinker, busy: Busy) -> Self {
        Self {
            store,
            reader,
            unlink,
            busy,
            wake: RetentionWake::default(),
            limit: PASS_LIMIT,
        }
    }

    /// One bounded pass at wall time `now_ms`: decide, then unlink pending keys (older
    /// crash leftovers included), yielding to dictation before every step.
    /// A handle that starts the next pass now (after an explicit delete).
    pub fn waker(&self) -> RetentionWake {
        self.wake.clone()
    }

    pub fn pass(&mut self, now_ms: i64) -> Result<PassReport, StoreError> {
        let mut report = PassReport::default();
        if (self.busy)() {
            report.yielded = true;
            report.more = true;
            return Ok(report);
        }
        report.mark = self.store.retention_mark(now_ms, self.limit)?;
        let pending = self.reader.pending_purges(self.limit)?;
        let pending_len = pending.len() as u32;
        report.more = report.mark.more;
        for key in pending {
            if (self.busy)() {
                report.yielded = true;
                report.more = true;
                break;
            }
            match (self.unlink)(key) {
                Ok(()) => {
                    self.store.post_blocking(crate::StoreCmd::PurgeUnlinked {
                        key,
                        at_ms: crate::now_ms(),
                    })?;
                    report.unlinked.push(key);
                }
                Err(error) => {
                    tracing::warn!(take = %key.take, ?key.kind, %error, "retention: unlink failed; kept queued");
                    report.unlink_failed.push(key);
                }
            }
        }
        if pending_len == self.limit && !report.unlinked.is_empty() {
            report.more = true;
        }
        self.store.flush_blocking()?;
        Ok(report)
    }

    /// Runs the job on its own thread: waits for `after` (startup recovery) to finish,
    /// then `first_delay`, then passes per `schedule` until the store closes.
    /// `thread_init` sets the thread's class (08: utility QoS for retention).
    pub fn spawn(
        mut self,
        after: Option<std::thread::JoinHandle<()>>,
        schedule: Schedule,
        thread_init: Option<Box<dyn FnOnce() + Send>>,
    ) -> std::io::Result<std::thread::JoinHandle<()>> {
        std::thread::Builder::new()
            .name("parliq-retention".into())
            .spawn(move || {
                if let Some(init) = thread_init {
                    init();
                }
                if let Some(h) = after
                    && h.join().is_err()
                {
                    tracing::warn!("retention: recovery thread panicked; continuing");
                }
                std::thread::sleep(schedule.first_delay);
                loop {
                    let wait = match self.pass(crate::now_ms()) {
                        Ok(r) => {
                            if !r.is_empty() {
                                tracing::info!(
                                    audio_expired = r.mark.audio_expired.len(),
                                    text_expired = r.mark.text_expired.len(),
                                    cancelled_deleted = r.mark.cancelled_deleted.len(),
                                    held_by_lease = r.mark.held_by_lease.len(),
                                    unlinked = r.unlinked.len(),
                                    unlink_failed = r.unlink_failed.len(),
                                    more = r.more,
                                    "retention pass"
                                );
                            }
                            if r.more {
                                schedule.between_batches
                            } else if !r.mark.held_by_lease.is_empty() {
                                Duration::from_secs(60).min(schedule.period)
                            } else {
                                schedule.period
                            }
                        }
                        Err(StoreError::Closed) => {
                            tracing::info!("retention: store closed; stopping");
                            return;
                        }
                        Err(error) => {
                            tracing::warn!(%error, "retention pass failed");
                            schedule.period
                        }
                    };
                    self.wake.wait(wait);
                }
            })
    }
}

impl AudioLeases {
    /// For tests and diagnostics: whether a live lease holds `take` right now.
    pub fn holds(&self, take: TakeId) -> bool {
        self.lock().holds(take, Instant::now())
    }
}
