# 02b · V1 data, settings and IPC

The signed agent is the sole persistent writer. Studio queries and mutates through its typed Unix socket. The separate `parliq-worker` exchanges control and job frames with the agent over private inherited pipes. [Architecture and core types](02-architecture.md) · [Private roots and bundle IDs](08-platform-build.md)

## SQLite and migrations

Store `parliq.db` in the profile's private root. The agent holds the instance lock before opening the DB read-write; it takes it before starting capture, the event tap or the engine, and a second agent for the same profile (or one started while `xtask bench` holds the lock) exits instead of running beside it (2026-11-28 review: two agents would both capture and paste). Use bundled SQLite with JSON and FTS5 enabled. On each connection enable foreign keys, set a bounded busy timeout and enable `secure_delete`. Configure the writer with WAL, `synchronous=NORMAL` and an idle checkpoint policy. Open query connections read-only after migration, with `query_only=ON`. Use only short read transactions. The writer owns transaction boundaries and publishes invalidations after commit. WAL checkpointing, spool flushes and purge work stay off the paste path.

`parliq_store::migrate(&mut Connection)` checks the Parliq SQLite `application_id` (hex `0x50514c51`), current `user_version` and enabled features. For an empty DB, apply the SQL below as `migrations/0001_v1.sql` in an immediate transaction, insert settings revision 1 with its validated defaults and rule revision 1, initialize `store_state`, set `application_id` and `user_version=1`, run `foreign_key_check` and commit. For future upgrades apply ordered embedded migrations one at a time, setting `user_version` in each successful transaction. Refuse foreign DBs, unknown newer versions and inconsistent empty state. On failure roll back and preserve audio files. Only advertise Ready after migration and startup reconciliation have established purge and recovery state.

Integer wall times below are Unix milliseconds. Capture and latency host clocks are independent monotonic nanoseconds. `*_json` holds versioned UTF-8 JSON and a typed codec validates it on insertion and read. Every mutable row revision begins at 1. Persistent IDs and digests use the [Core types](02-architecture.md#core-types) encodings. FK child indexes support purge. Paths are derived from IDs by the agent. `audio_artifact_id` resolves to the take's canonical indexed PCM directory. An unavailable model remains identifiable by ID and digest. Operational tables below are internal store details.

```sql
CREATE TABLE settings_revisions (
    id INTEGER PRIMARY KEY CHECK (id > 0),
    created_at_ms INTEGER NOT NULL,
    format_version INTEGER NOT NULL CHECK (format_version > 0),
    settings_json TEXT NOT NULL CHECK (json_valid(settings_json))
) STRICT;

CREATE TABLE store_state (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    current_settings_id INTEGER NOT NULL REFERENCES settings_revisions(id),
    current_rules_id INTEGER NOT NULL REFERENCES rule_revisions(id),
    commit_revision INTEGER NOT NULL CHECK (commit_revision >= 0)
) STRICT;

CREATE TABLE rule_revisions (
    id INTEGER PRIMARY KEY CHECK (id > 0),
    created_at_ms INTEGER NOT NULL,
    rules_sha256 BLOB NOT NULL CHECK (length(rules_sha256) = 32),
    dictionary_json TEXT NOT NULL CHECK (json_valid(dictionary_json)),
    compiler_version TEXT NOT NULL
) STRICT;

CREATE TABLE terms (
    id INTEGER PRIMARY KEY AUTOINCREMENT CHECK (id BETWEEN 1 AND 4294967295),
    revision INTEGER NOT NULL CHECK (revision > 0),
    canonical TEXT NOT NULL CHECK (length(canonical) > 0),
    typed TEXT,
    sounds_like_json TEXT NOT NULL CHECK (
        json_valid(sounds_like_json) AND json_type(sounds_like_json) = 'array'
        AND json_array_length(sounds_like_json) <= 8),
    keep_case INTEGER NOT NULL CHECK (keep_case IN (0,1)),
    force_risky INTEGER NOT NULL CHECK (force_risky IN (0,1))
) STRICT;

CREATE TABLE user_rules (
    id INTEGER PRIMARY KEY AUTOINCREMENT CHECK (id BETWEEN 1 AND 4294967295),
    revision INTEGER NOT NULL CHECK (revision > 0),
    from_text TEXT NOT NULL CHECK (length(from_text) > 0),
    to_text TEXT NOT NULL
) STRICT;

CREATE TABLE model_registry (
    model_id TEXT NOT NULL,
    model_sha256 BLOB NOT NULL CHECK (length(model_sha256) = 32),
    location TEXT NOT NULL CHECK (location IN ('catalog','custom')),
    state TEXT NOT NULL CHECK (state IN
        ('available','downloading','paused','verifying','compiling','ready','failed','removed')),
    revision INTEGER NOT NULL CHECK (revision > 0),
    manifest_json TEXT NOT NULL CHECK (json_valid(manifest_json)),
    verification_json TEXT CHECK (verification_json IS NULL OR json_valid(verification_json)),
    downloaded_bytes INTEGER NOT NULL DEFAULT 0 CHECK (downloaded_bytes >= 0),
    last_error_code TEXT,
    last_changed_at_ms INTEGER NOT NULL,
    PRIMARY KEY (model_id, model_sha256)
) STRICT;

CREATE TABLE dumps (
    id TEXT PRIMARY KEY NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    revision INTEGER NOT NULL CHECK (revision > 0),
    next_ordinal INTEGER NOT NULL DEFAULT 0 CHECK (next_ordinal >= 0),
    target_bundle_id TEXT,
    target_display_name TEXT
) STRICT;
CREATE INDEX dump_order ON dumps(updated_at_ms DESC, id DESC);

CREATE TABLE takes (
    id TEXT PRIMARY KEY NOT NULL,
    dump_id TEXT NOT NULL REFERENCES dumps(id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL CHECK (ordinal >= 0),
    revision INTEGER NOT NULL CHECK (revision > 0),
    accepted_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN
        ('capturing','pending','complete','partial','cancelled','silent')),
    capture_reason TEXT,
    output_state TEXT NOT NULL CHECK (output_state IN
        ('pending','empty','inserted','unconfirmed','failed','draft','cancelled')),
    settings_revision_id INTEGER NOT NULL REFERENCES settings_revisions(id),
    rule_revision_id INTEGER NOT NULL REFERENCES rule_revisions(id),
    resolved_settings_json TEXT NOT NULL CHECK (json_valid(resolved_settings_json)),
    model_id TEXT,
    model_sha256 BLOB CHECK (length(model_sha256) = 32),
    checkpoint_format INTEGER NOT NULL DEFAULT 1 CHECK (checkpoint_format > 0),
    audio_artifact_id TEXT NOT NULL UNIQUE,
    audio_state TEXT NOT NULL CHECK (audio_state IN ('open','sealed','partial','gone')),
    canonical_sample_count INTEGER CHECK (canonical_sample_count >= 0),
    key_down_host_ns INTEGER NOT NULL CHECK (key_down_host_ns >= 0),
    key_up_host_ns INTEGER CHECK (key_up_host_ns >= key_down_host_ns),
    key_up_sample INTEGER CHECK (key_up_sample >= 0),
    fence_sample INTEGER CHECK (fence_sample >= 0),
    audio_sha256 BLOB CHECK (length(audio_sha256) = 32),
    capture_start TEXT CHECK (capture_start IN ('warm','cold')),
    start_coverage TEXT CHECK (start_coverage IN ('full','partial')),
    start_uncovered_us INTEGER CHECK (start_uncovered_us >= 0),
    start_coverage_cause TEXT CHECK (start_coverage_cause IN
        ('cold','ring_gap','stale_epoch','delayed_arm','unknown')),
    sample_ready_us INTEGER,
    ready_cue_us INTEGER,
    onset_clip_suspected INTEGER NOT NULL DEFAULT 0 CHECK (onset_clip_suspected IN (0,1)),
    onset_evidence TEXT CHECK (onset_evidence IN ('early_gate','early_first_word')),
    timing_json TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(timing_json)),
    pinned_at_ms INTEGER,
    text_purged_at_ms INTEGER,
    UNIQUE (dump_id, ordinal),
    UNIQUE (id, audio_artifact_id),
    FOREIGN KEY (model_id, model_sha256) REFERENCES model_registry(model_id, model_sha256),
    CHECK ((model_id IS NULL) = (model_sha256 IS NULL)),
    CHECK (audio_state != 'sealed' OR
        (audio_sha256 IS NOT NULL AND canonical_sample_count IS NOT NULL)),
    CHECK ((start_coverage IS NULL) = (start_uncovered_us IS NULL)),
    CHECK (start_coverage IS NOT 'full' OR start_uncovered_us = 0),
    -- R2c: coverage is mandatory once audio exists or the take is finished
    CHECK (state IN ('capturing','cancelled','silent') OR audio_state = 'open'
        OR start_coverage IS NOT NULL),
    CHECK (audio_state != 'sealed' OR start_coverage IS NOT NULL),
    CHECK ((start_coverage = 'partial') = (start_coverage_cause IS NOT NULL)),
    CHECK ((onset_clip_suspected = 1) = (onset_evidence IS NOT NULL)),
    CHECK (onset_clip_suspected = 0 OR capture_start = 'cold')
) STRICT;
CREATE INDEX take_model ON takes(model_id, model_sha256);
CREATE INDEX take_retention ON takes(accepted_at_ms, id);
CREATE TABLE transcript_versions (
    id TEXT PRIMARY KEY NOT NULL,
    take_id TEXT NOT NULL REFERENCES takes(id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL CHECK (ordinal >= 0),
    purpose TEXT NOT NULL CHECK (purpose IN
        ('original','rerun','cleanup_rerun','kept','held_override')),
    parent_id TEXT REFERENCES transcript_versions(id) ON DELETE SET NULL,
    created_at_ms INTEGER NOT NULL,
    settings_revision_id INTEGER NOT NULL REFERENCES settings_revisions(id),
    rule_revision_id INTEGER NOT NULL REFERENCES rule_revisions(id),
    resolved_settings_json TEXT NOT NULL CHECK (json_valid(resolved_settings_json)),
    model_id TEXT NOT NULL,
    model_sha256 BLOB NOT NULL CHECK (length(model_sha256) = 32),
    raw_text TEXT NOT NULL,
    raw_transcript_json TEXT NOT NULL CHECK (json_valid(raw_transcript_json)),
    clean_text TEXT NOT NULL,
    clean_record_json TEXT NOT NULL CHECK (json_valid(clean_record_json)),
    kept_text TEXT,
    reviewed_at_ms INTEGER,
    reviewed_text_sha256 BLOB CHECK (length(reviewed_text_sha256) = 32),
    reviewed_audio_sha256 BLOB CHECK (length(reviewed_audio_sha256) = 32),
    timing_json TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(timing_json)),
    UNIQUE (take_id, ordinal),
    UNIQUE (take_id, id),
    FOREIGN KEY (model_id, model_sha256) REFERENCES model_registry(model_id, model_sha256),
    CHECK ((reviewed_at_ms IS NULL) = (reviewed_text_sha256 IS NULL)),
    CHECK ((reviewed_at_ms IS NULL) = (reviewed_audio_sha256 IS NULL)),
    CHECK (reviewed_at_ms IS NULL OR kept_text IS NOT NULL)
) STRICT;
CREATE INDEX transcript_parent ON transcript_versions(parent_id);
CREATE INDEX transcript_model ON transcript_versions(model_id, model_sha256);
CREATE UNIQUE INDEX take_original ON transcript_versions(take_id) WHERE purpose = 'original';

CREATE TABLE drafts (
    id TEXT PRIMARY KEY NOT NULL,
    dump_id TEXT REFERENCES dumps(id) ON DELETE CASCADE,
    head_revision INTEGER NOT NULL CHECK (head_revision > 0),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    discarded_at_ms INTEGER,
    sent_at_ms INTEGER,
    reason TEXT NOT NULL,
    target_bundle_id TEXT,
    target_display_name TEXT
) STRICT;
CREATE INDEX draft_dump ON drafts(dump_id);

CREATE TABLE draft_revisions (
    draft_id TEXT NOT NULL REFERENCES drafts(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL CHECK (revision > 0),
    created_at_ms INTEGER NOT NULL,
    text TEXT NOT NULL,
    text_sha256 BLOB NOT NULL CHECK (length(text_sha256) = 32),
    selection_start_utf16 INTEGER NOT NULL CHECK (selection_start_utf16 >= 0),
    selection_end_utf16 INTEGER NOT NULL CHECK (selection_end_utf16 >= selection_start_utf16),
    PRIMARY KEY (draft_id, revision)
) STRICT;

CREATE TABLE draft_sources (
    draft_id TEXT NOT NULL REFERENCES drafts(id) ON DELETE CASCADE,
    take_id TEXT NOT NULL REFERENCES takes(id) ON DELETE CASCADE,
    PRIMARY KEY (draft_id, take_id)
) STRICT;
CREATE INDEX draft_source_take ON draft_sources(take_id);

CREATE TABLE delivery_attempts (
    id TEXT PRIMARY KEY NOT NULL,
    take_id TEXT REFERENCES takes(id) ON DELETE CASCADE,
    transcript_version_id TEXT REFERENCES transcript_versions(id) ON DELETE SET NULL,
    draft_id TEXT REFERENCES drafts(id) ON DELETE CASCADE,
    draft_revision INTEGER,
    created_at_ms INTEGER NOT NULL,
    source TEXT NOT NULL CHECK (source IN ('automatic','paste_last','send','history','recovery')),
    outcome TEXT CHECK (outcome IN ('inserted','unconfirmed','failed','draft')),
    evidence TEXT CHECK (evidence IN
        ('exact_text','caret_and_selection','dispatch_only','observed_mismatch',
         'crash_uncertain','not_dispatched')),
    clipboard TEXT CHECK (clipboard IN ('unchanged','restored','superseded','restore_failed')),
    target_bundle_id TEXT,
    target_display_name TEXT,
    route TEXT CHECK (route IN
        ('to_pid','hid','send_input','virtual_keyboard','input_method','portal','xtest')),
    input_source_id TEXT,
    payload TEXT,
    payload_sha256 BLOB CHECK (length(payload_sha256) = 32),
    reason TEXT,
    trace_json TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(trace_json)),
    CHECK (take_id IS NOT NULL OR draft_id IS NOT NULL),
    CHECK (transcript_version_id IS NULL OR take_id IS NOT NULL),
    CHECK (draft_revision IS NULL OR (draft_id IS NOT NULL AND draft_revision > 0)),
    CHECK ((payload IS NULL) = (payload_sha256 IS NULL)),
    CHECK ((outcome IS NULL) = (evidence IS NULL)),
    CHECK (payload IS NOT NULL OR
        (outcome IS 'unconfirmed' AND evidence IS 'crash_uncertain'))
) STRICT;
CREATE INDEX attempt_take ON delivery_attempts(take_id, created_at_ms DESC);
CREATE INDEX attempt_draft ON delivery_attempts(draft_id);
CREATE INDEX attempt_version ON delivery_attempts(transcript_version_id);
CREATE UNIQUE INDEX take_automatic_attempt ON delivery_attempts(take_id) WHERE source = 'automatic';
CREATE UNIQUE INDEX take_recovery_attempt ON delivery_attempts(take_id) WHERE source = 'recovery';

CREATE TABLE held_overrides (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    take_id TEXT NOT NULL REFERENCES takes(id) ON DELETE CASCADE,
    transcript_version_id TEXT NOT NULL,
    result_version_id TEXT REFERENCES transcript_versions(id) ON DELETE SET NULL,
    draft_id TEXT REFERENCES drafts(id) ON DELETE SET NULL,
    draft_revision INTEGER,
    patch_id INTEGER NOT NULL CHECK (patch_id BETWEEN 0 AND 65535),
    rule_id TEXT NOT NULL,
    held_by_json TEXT NOT NULL CHECK (json_valid(held_by_json)),
    action TEXT NOT NULL CHECK (action IN ('copy','editor','new_draft','dismiss')),
    created_at_ms INTEGER NOT NULL,
    FOREIGN KEY (take_id, transcript_version_id)
        REFERENCES transcript_versions(take_id, id) ON DELETE CASCADE
) STRICT;
CREATE INDEX held_override_source ON held_overrides(take_id, transcript_version_id);
CREATE INDEX held_override_result ON held_overrides(result_version_id);
CREATE INDEX held_override_draft ON held_overrides(draft_id);

CREATE TABLE vocab_suggestions (
    id TEXT PRIMARY KEY NOT NULL,
    revision INTEGER NOT NULL CHECK (revision > 0),
    heard_text TEXT NOT NULL,
    proposed_text TEXT NOT NULL,
    pair_key TEXT NOT NULL UNIQUE,
    state TEXT NOT NULL CHECK (state IN ('collecting','pending','accepted','rejected')),
    term_id INTEGER REFERENCES terms(id) ON DELETE SET NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX suggestion_term ON vocab_suggestions(term_id);

CREATE TABLE suggestion_observations (
    id TEXT PRIMARY KEY NOT NULL,
    suggestion_id TEXT NOT NULL REFERENCES vocab_suggestions(id) ON DELETE CASCADE,
    take_id TEXT REFERENCES takes(id) ON DELETE CASCADE,
    draft_id TEXT REFERENCES drafts(id) ON DELETE CASCADE,
    source TEXT NOT NULL CHECK (source IN ('editor_diff','history_edit','correction_watch')),
    observation_key TEXT NOT NULL UNIQUE,
    created_at_ms INTEGER NOT NULL,
    CHECK (take_id IS NOT NULL OR draft_id IS NOT NULL)
) STRICT;
CREATE INDEX suggestion_observation_group ON suggestion_observations(suggestion_id);
CREATE INDEX suggestion_observation_take ON suggestion_observations(take_id);
CREATE INDEX suggestion_observation_draft ON suggestion_observations(draft_id);

CREATE TABLE history_search_rows (
    id INTEGER PRIMARY KEY,
    take_id TEXT NOT NULL REFERENCES takes(id) ON DELETE CASCADE,
    raw_text TEXT NOT NULL,
    final_text TEXT NOT NULL,
    terms_text TEXT NOT NULL
) STRICT;
CREATE INDEX search_take ON history_search_rows(take_id);
CREATE VIRTUAL TABLE history_search USING fts5(
    raw_text, final_text, terms_text, content='history_search_rows', content_rowid='id',
    tokenize='unicode61'
);
INSERT INTO history_search(history_search, rank) VALUES('secure-delete', 1);
CREATE TRIGGER history_search_insert AFTER INSERT ON history_search_rows BEGIN
    INSERT INTO history_search(rowid, raw_text, final_text, terms_text)
    VALUES(new.id, new.raw_text, new.final_text, new.terms_text);
END;
CREATE TRIGGER history_search_delete AFTER DELETE ON history_search_rows BEGIN
    INSERT INTO history_search(history_search, rowid, raw_text, final_text, terms_text)
    VALUES('delete', old.id, old.raw_text, old.final_text, old.terms_text);
END;
CREATE TRIGGER history_search_update AFTER UPDATE ON history_search_rows BEGIN
    INSERT INTO history_search(history_search, rowid, raw_text, final_text, terms_text)
    VALUES('delete', old.id, old.raw_text, old.final_text, old.terms_text);
    INSERT INTO history_search(rowid, raw_text, final_text, terms_text)
    VALUES(new.id, new.raw_text, new.final_text, new.terms_text);
END;

CREATE TABLE entity_revisions (
    kind TEXT NOT NULL CHECK (kind IN ('bench_run','bench_corpus')),
    entity_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision > 0),
    PRIMARY KEY (kind, entity_id)
) STRICT;

CREATE TABLE jobs (
    id TEXT PRIMARY KEY NOT NULL,
    take_id TEXT REFERENCES takes(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL CHECK (revision > 0),
    kind TEXT NOT NULL CHECK (kind IN ('rerun','recover_cancelled','retention','model_action')),
    state TEXT NOT NULL CHECK (state IN ('queued','running','paused','ready','failed','cancelled')),
    input_json TEXT NOT NULL CHECK (json_valid(input_json)),
    result_id TEXT,
    error_code TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX job_take ON jobs(take_id);

CREATE TABLE operation_receipts (
    request_id TEXT PRIMARY KEY NOT NULL,
    payload_sha256 BLOB NOT NULL CHECK (length(payload_sha256) = 32),
    status_code TEXT NOT NULL,
    result_id TEXT,
    result_revision INTEGER,
    created_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX operation_age ON operation_receipts(created_at_ms);

CREATE TABLE purge_queue (
    kind TEXT NOT NULL CHECK (kind IN ('take','audio','bench_cache','draft_cache')),
    entity_id TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    unlinked_at_ms INTEGER,
    PRIMARY KEY (kind, entity_id)
) STRICT;
```

The onset columns persist the core `OnsetReport` (02) under 03's coverage test and onset detector. All times are signed i64 µs from the physical press.
- `capture_start` is NULL until ingress resolves the epoch.
- `start_coverage` and `start_uncovered_us` record coverage, never an inference. `partial` means a cold start, a warm ring gap, a stale epoch or a delayed Arm. `start_uncovered_us` is the gap from the press to the first trustworthy sample, and it's 0 exactly when the pre-roll covers the press.
- `sample_ready_us` is when ingress saw the first trustworthy sample.
- `ready_cue_us` is when the renderer presented the first `listening` frame. It's NULL if the take ended before `listening` was shown. Budgets and gates in 10 use this column, never `sample_ready_us`. The two columns are signed, because a covered warm press can have its sample time before the press.
- `start_coverage_cause` persists the `CoverageCause` (02) of a `partial` take: `cold`, `ring_gap`, `stale_epoch`, `delayed_arm`, or `unknown` when recovery finds no coverage evidence (R2c). Recovery of a take whose coverage was never written stores `partial` + `unknown` with `start_uncovered_us` = 0 and shows `✂?`; it never stores `full` by default.
- Coverage is **mandatory** once audio is sealed or the take reaches `pending`, `complete` or `partial` (CHECKs above). A completed take with NULL coverage is rejected by the schema (contract check 9).
- Every `partial` take shows the small ash `✂?` glyph on the HUD outcome line and the History badge `✂?`. A partial take is never unmarked. It is not a separate `◆` item.
- `onset_clip_suspected = 1` with `onset_evidence` (`early_gate` | `early_first_word`, the core `OnsetEvidence`) is the stronger acoustic evidence, cold starts only. It drives the ember `◆ start may be cut` copy, both during the take and on the outcome line, where it outranks `◆ N kept as said` (13). Neither column ever changes the transcript.

Take row states (as `parliq-store` writes them, ADR-042): `capturing` from acceptance; `TakeClosed` moves it to `pending` (fenced), `partial` (interrupted), `cancelled` (output `cancelled`) or `silent` (output `empty`); sealing a `pending` take makes it `complete`. Output moves from `pending` exactly once: the automatic attempt's outcome, `empty`, or `draft` when a draft is saved for it (`failed` → `draft` too). A settled output is never rewritten, so `unconfirmed` never becomes `draft`. Paste Last picks the newest of: a live draft's head revision, or a take's latest version (kept, else clean text) that is `pending`/`complete`, settled to `inserted`/`unconfirmed`/`failed`/`draft`, not represented by a draft, not text-purged and without a `recovery` attempt. Empty text never qualifies.

`delivery_attempts.route` persists the route actually used: the portable `PasteRoute` kind from 06. `to_pid`/`hid` are macOS, `send_input` is Windows, `virtual_keyboard`, `input_method` and `portal` are Wayland, and `xtest` is X11. A new route is a migration that widens the CHECK.

Seed `rule_revisions.id=1` using the compiled empty vocabulary and add default rule metadata in the same bootstrap transaction. Startup `migrate` must use a bundled SQLite new enough for the FTS5 secure-delete option. Retain a History display/search row per current Take version and per associated draft as needed. For a standalone draft provide an independent search over draft heads. Refresh derived search rows in the same writer transaction as their sources. Query raw/final text using bound FTS tokens, app and badge filters and current vocabulary expansions. Group hits by Dump. Fetch details and attempts separately.

## Bench schema

The Labs SQL block below is copied verbatim from the round E handoff in 09. It is part of `0001_v1.sql`, executed after the core DDL in the same transaction. This block stores digests as hex text, and uses named built-in/custom corpus keys which resolve to immutable snapshot IDs for each admitted run. A frozen external item uses the packaged/local fixture registry and carries no History take reference. History-backed items are verified against the Take's artifact ID (resolved by Take ID), canonical extent and digest, and the exact reviewed transcript version.

```sql
CREATE TABLE bench_corpora (
    corpus_id           TEXT PRIMARY KEY NOT NULL,          -- e.g. "pinned", "golden", "term-free-guard", "cleanup-full", "cleanup-fast"
    name                TEXT NOT NULL,
    description         TEXT NOT NULL DEFAULT '',
    kind                TEXT NOT NULL              -- 'pinned' | 'golden' | 'external' | 'text_only'
                        CHECK (kind IN ('pinned', 'golden', 'external', 'text_only')),
    created_at_ms       INTEGER NOT NULL,
    updated_at_ms       INTEGER NOT NULL
);

-- Mutable live membership for History-backed corpora (frozen into a snapshot at BenchRun start).
CREATE TABLE bench_corpus_takes (
    corpus_id               TEXT NOT NULL REFERENCES bench_corpora(corpus_id) ON DELETE CASCADE,
    take_id                 TEXT NOT NULL REFERENCES takes(id) ON DELETE CASCADE,
    reference_version_id    TEXT,                  -- References transcript_versions(id) if reviewed
    reference_text          TEXT NOT NULL,
    reference_reviewed_at_ms INTEGER,              -- Non-NULL iff explicitly verified against audio
    expected_terms_json     TEXT NOT NULL DEFAULT '[]',
    tags_json               TEXT NOT NULL DEFAULT '[]',
    added_at_ms             INTEGER NOT NULL,
    PRIMARY KEY (corpus_id, take_id)
);

-- Immutable versioned snapshot of an ordered corpus captured when a BenchRun is created.
CREATE TABLE bench_corpus_snapshots (
    snapshot_id         TEXT PRIMARY KEY NOT NULL,          -- ULID
    corpus_id           TEXT NOT NULL REFERENCES bench_corpora(corpus_id),
    snapshot_sha256     TEXT NOT NULL,             -- SHA-256 of sorted (ordinal, audio_sha256, reference_text)
    item_count          INTEGER NOT NULL,
    total_audio_sec     REAL NOT NULL,
    created_at_ms       INTEGER NOT NULL
);

CREATE TABLE bench_corpus_snapshot_items (
    snapshot_id             TEXT NOT NULL REFERENCES bench_corpus_snapshots(snapshot_id) ON DELETE CASCADE,
    ordinal                 INTEGER NOT NULL,      -- 0..item_count-1 deterministic replay order
    take_id                 TEXT REFERENCES takes(id) ON DELETE CASCADE,
    external_asset_id       TEXT,                  -- Non-NULL for non-History clips (e.g. term-free-guard)
    audio_sha256            TEXT NOT NULL,         -- Canonical PCM SHA-256 (or '' for text_only)
    audio_samples           INTEGER NOT NULL,      -- Exact 16 kHz sample count [0, fence_sample)
    key_up_offset_ms        REAL,                  -- Offset of physical key-up from clip start (NULL if offline/text_only)
    key_up_offset_kind      TEXT NOT NULL DEFAULT 'none'
                            CHECK (key_up_offset_kind IN ('recorded', 'synthetic_end', 'none')),
    reference_version_id    TEXT,
    reference_text          TEXT NOT NULL,
    reference_reviewed_at_ms INTEGER,
    expected_terms_json     TEXT NOT NULL DEFAULT '[]',
    tags_json               TEXT NOT NULL DEFAULT '[]',
    PRIMARY KEY (snapshot_id, ordinal),
    CHECK (take_id IS NOT NULL OR external_asset_id IS NOT NULL)
);

-- Versioned run grouping: one multi-candidate comparison run over one frozen corpus snapshot.
CREATE TABLE bench_runs (
    run_id                  TEXT PRIMARY KEY NOT NULL,      -- ULID
    created_at_ms           INTEGER NOT NULL,
    completed_at_ms         INTEGER,
    snapshot_id             TEXT NOT NULL REFERENCES bench_corpus_snapshots(snapshot_id),
    replay_mode             TEXT NOT NULL CHECK (replay_mode IN ('offline', 'paced_stream', 'cleanup_ab')),
    timing_mode             TEXT NOT NULL CHECK (timing_mode IN ('background', 'interactive')),
    passes_k                INTEGER NOT NULL CHECK (passes_k >= 1),
    alternating_block_size  INTEGER NOT NULL DEFAULT 5,
    env_stamp_json          TEXT NOT NULL,         -- macOS ver, chip, git_sha, ac_power, thermal_state, host_cpu_pct
    status                  TEXT NOT NULL
                            CHECK (status IN ('queued', 'running', 'paused', 'completed', 'partial', 'failed', 'cancelled'))
);

-- Per-candidate execution attempt inside a bench_run (fresh parliq-worker PID per candidate).
CREATE TABLE bench_attempts (
    attempt_id          TEXT PRIMARY KEY NOT NULL,          -- ULID
    run_id              TEXT NOT NULL REFERENCES bench_runs(run_id) ON DELETE CASCADE,
    candidate_ordinal   INTEGER NOT NULL,
    model_id            TEXT NOT NULL,
    model_sha256        TEXT NOT NULL,
    adapter_id          TEXT NOT NULL,
    backend             TEXT NOT NULL,             -- 'coreml-ane' | 'transcribe-cpp' | 'ort' | 'apple-speech' | 'cleanup-only'
    cleanup_style       TEXT NOT NULL CHECK (cleanup_style IN ('off', 'verbatim', 'light', 'as_i_type')),
    cleanup_config_json TEXT NOT NULL,             -- Exact frozen CleanConfig snapshot
    vocab_enabled       INTEGER NOT NULL CHECK (vocab_enabled IN (0, 1)),
    vocab_revision      INTEGER NOT NULL,
    vocab_sha256        TEXT NOT NULL,
    worker_pid          INTEGER,
    status              TEXT NOT NULL
                        CHECK (status IN ('queued', 'running', 'paused', 'completed', 'failed', 'cancelled')),
    completed_passes    INTEGER NOT NULL DEFAULT 0,
    scorecard_json      TEXT,                      -- NULL until attempt completes
    error_tail          TEXT,                      -- Up to 4 KiB stderr tail on failure
    started_at_ms       INTEGER,
    completed_at_ms     INTEGER,
    UNIQUE (run_id, candidate_ordinal)
);

-- Idempotent per-item, per-pass checkpoint & scored result.
-- Deleting a take from History cascades here, purging all derived per-take text.
CREATE TABLE bench_take_results (
    attempt_id              TEXT NOT NULL REFERENCES bench_attempts(attempt_id) ON DELETE CASCADE,
    snapshot_ordinal        INTEGER NOT NULL,
    take_id                 TEXT REFERENCES takes(id) ON DELETE CASCADE,
    external_asset_id       TEXT,
    pass_index              INTEGER NOT NULL,      -- 0..passes_k-1 (warmup pass is never stored here)
    raw_text                TEXT NOT NULL,
    cleaned_text            TEXT NOT NULL,
    patches_json            TEXT NOT NULL,         -- Serialized applied + held_back patches
    ref_word_count          INTEGER NOT NULL,
    class_a_ref_count       INTEGER NOT NULL,
    wer                     REAL,                  -- NULL if ref_word_count == 0
    cwer                    REAL,                  -- NULL if class_a_ref_count == 0
    ner_score               REAL,                  -- NULL if ref_word_count == 0
    raw_penalty             REAL NOT NULL,         -- Weighted errors on raw_text vs reference_text
    clean_penalty           REAL NOT NULL,         -- Weighted errors on cleaned_text vs reference_text
    cleanup_delta           REAL NOT NULL,         -- clean_penalty - raw_penalty (<0 improvement, >0 cleanup error)
    negation_errors         INTEGER NOT NULL,
    number_errors           INTEGER NOT NULL,
    term_hits               INTEGER NOT NULL,
    term_expected           INTEGER NOT NULL,
    false_term_inserts      INTEGER NOT NULL,
    held_back_patches       INTEGER NOT NULL,
    total_proposed_patches  INTEGER NOT NULL,
    take_had_holdback       INTEGER NOT NULL CHECK (take_had_holdback IN (0, 1)),
    sim_keyup_to_text_ms    REAL,                  -- Simulated key-up/fence -> finalized text; NULL when inapplicable (text_only, offline without key-up)
    encode_ms               REAL,                  -- NULL when no audio was encoded (cleanup A/B)
    decode_ms               REAL,                  -- NULL when no audio was decoded
    rescore_ms              REAL,                  -- NULL when rescoring was not enabled
    cleanup_ms              REAL,                  -- NULL when the candidate runs with cleanup off
    rtf                     REAL,                  -- Audio real-time factor; NULL for text_only
    fallback_reason         TEXT,
    completed_at_ms         INTEGER NOT NULL,
    PRIMARY KEY (attempt_id, snapshot_ordinal, pass_index),
    CHECK (take_id IS NOT NULL OR external_asset_id IS NOT NULL)
);

CREATE INDEX idx_bench_snapshot_items_take ON bench_corpus_snapshot_items(take_id) WHERE take_id IS NOT NULL;
CREATE INDEX idx_bench_take_results_take ON bench_take_results(take_id) WHERE take_id IS NOT NULL;
CREATE INDEX idx_bench_attempts_run ON bench_attempts(run_id, candidate_ordinal);
```

Group one run into per-candidate attempts and idempotent result units (attempt ID, snapshot ordinal, pass index). Freeze the entire input set at admission in one writer transaction. Verify reviewed reference revision and audio digest under a lease. A bench attempt records the effective model/config, adapter and scorer version. A new process for each measured candidate isolates lifetime peaks. A result commits once per work unit and is accepted only with its current lease, matching its attempt, snapshot ordinal and source identity. Repeat delivery of the accepted result acknowledges the existing row. A stale or different result for that key fails closed. Save the exact effective engine/vocabulary config and scorer version in the typed config/environment JSON. Resume by querying missing units. The run and corpus row revision is the latest store commit revision affecting the entity, using `entity_revisions`. Terminal run/candidate summaries derive from committed results. Aggregates use only measured (non-NULL) values and report cohort counts (`n measured / n total`) per metric. A NULL is never averaged as 0. Every bench `TEXT PRIMARY KEY` carries an explicit `NOT NULL`, because SQLite accepts NULL in a non-STRICT rowid table's TEXT primary key. [Labs metrics and replay](09-labs.md)

## Settings and precedence

A settings revision is immutable. Initialize one complete v1 record. A validated change compiles outside main and performs a compare-and-set on the current revision in the writer transaction. Publish the saved snapshot to the coordinator after commit. Store the rule revision separately, materialize both current pointers for each new admission, and retain revisions while referenced. Changing vocabulary writes the normalized terms/rules and inserts one complete rule snapshot in the same transaction. Deleting a term or rule from the current library affects future acquisitions. Historical snapshots remain available for reproducible cleanup until their last reference is removed. `rules_sha256` covers canonical serialized terms/rules and the compiler/common-word policy version.

| Group | Frozen settings and initial defaults |
| --- | --- |
| Input | `talk_key` = bare Right Option, passing through, `gesture` = hold plus double-tap latch, `hold_ms` = 300, `double_tap_ms` = 350, `max_latch_ms` = 900,000. On Windows/Linux (M7/M8) `talk_key` defaults to bare Right Ctrl, because Right Alt is AltGr on the user's Belgian AZERTY layout. Exact key identity is physical key code and required sided modifier mask. Release policy comes from 06 and 03. |
| Audio | `device` = system default with built-in preference for Bluetooth input, `channel` = auto from route geometry, `warm_window` = `120s` (`off` / `120s` / `always`; `always` keeps the input unit running while the session is unlocked). Serialized as **`audio.warm_window`**, the only name. While the active input transport is Bluetooth, the effective value is `off`, the stored choice is kept, and Settings says so. An abandoned press never starts the window. Warm samples go only to the in-memory pre-roll ring. Resolve route/epoch and warm state at admission. [Onset and warm window](03-audio.md) |
| Engine | `daily_model` = nullable verified model ID + digest, selected in onboarding, `language` = auto/optional locale, `engine_profile` = selected manifest's qualified daily profile, `vocabulary_bias` = enabled where qualified. Bootstrap and adapter specifics are in 04. `warm_dwell_ms` = 180,000, options 1/3/5/10/30 min or Keep Hot. Warn/Critical override dwell. |
| Output | `destination` = paste; `realtime_visible` = false; `sounds` = `off` (optional `stop_and_cancel` after capture closure); `copy_unconfirmed` = false (an explicitly enabled Copy action happens only after the lease, independent of outcome and current clipboard ownership). No output settings change encoding cadence. |
| Cleanup | `default_style` = Light, `per_app_style` = As I type for initial exact bundle IDs, `stages` = S2–S8 enabled subject to selected style and locale, `show_held_badge` = true. `lists` (serialized `cleanup.lists`) = `off` / `labels` / `labels+commands`, defaulting per style: Light → `labels+commands`, As I type → `labels`, Verbatim → `off`. A saved explicit value overrides the style default. Trigger rules are owned by 07 §S5L. `clean_profile` records the complete validated `CleanConfig` from 07 with a version. S0/S1/S9 and guard requirements are determined by 07. |
| Labs | `correction_watch`, `words_on_screen`, `phrase_repair_r3` = false. Run input includes an immutable profile, candidate, device mode, cleanup/rule config and replay mode. Bench quiet resume begins after the daily lease releases and runs for 5 s without a pending press. |
| Retention | Confirmed by the user (ADR-020): `audio` = 30 days, `text` = forever, `pinned_audio` = forever. Each supports 30/90/180/365 days or forever. Unrecovered cancelled takes expire at 24 h. Active unresolved work uses the lease/recovery policy below. |

```rust
pub struct SettingsV1 {
    pub input: InputSettings,
    pub audio: AudioSettings,       // serialized key prefix `audio.` (e.g. `audio.warm_window`)
    pub engine: EngineSettings,
    pub output: OutputSettings,
    pub cleanup: CleanupSettings,
    pub labs: LabsSettings,
    pub retention: RetentionSettings,
}
pub struct ResolvedTakeSettings {
    pub settings_revision: SettingsRevision,
    pub rules_revision: u64,
    pub rules_sha256: Sha256,
    pub target_bundle_id: Option<String>,
    pub input: InputSettings,
    pub capture: FrozenCapture,
    pub model: Option<ModelKey>,
    pub model_manifest_sha256: Option<Sha256>,
    pub engine_profile_id: Option<String>,
    pub engine_config_sha256: Option<Sha256>,
    pub vocabulary_projection_sha256: Option<Sha256>,
    pub language: Option<String>,
    pub style: OutputStyle,
    pub clean_profile: CleanConfig,
    pub output: OutputSettings,
}
```

The seven settings field types hold their respective rows in the table (`AudioSettings` is the Audio row), with integer millisecond durations, typed option/enums and a map from exact bundle ID to OutputStyle. Serialize the model/dwell/retention choices as typed options with explicit Keep Hot/Forever discriminants rather than sentinel times. `FrozenCapture` records the capture policy and exact device geometry once resolved by ingress. If hardware resolution is asynchronous, retain the admission policy with the Take and append the observed epoch metadata; route callbacks do not replace the policy. Policy retention and display-only settings are ignored by the inference adapter.

Default bundle rules are exact matches for `com.mitchellh.ghostty`, `com.apple.Terminal`, `com.googlecode.iterm2`, `com.t3tools.t3code` (verified in the installed Nightly bundle), `com.openai.chat` and `com.anthropic.claudefordesktop` (check the latter two against installed builds in the onboarding fixture). The UI can add a verified frontmost bundle ID with one action. Never infer a rule by display name or shared bundle-ID prefix. A rule may override the default style only. Explicit per-Take style from the menu and explicit rerun or bench config take precedence, followed by saved exact app rule and the global style. Resolve values at physical down (or explicit noncapturing job admission) into `ResolvedTakeSettings`: revision IDs, target bundle ID, effective capture/gesture, model/manifest/config digests, language, vocabulary projection/rule digest, cleanup style/profile and destination defaults. Freeze this value and a compiled rules pointer before audio/model work. Store it in the Take, Spool metadata and each new transcript version. Target-native handles and volatile session identities remain process-local.

HUD ED is an explicit live destination override until the one-shot dispatch grant is consumed. It also updates the next-Take default via a settings revision. The stored receipt/draft records the resolved destination at output. RT is a live subscriber state plus the next default, so its toggle changes visibility only and cannot change a Take's outputs. A field change does not look up custom styles again on an automatic path. Refresh caret context only where 06 says it is safe. History reruns name their settings source (original or current plus explicit overrides). Replaying exact original behavior uses original frozen config, rules, model digest and canonical extent. S9 is target-dependent. A standalone rerun does not reuse an old app's live caret.

## Transcript and draft revisions

One Dump has ordered member Takes. Assign ordinals monotonically within the writer transaction. Never reuse a removed ordinal. A verified continuation from 06 can add a Take. A grouped editor session explicitly adds source Takes as well. Validate a continuation's Dump still exists at commit and create a new Dump when an old one was deleted. Take ID identifies audio, onset report, settings, model and timestamps. Dump ID identifies the History row. Delete and pin requests explicitly state Take or Dump scope. Pinning a Dump pins the members selected in that action.

- Store raw result, exact normalized `Transcript`, 07’s owned `CleanRecord` including provenance and guard trace, cleaned bytes, optional user-kept bytes and timing together as immutable revisions. Apply/Dismiss references a transcript version and exact `PatchId` from its immutable `CleanRecord`. `held_overrides.held_by_json` records the guard, protected kind or rule refusal, and `draft_revision` records the editor revision checked for the action when applicable. A user-kept edit creates a new version or draft and never edits the old dispatch receipt.
- Keep the original and at most five additional unpinned derived versions per Take, ordered by monotonic version ordinal. Version-linked approved references and active reader leases may pin a revision while in use. A bench corpus snapshots exact reference bytes, hash and revision before eviction is permitted, and a selected gold reference stays protected until explicitly deselected. Limits apply to rerun slots; Studio labels separately protected references. Exact delivery bytes/evidence live in the attempt row even if a derived revision ages out. Do not alter immutable ancestor contents when clearing a removed parent link. A kept reference becomes gold only after the user reviews it against the exact audio digest and explicitly marks it verified. Correcting text alone is insufficient.
- The agent owns draft text and stores it in SQLite. Autosave appends a draft revision after each inserted Take and within 2 s of the last edit. The draft head and source links commit together. A draft's native editor has a content epoch and a selection epoch for immediate in-memory S9 context. Compare draft ID, durable head and both live editor epochs before applying a delayed local edit, dictation insert or explicit held override. A held edit targeting stale editor text opens a new draft only on the user's explicit action. A direct Copy is explicit and uses the ordered clipboard owner. Preserve the original Take and log `held_overrides` as explicit override/dismissal evidence rather than a verified guard error.
- Keep the current and four previous autosaved draft snapshots plus any exact revision selected by a pending Send lease. Strip stale revisions off the interactive path. The editor's Rune `TextArea` handles in-memory undo as its own operation history. Preview is invisible to text, selection, Undo and the autosave stream. Discard is an undoable tombstone for 5 s, after which it follows the purge rules. Explicit Send uses the exact text saved for the chosen head and creates a new delivery attempt. Store its text SHA and originating head even after evicting that draft snapshot.
- Bound accepted authoritative text to 1 MiB UTF-8 per version or draft, each single IPC edit to 64 KiB of inserted UTF-8, and patch/word reads to paged batches. Client can stage a multi-frame replacement with contiguous proof of size/digest and atomically commit the chosen head. Report a typed size error and preserve the last revision. Chunked text reads preserve UTF-8 boundaries. User drafts without source audio can be saved independently.
- Pair suggestions use current 07 folding. Require at least two distinct valid source observations before offering an inbox item. Correction watch is limited to an eligible verified receipt. History and editor diff evidence dedupe by source revision and pair. A suggestion acceptance transaction explicitly adds/edits a term and marks the item accepted. A purge removes derived evidence and recomputes or removes the suggestion. Deliberately taught vocabulary remains user-authored.

## Recovery and retention

Apply these rules on the store owner. Use revision compare-and-set and validate source existence, generation, media state and leases again at commit. If a competing edit won, return its current revision with `Conflict`. If delete or expiry won, return `Gone` or `AudioExpired`. Revoke pending automatic delivery for an affected Take before granting native dispatch. If the post is already in progress, accept that the external side effect may complete and suppress later persistence for the deleted source. A later autosave, stale worker result or replay completion cannot resurrect purged data.

1. On startup index valid accepted Spool prefixes by the same Take and Dump IDs and verify persisted seal digests. Recover unresolved accepted records conservatively. If possible-post evidence lacks a final receipt or no surviving record proves a definite no-post path for an accepted Take, record `Unconfirmed/CrashUncertain`; exact payload can be absent. A known no-post case can enter draft/review. A possible-post take keeps its `Unconfirmed` output, and its recovered text can be saved as a separate new draft linked through `draft_sources`, which Paste Last offers with `may_duplicate` (ADR-050; `StoreCmd::TakeRecovered` marks a spool Take whose row was lost). Recovery and rerun never grant automatic output. The volatile attempt slot prevents double post during one agent instance. After a crash, even a missing SQLite attempt row cannot authorize a retry. Incomplete Spool reconciliation honors queued purge keys and never recreates a tombstoned row. [Spool recovery](03-audio.md#spool-layout-and-durability) · [Delivery outcomes](06-delivery.md#verification-and-outcome)
2. Read leases bind a connection/job, take and artifact/revision, exact extent and digest, deadline and revocation epoch. Acquire under a live metadata check. Audio leases give owner-mediated bounded sample reads. Playback, editor views, worker reads and exports release leases on close/return/error. Renewable playback leases expire if the client stalls or disconnects. Readers must drop cached pages on tombstone invalidation, including audio already fetched by UI. The store never waits on a UI process to finish a purge.
3. A pin or text edit and maintenance decision serialize in the writer. Calculate deadlines from `accepted_at_ms` and current retention settings, with acknowledgement before expiring audio referenced by active accepted capture/recovery. Unrecovered cancelled Takes expire after 24 h. Keep unsealed/recoverable partial work visible until the active lease closes and startup recovery resolves it. A running bench holds bounded renewable read leases. Audio-only expiry requests drain/cancellation before releasing an active lease and withholding renewal. Once released, expiry marks audio gone and retires pending replay in the writer transaction. Text, outcomes and completed scorecards remain subject to their independent text policy. A pinned Take keeps its selected reviewed reference while pinned; explicit delete wins over any pin. Once the selected pinned interval has elapsed, apply the ordinary thresholds. Wall-clock jumps must not expire an active lease, which uses monotonic time.
4. Delete Take, delete Dump, cancelled expiry and text expiry transactionally remove affected transcript versions, dispatch payloads, receipts, held edits, search rows and suggestion observations. Recompute affected suggestions. Remove linked draft revisions including mixed-source copies when source content cannot be separated; the confirmation identifies affected linked drafts/bench runs. A SQLite audio tombstone/queued unlink survives partial file deletion. Clear associated entity revision rows for purged runs. Delete jobs and pending output linked to affected Take IDs as well. Text-only expiry can retain audio metadata and a silent playback row with a `text_purged_at_ms` marker; any future transcription uses fresh explicit user intent. Full delete removes the row and enqueues final unlink under the same ID. Drop empty Dumps with no drafts. Delete drafts similarly and clear their caches. Explicit deletion or text expiry invalidates affected frozen corpus snapshots and purges the derived per-take bench results and aggregates/caches. The transaction chooses affected run IDs before deleting source rows and drops the entire affected run where an aggregate might otherwise retain derived evidence.
5. Revoke active worker leases, stop playback/exports, and close managed file handles before unlinking. Complete filesystem work outside the write transaction, with idempotent queue resumption. Cached managed exports carry a run/lease link and are purged too. User-saved copies already exported outside the private root remain under the user's control. Clear cached FTS entries and run the off-path SQLite WAL checkpoint/truncate when possible after purge; no guarantee extends to OS backups, snapshots or an open process's old memory. Atomically rebuild active indexes and derived caches only from live rows. Tombstone IDs remain non-reusable and prevent late writers or startup discovery from resurrecting records.
6. A committed acknowledged mutation is visible on reconnect. A save or receipt lost before WAL recovery can be absent, so the user-visible guarantee is the last surviving committed revision and recoverable checkpoint. Never block a post on an SQLite commit or file synchronization. The clipboard stage has no durable old-board snapshot. When persistence fails, expose which bytes remain in memory and whether the source or receipt could be recovered.

**As built (M4, ADR-063 "retention job as built", `parliq_store::retention`, migration `0002_retention.sql`).**
- *Decide, then unlink.* `StoreHandle::retention_mark` runs in the writer, in one immediate transaction, while it holds the audio lease table's lock, and it commits before releasing that lock. It reads `retention` from the current settings revision independently of other settings groups (failing safe to `Forever` when a field is unreadable so a corrupt or newer setting never expires user data), selects at most 32 takes by `accepted_at_ms`, marks their audio `gone` (row, text, attempts and search rows kept) and queues a `purge_queue` `audio` key in the same commit. When `retention.text` is bounded, it also purges derived text, attempts, held overrides, search rows, suggestion observations, linked drafts and affected bench runs for aged unpinned takes, setting `text_purged_at_ms`. `RetentionJob::pass` then removes each pending key's `takes/<TakeId>/` with `spool::remove_take` and marks the key unlinked with `StoreCmd::PurgeUnlinked`. A crash at any point leaves the key pending, and the next pass finishes it.
- *Held, not expired:* audio still `open`, a take still `capturing` or with output `pending` (recovery resolves it first), a pin inside `pinned_audio`, a live in-memory lease, a `running`/`paused` job, or a snapshot take of a `queued`/`running`/`paused` bench run. A live lease gets renewal withheld, so the holder drains and the next pass expires the audio. Expiry cancels `queued` re-run jobs of that take (`audio_expired`).
- *Leases* (`Store::leases()`, `AudioLeases::lease_audio/check/renew/release`) live in memory with monotonic deadlines of at most 120 s. Acquisition checks committed metadata under the same lock, so it can never interleave with a retention decision: it returns `AudioExpired` after expiry and `Gone` after a delete.
- *Delete* (`StoreCmd::DeleteTake`; also unrecovered cancelled takes after 24 h) revokes the take's leases, drops affected bench runs (with their `entity_revisions`), invalidated snapshots, linked drafts (mixed-source ones included), the row and its cascades, suggestions left with fewer than two observations, and an emptied Dump. It then queues a `take` key. `StoreCmd::SetPin` sets or clears `pinned_at_ms`. Both return `NotFound` for a deleted take.
- *Tombstones:* `purge_queue` rows stay after the unlink. The `take_tombstone_guard` trigger refuses any `INSERT` of a tombstoned take ID (`StoreError::Gone`), and `audio_gone_guard` refuses moving `audio_state` off `gone`. Startup spool recovery skips tombstoned takes (`StoreReader::tombstoned`).
- *Scheduling:* the agent's `parliq-retention` thread runs at utility QoS. It waits for the startup recovery thread to finish, then 5 s, then runs a pass every hour, or every 1 s while a pass reports more work. Before every step it yields to the coordinator's busy flag (a take active or in flight), so no retention I/O or writer transaction overlaps dictation.
- *Not built yet:* revocation of playback handles beyond the lease flag, and purging user-exported files outside the private root (never managed). Built since: text expiry (`retention.text`), `Tombstoned` (Studio drops the take, or only its playback WAV for an audio tombstone), and Labs export lease revocation on source deletion.

## Studio IPC

Transport and peer authentication come from the platform `IpcTransport` (02). `parliq-ipc` is the codec only. On macOS the profile-scoped Unix stream socket is owner-only and accepts the current UID, verified with `getpeereid`. M7 uses a per-user named pipe with an owner-only DACL and a client token check, and M8 uses a Unix socket with `SO_PEERCRED`. The framing below is identical on every transport. One frame is a 32-bit big-endian body length and exactly one UTF-8 JSON value. Reject zero and lengths above 256 KiB before allocation, malformed or invalid UTF-8 JSON, handshake timeouts and excess outstanding requests. Initial limit is 16 outstanding requests per connection, query page limit 50 and data chunks ≤64 KiB before encoding. Every encoded response must also fit the frame, so use smaller pages when records are large. Separate bounded queues carry replies and coalescible notifications. Disconnect a slow client before affecting owner work.

Use `serde` tagged snake-case JSON for the enums below (`#[serde(tag = "type", content = "data", rename_all = "snake_case")]`), snake-case fields and enums, ULID strings and fixed lowercase hex digests as specified in 02. Binary PCM and staging chunks use padded RFC 4648 base64. The first client frame is `Hello { major: u16, minor: u16, client: ClientKind, nonce: String }`, with nonce length ≤64 bytes. The server responds `Welcome { major, minor, nonce, instance_id, commit_revision, status_revision, capabilities }` or an `Error` and closes. Start at 1.0 and negotiate the highest common minor of the shared major. Optional fields with documented defaults may be added in a minor. A new required capability or incompatible encoding needs version negotiation. `ClientKind` is Studio, Xtask or Ctl. It selects presentation/protocol capabilities and does not assert authority beyond the user peer check.

**Control edges (Linux, M8).** A `Ctl` client (`parliq ctl down|up`) connects, completes the same handshake, sends exactly one `{ "request_id": ULID, "request": { "type": "control_edge", "data": ControlEdge } }` and reads one reply before exiting. `ControlEdge { epoch: String /* instance_id from Welcome */, kind: "down" | "up", seq: u64, cli_monotonic_ns: u64, source: "bind" | "portal" | "harness" }`. `harness` is accepted only by dev bundles built with the `dev-harness` feature (macOS from M1, for `cargo xtask e2e`); release bundles neither advertise the capability nor accept the source. Replies: `Accepted { gesture: Option<GestureId> }`, `StaleEpoch`, `Duplicate`, or `Ambiguous` (the pair was cancelled). Control edges are process-local effects: never deduplicated across instances, never retried automatically. Ordering, pairing and the lost-release timeout are owned by [06 §Linux control edges](06-delivery.md).

After handshake, a request is `{ "request_id": ULID, "request": IpcRequest }`. A reply is `{ "request_id": ULID, "response": IpcResponse }`. An unsolicited event is `{ "event": IpcEvent }`. A mutating request includes the expected entity revision where applicable. Persist its ID, canonical request digest and bounded result locator in the same transaction as accepted durable work. Repeat with the same ID and digest returns the same accepted work or terminal summary. A different digest using that ID returns `DuplicateId`. Old IDs outside the 7-day initial retry window are rejected before mutation. Drop expired dedupe rows after that window, enforce a bounded clock skew, and use the agent-issued status instance on reconnect. Clipboard, permission prompts, UI and explicit re-delivery are process-local effects. Cache their result by request ID in the current instance and never automatically retry them across disconnect, timeout or restart. A new post requires renewed explicit user intent in the agent.

```rust
pub enum IpcRequest {
    GetStatus,
    Subscribe { after_status_revision: Option<u64>, topics: Vec<Topic> },
    OpenStudio { tab: StudioTab },
    AckNavigation { ticket: u64 },
    ListInputDevices,
    ListModels { page: Page },
    ModelAction { model: ModelKey, expected: u64, action: ModelAction },
    SelectDailyModel { model: ModelKey, expected: SettingsRevision },
    OpenModelImportPicker,
    GetSettings,
    UpdateSettings { expected: SettingsRevision, patch: SettingsPatch },
    PermissionAction { capability: PermissionCapability, action: PermissionAction },
    StartMicTest { device: DeviceSelection },
    StopMicTest { lease: LeaseId },
    ListHistory { query: HistoryQuery, page: Page },
    GetDump { dump: DumpId, page: Page },
    GetTake { take: TakeId, page: Page },
    ListTranscriptVersions { take: TakeId, page: Page },
    ReadText { source: TextSource, offset: u32, limit: u32 },
    ReadTranscript { version: TranscriptVersionId, view: TranscriptView, page: Page },
    SetPin { entity: HistoryEntity, expected: u64, pinned: bool },
    PreviewDelete { entity: HistoryEntity },
    DeleteHistory { entity: HistoryEntity, expected: u64, impact: Sha256 },
    CleanUpNow { expected: SettingsRevision },
    AcquireAudio { take: TakeId },
    ReadAudio { lease: LeaseId, start: SampleIndex, frames: u32 },
    ReadWaveform { lease: LeaseId, start: SampleIndex, bins: u32 },
    ReleaseLease { lease: LeaseId },
    Rerun { take: TakeId, expected: u64, spec: RerunSpec },
    SaveKept { take: TakeId, expected: u64, base: TranscriptVersionId, text: TextEdit },
    VerifyReference { take: TakeId, expected: u64, version: TranscriptVersionId, audio: Sha256 },
    ResolveHeld { version: TranscriptVersionId, expected: u64, patch: PatchId, action: HeldAction },
    RecoverCancelled { take: TakeId, expected: u64 },
    OpenFromHistory { source: TextSource, action: HistoryOpenAction },
    ListDrafts { page: Page },
    GetDraft { draft: DraftId },
    CreateDraft { source: Option<TextSource> },
    SaveDraft { draft: DraftId, expected_head: u64, text: TextEdit, selection_utf16: Range<u32> },
    DiscardDraft { draft: DraftId, expected_head: u64 },
    UndoDiscard { draft: DraftId, expected_head: u64 },
    DraftAction { draft: DraftId, expected_head: u64, action: DraftAction },
    BeginTextUpload { length: u32, digest: Sha256 },
    AppendTextUpload { lease: LeaseId, offset: u32, utf8: String },
    ListVocabulary { page: Page },
    EditVocabulary { expected_rules: u64, edit: VocabularyEdit },
    ListSuggestions { page: Page },
    ResolveSuggestion { suggestion: SuggestionId, expected: u64, action: SuggestionAction },
    TestCleanup { text: String, style: OutputStyle, proposed_edit: Option<VocabularyEdit> },
    TeachPreview { edit: VocabularyEdit, expected_rules: u64, page: Page },
    ListBenchCorpora { page: Page },
    SaveBenchCorpus { spec: CorpusEdit },
    ListBenchRuns { page: Page },
    StartBench { spec: BenchSpec },
    GetBenchRun { run: BenchRunId, page: Page },
    GetBenchResults { attempt: BenchAttemptId, page: Page },
    ControlBench { run: BenchRunId, expected: u64, action: BenchAction },
    ExportBench { run: BenchRunId, expected: u64, format: ExportFormat },
    ReadExport { lease: LeaseId, offset: u64, limit: u32 },
    GetJob { job: JobId },
    CancelJob { job: JobId, expected: u64 },
    GetDiagnostics,
}
pub enum IpcResponse {
    Status(StatusSnapshot),
    Subscribed { status_revision: u64, commit_revision: u64 },
    Ack { entity: Option<EntityRef>, revision: Option<u64> },
    Devices(Vec<InputDeviceView>),
    Models(PageOf<ModelView>),
    Settings { revision: SettingsRevision, rules_revision: u64, settings: SettingsV1 },
    Permissions(PermissionSnapshot),
    MicTest { lease: LeaseId },
    History(PageOf<HistoryRow>),
    Dump { view: DumpView, takes: PageOf<TakeSummary> },
    Take { view: TakeView, deliveries: PageOf<AttemptView> },
    TranscriptVersions(PageOf<TranscriptVersionView>),
    TextChunk { offset: u32, utf8: String, next_offset: Option<u32>, digest: Sha256 },
    TranscriptPage(PageOf<TranscriptItem>),
    DeletePreview(DeleteImpact),
    AudioLease { lease: LeaseId, artifact: AudioArtifactId, end: SampleIndex, digest: Sha256 },
    AudioChunk { start: SampleIndex, frames: u32, pcm_s16le_base64: String, end: bool },
    Waveform { start: SampleIndex, samples_per_bin: u32, peak: Vec<u16> },
    Drafts(PageOf<DraftView>),
    Draft(DraftView),
    Upload { lease: LeaseId, next_offset: u32 },
    Vocabulary(PageOf<VocabularyEntry>),
    VocabularySaved { rules_revision: u64, warnings: Vec<RulesWarning> },
    Suggestions(PageOf<SuggestionView>),
    CleanupTest(CleanupTestView),
    TeachPreview { matches: u64, changes: PageOf<TeachChange>, warnings: Vec<RulesWarning> },
    Corpora(PageOf<CorpusView>),
    BenchRuns(PageOf<BenchRunSummary>),
    BenchAccepted { run: BenchRunId },
    BenchRun { run: BenchRunView, attempts: PageOf<BenchAttemptView> },
    BenchResults(PageOf<BenchTakeResultView>),
    ExportLease { lease: LeaseId, suggested_name: String, length: u64, digest: Sha256 },
    ExportChunk { offset: u64, bytes_base64: String, next_offset: Option<u64> },
    Job(JobView),
    Diagnostics(DiagnosticsView),
    Error { code: ErrorCode, current_revision: Option<u64>, message: String },
}
pub enum IpcEvent {
    StatusChanged { status_revision: u64, delta: StatusDelta },
    TakeCommitted { commit_revision: u64, dump: DumpId, take: TakeId, take_revision: u64 },
    StoreChanged { commit_revision: u64, topics: Vec<Topic> },
    Tombstoned { commit_revision: u64, entity: EntityRef, scope: PurgeScope },
    Navigate { ticket: u64, tab: StudioTab },
    PermissionChanged { status_revision: u64, snapshot: PermissionSnapshot },
    MicMeter { lease: LeaseId, peak: u16, rms: u16 },
    ModelProgress { status_revision: u64, model: ModelKey, state: ModelProgressView },
    BenchProgress { status_revision: u64, run: BenchRunId, state: BenchProgressView },
    JobChanged { status_revision: u64, job: JobView },
    Resnapshot { status_revision: u64, commit_revision: u64 },
}

pub enum ErrorCode {
    VersionMismatch, Malformed, TooLarge, Unauthorized, Busy, Timeout, Unsupported,
    InvalidArgument, Missing, Gone, AudioExpired, Conflict, DuplicateId, ExpiredRequest,
    LeaseRevoked, PermissionDenied, ModelUnavailable, Precondition, ReadOnly, Io,
}
pub enum Topic { Status, History, Drafts, Settings, Vocabulary, Models, Permissions, Bench, Jobs }
pub enum StudioTab { History, Vocabulary, Labs, Settings, Onboarding, About }
pub enum PermissionCapability { Microphone, Ax, Listen, ActiveTap, Post }
pub enum PermissionAction { Probe, Request, OpenSettings, Repair }
pub enum ModelAction { Download, Pause, Resume, Verify, Delete }
pub enum BenchAction { Pause, Resume, Cancel, RetryFailed }
pub enum ExportFormat { Csv, Markdown }
pub enum HistoryEntity { Take(TakeId), Dump(DumpId) }
pub enum PurgeScope { Audio, Text, Entity }
pub enum TextSource {
    Raw(TranscriptVersionId), Clean(TranscriptVersionId), Kept(TranscriptVersionId),
    Delivery(DeliveryAttemptId), Draft { draft: DraftId, revision: u64 },
}
pub enum TranscriptView { Words, Applied, HeldBack, Suggestions, Report }
pub enum HistoryOpenAction { OpenDraft, ChooseDestination, Play, Copy }
pub enum DraftAction { FocusEditor, ChooseDestination, Send, Copy }
pub enum HeldAction {
    Dismiss, Copy, NewDraft,
    Editor { draft: DraftId, expected_head: u64, content_epoch: u64, selection_epoch: u64 },
}
pub enum TextEdit {
    Inline(String),
    Splice { source: TextSource, start_byte: u32, end_byte: u32, utf8: String },
    Upload(LeaseId),
}
pub enum VocabularyEdit {
    AddTerm(NewTerm), UpdateTerm(TermSpec), DeleteTerm(TermId),
    AddRule { from: String, to: String }, UpdateRule(UserRuleSpec), DeleteRule(UserRuleId),
}
pub enum SuggestionAction { Accept(VocabularyEdit), Reject }
pub struct Page { pub cursor: Option<String>, pub limit: u16 }
pub struct PageOf<T> { pub items: Vec<T>, pub next_cursor: Option<String>, pub commit_revision: u64 }
pub struct ModelKey { pub id: ModelId, pub sha256: Sha256 }
pub struct HistoryQuery {
    pub text: String,
    pub app_bundle_id: Option<String>,
    pub badges: Vec<HistoryBadge>,
}
pub enum HistoryBadge { Held, Draft, Pinned, Edited, Cancelled, Unconfirmed }
pub enum RerunKind { Speech, CleanupOnly }
pub enum SettingsBasis { Original, Current }
pub struct RerunSpec {
    pub kind: RerunKind,
    pub basis: SettingsBasis,
    pub source_version: Option<TranscriptVersionId>,
    pub model: Option<ModelKey>,
    pub style: Option<OutputStyle>,
}
pub struct CorpusEdit {
    pub corpus: Option<BenchCorpusId>,
    pub expected_version: Option<u64>,
    pub name: String,
    pub entries: Vec<CorpusEntry>,
}
pub struct CorpusEntry {
    pub take: TakeId,
    pub reference: TranscriptVersionId,
    pub expected_terms: Vec<String>,
    pub tags: Vec<String>,
}
pub enum EntityRef {
    Take(TakeId), Dump(DumpId), Draft(DraftId), Model(ModelKey),
    BenchRun(BenchRunId), Job(JobId), Suggestion(SuggestionId), Corpus(BenchCorpusId),
    Transcript(TranscriptVersionId), Delivery(DeliveryAttemptId),
}
```

**Served as of M4 (onboarding and Settings):** `PermissionAction` (every action answers the full `PermissionSnapshot`; `Probe` reuses a probe younger than 900 ms; `Repair` is `Unsupported`), `ListInputDevices` (`selected` from `audio.device`), `ListModels` (the compiled-in catalogue, one page, each `ModelView` with registry `availability` and the list `revision`) and `ModelAction` (`Download` and `Verify`; `expected` is that revision; progress as `ModelProgress`). `GrantState` is `granted | denied | not_asked | restricted | unknown`; AX, listen and post read `not_asked` until the agent has asked in this instance (ADR in 15).

**Served from the M4 leftovers (ADR-098..102):** `ModelAction` also serves `Pause` (answers `Ack`; the job then ends with `ModelProgress` stage `paused`, `completed_bytes` = the bytes kept on disk; `Precondition` when the model isn't downloading; it ignores `expected`, since it acts on the running job), `Resume` (a `Download` that continues the prefix) and `Delete` (answers the additive `ModelDeleted { model, freed_bytes }`; `Precondition` for the daily model, `Busy` while it downloads or a bench runs, `Missing` when nothing is installed). `ModelStage` gained `paused`. `StartMicTest { device }` answers `MicTest { lease }` and `StopMicTest { lease }` answers `Ack` (`LeaseRevoked` for a lease this connection doesn't hold); the lease also ends with its connection. While any lease is held, `MicMeter { lease, peak, rms }` (PCM16 magnitudes of the selected channel since the last event) goes to `Topic::Status` subscribers about every 100 ms. The meter follows `audio.device`; `device` is what Studio shows. `PermissionAction::Repair` is served (ADR-101): the bundle-scoped reset of one service, then a new request, answering the snapshot; `Unsupported` for active tap and posting; `Io` with the manual steps when `tccutil` fails. `CapabilityView` gained the additive `repair: RepairHint { service, bundle_id }?` (what a repair resets) and `possibly_stale` is now computed. `TermUsage` (additive) answers `TermUsage { counts: [TermUse { term, takes }] }`, from `history_search_rows.terms_text` (space-separated term ids of the terms that changed the take's latest version; schema 3 backfills it, and History search now matches only `raw_text` and `final_text`). `ImportVocabulary { expected_rules, edits }` (additive, a mutation with a receipt, 1–500 edits) saves the edits as one rule revision and answers `VocabularySaved`. `FrontmostApp` (additive) answers `FrontmostApp { bundle_id, name }`: the regular app owning the frontmost ordinary on-screen window that isn't Parliq's (the app the user was in before Studio), or `Missing`.

**Served for daily use (ADR-106, ADR-107):** `LoginItem { enable: bool? }` (additive) reads the OS's login-item state for the agent's own bundle (`enable` absent) or registers / unregisters it (`SMAppService.mainAppService` on macOS) and answers `LoginItem { state: enabled | off | requires_approval | not_found }`; a failed change answers `Precondition` with the OS's message. Nothing is stored: the OS keeps the registration. `QuitWhenIdle` (additive, any same-user client; `cargo xtask update` uses it) answers `Quitting { busy }` at once; the coordinator then runs the menu's Quit drain (06 Quit) at the end of its first turn with no gesture held and no take in flight or being delivered, and the connection closes when the agent exits.

`SettingsV1` (in `parliq_core::settings`) serializes the named groups and typed fields in the settings table. `SettingsPatch` supplies zero or one replacement per group. Each supplied group is complete and validated. Device selection is `SystemDefault { prefer_non_bluetooth: bool }` or `Explicit { uid: String }`. OutputStyle (a type alias for 07's `Style`), TermSpec, UserRuleSpec and RulesWarning use 07's enums and field shapes. `NewTerm` has the same fields as TermSpec minus the server-assigned ID. `BenchSpec` carries a corpus key and expected revision, ordered candidates (model key or cleanup-only, profile, cleanup settings, vocabulary revision/on-off), replay mode, probe timing mode and pass count. Replay/scorer semantics come from 09. The command validates that its frozen inputs fit admission limits before making a run.

The views below specify the accompanying fields. Fields marked `?` serialize as nullable or omitted when absent. Lists of nested views obey page/frame limits.

| Payload | Fields |
| --- | --- |
| `StatusSnapshot`, `StatusDelta` | status revision, commit revision, agent instance, current gesture/Take?, residency, active model?, output mode, realtime visibility, latest delivery outcome/evidence?, settings revision, permissions, bench summary?, navigation ticket/tab?. A delta supplies only changed groups. |
| `InputDeviceView`, `PermissionSnapshot` | device UID, display name, transport, input channels, availability, selected/default flags. Permissions always include microphone, AX, listen, active tap and post, each with grant state, observed capability, last probe time?, failure reason? and possible-stale flag. |
| `ModelView`, `ModelProgressView` | model key, revision, runtime, languages, byte size, warm footprint?, speed class?, required feature?, availability and registry state. Progress has stage, completed bytes?, total bytes?, bytes per second? and typed error?. |
| `HistoryRow`, `DumpView` | Dump ID, revision, times, app ID/name?, preview line, word/sample counts?, badges and Take count. Dump detail carries the same row metadata. |
| `TakeSummary`, `TakeView` | Take and Dump IDs, ordinal, revision, timestamp, state, artifact ID/state/extent/digest?, current version?, pinned and text-purged state. Detail adds physical release/fence metadata?, settings revision and resolved settings, rules revision, model key?, structured latency intervals and the onset report (warm/cold, ready-cue latency, clip suspected). |
| `AttemptView` | ID, originating revision and draft?, outcome/evidence/clipboard state?, route?, target app?, reason?, payload TextSource?, digest?, monotonic trace fields. |
| `TranscriptVersionView`, `TranscriptItem` | Version ID, Take ID, ordinal, purpose, parent?, created time, model key, settings/rules revision and raw/clean/kept byte counts. Reviewed reference carries audio/text digest and reviewed time. Transcript item is tagged Word(WordToken), Applied(Patch), Held(HeldBack), Suggestion(07 Suggestion) or Report(07 GuardReport). Fetch text through ReadText. |
| `DeleteImpact`, `DraftView` | Selected entity, revisions, digest of resolved dependency IDs and counts for affected drafts, takes and benches. Draft view has draft ID, revision, Dump and source Take IDs, target?, selection, text digest/size, reason and discard/send status. |
| `VocabularyEntry`, `SuggestionView` | Tagged Term or Rule with ID and revision. Suggestion ID, revision, heard/proposed forms, observation count, provenance categories, state and accepted term ID?. |
| `CleanupTestView`, `TeachChange` | Input/action result, bounded cleaned text, patches/held edits/guard trace, style/rule revision and truncation flags. Teach change has Take ID, version and before/after excerpts. |
| `CorpusView`, `BenchRunSummary`, `BenchRunView`, `BenchAttemptView`, `BenchTakeResultView`, `BenchProgressView` | IDs, revisions, names, statuses and compact counts consistent with the bench DDL. Run detail includes frozen config, digest and environment stamp. Attempt detail includes candidate key, scoring version, progress and typed scorecard/error. Per-take result includes attempt, input position, pass and metrics; page excerpts. Progress includes stage, completed/total and pause reason?. [Labs types and metrics](09-labs.md) |
| `JobView`, `DiagnosticsView` | Job ID, revision, typed job kind and stage, progress?, result entity?, error?. Diagnostics include profile/bundle ID, protocol version, probe results, residency, app/worker QoS, bounded recent nontext diagnostics and opaque log export lease?. |

Subscribe returns a revisioned snapshot boundary. The client initially requests GetStatus and re-queries changed store views by typed IDs. Every persisted mutation advances `commit_revision` and relevant row revisions. Status-only transitions advance a separate agent-instance counter. A reconnect, coalescence gap or stale page cursor triggers resnapshot. Keep navigation ticket in snapshot until the active Studio acknowledges it. Bench or mic progress can coalesce without dropping durable work. Use stable keyset cursors bound to fixed query filters, with a stale-view error when a change invalidates cursor semantics. Transcript and export DTOs never contain private filesystem paths.

**As built (M4, ADR-065, ADR-066):** the agent serves `GetStatus`, `Subscribe`, `AckNavigation`, `GetSettings`, `UpdateSettings`, `ListHistory`, `GetTake`, `SetPin`, `PreviewDelete`, `DeleteHistory`, `AcquireAudio`, `ReadAudio`, `ReleaseLease`, `Rerun` and `ResolveHeld`; every other request type above gets `Error { code: Unsupported }` and the connection stays open until its owner adds it. Differences from the list above, all additive or narrower:
- `ListHistory` takes the store's `HistoryFilter` (`text` as words, `app`, `badges` incl. `partial`) and returns take rows (`parliq_core::history::HistoryRow`; one take per Dump until M6b), with the final text cut to a 600-byte preview line so a page of 50 always fits a frame. `GetTake` returns `Take { view }`, the whole `TakeDetail` with its versions, cleanup records and delivery attempts in one frame; an oversized one is a typed `TooLarge` until `ReadText` paging lands.
- `SetPin`, `PreviewDelete` and `DeleteHistory` accept `Take` scope; `Dump` scope is `Unsupported` until append-to-dump. `expected` is the take's row revision; `DeleteHistory` also re-checks the previewed impact digest at commit (`Conflict` when the dependents changed).
- `Rerun` replies once admitted (revision checked, playback-independent `Rerun` audio lease taken) and runs on its own thread; the version arrives as `TakeCommitted`. Its request ID is deduplicated in memory for the agent instance (no durable job row yet). `model` naming another installed model runs in a fresh worker (ADR-110); one that isn't installed is `ModelUnavailable`.
- `ResolveHeld`'s `expected` is the take's revision. `Copy` and `NewDraft` store a `held_override` version (`NewDraft` also opens a draft) and log `held_overrides`; Studio copies the stored text itself. `Dismiss` logs only. `Editor` is `Unsupported` until the floating editor.
- `ListVocabulary`, `EditVocabulary` (ADR-069) and `TeachPreview` are served (ADR "Studio Vocabulary and teach from History"). `TeachPreview` replays the newest 1,000 takes with stored text (latest version's raw transcript, each take's frozen style, lists and stages) through cleanup with the current library and with the edit applied, and pages the takes whose text differs, newest first; `before` is the current library's replay, not the stored text. Two additive fields: the request's `focus: Option<TakeId>` (the taught take, returned whole as the reply's `focus` whether it changes or not) and the reply's `scanned`. Nothing is stored. `TestCleanup` isn't served: 13's test field runs `parliq-clean` in Studio.
- Two requests 02b doesn't list: `SaveStudioState { state }` and `GetStudioState` (13 §3.3.1's tab, selection and query, kept in the agent's memory for its instance).
- Events: a commit that leaves a take row gets `TakeCommitted` with the row revision; a deleted take gets `Tombstoned { scope: entity }`; other commits `StoreChanged`. `Navigate` goes to Studio subscribers only and stays in `StatusSnapshot.navigation` until `AckNavigation`.

ReadAudio returns at most 32,768 samples, capped by the lease fence. ReadWaveform summarizes stored PCM in fixed 250 ms bins from the requested aligned start and returns at most one page of bins. For draft/text upload, bind expiry, total size and content digest to the connection. Append only the next valid contiguous chunk, then consume the upload lease with the final compare-and-set. AcquireAudio or ReadText validates live artifact/source status. Model import opens an agent-owned native file picker and validates a supported manifest/adapter before registry publication. It accepts no arbitrary path through Studio IPC. Explicit client requests that could post only open the corresponding agent interaction; the agent captures and validates a current target and obtains fresh Send intent. Permission repairs also use the signed agent's user-facing flow. [Delivery](06-delivery.md) · [Permissions](08-platform-build.md#permissions-and-degraded-behavior)

## Worker protocol

Spawn the signed `Contents/Helpers/parliq-worker` using two inherited private pipes connected to input/output, with separate bounded diagnostics on stderr. All unrelated descriptors are close-on-exec. Do not inherit Studio listeners, clipboard state or the SQLite writer. The agent owns the PID and closes/reaps the child on lease loss. The worker exits on EOF, failed handshake, lease violation or bounded idle. Use the same frame encoding and size checks as Studio, with a distinct handshake/application role. Startup exchanges `Init { protocol_major, protocol_minor, nonce, role }` and `Ready { protocol_major, protocol_minor, nonce, capabilities }`. Roles are `Bench` or `Daily` (the resident daily worker engine, 04 §5.2; it needs minor 1). Feature compatibility must include the candidate adapter and negotiated schema. Stdout is frame-only.

```rust
pub struct WorkUnit {
    pub job: JobId,
    pub attempt: Option<BenchAttemptId>,
    pub snapshot_ordinal: u32,
    pub pass: u16,
    pub generation: u64,
    pub lease: LeaseId,
}
pub enum WorkerCmd {
    Prepare { job: JobId, model: VerifiedModelInput, config: WorkerConfig },
    Start { unit: WorkUnit, input: WorkInput },
    Samples { unit: WorkUnit, start: SampleIndex, frames: u32, pcm_s16le_base64: String },
    TextInputChunk { unit: WorkUnit, offset: u32, utf8: String },
    EndTextInput { unit: WorkUnit, length: u32, digest: Sha256 },
    EndInput { unit: WorkUnit, fence: ReleaseFence },
    Pause { job: JobId, generation: u64 },
    Resume { job: JobId, generation: u64 },
    Cancel { job: JobId, generation: u64 },
    ResultCommitted { unit: WorkUnit },
    // Daily role (1.1 minor addition):
    TakeBegin { take: TakeId, kind: TakeKind /* dictation | batch */, language: Option<String> },
    TakeSamples { take: TakeId, start: SampleIndex, frames: u32, pcm_s16le_base64: String },
    TakeEnd { take: TakeId, fence: ReleaseFence },
    TakeCancel { take: TakeId },
    Shutdown,
}
pub enum WorkerResp {
    Prepared { job: JobId, load_us: u64, runtime: String }, // runtime: backend build for the scorecard (defaulted, 1.0 minor addition)
    Credit { unit: WorkUnit, frames: u32 },
    Progress { unit: WorkUnit, through: SampleIndex },
    Paused { job: JobId, generation: u64, through: Option<SampleIndex> },
    ResultBegin { unit: WorkUnit, length: u32, digest: Sha256 },
    ResultChunk { unit: WorkUnit, offset: u32, utf8: String },
    ResultEnd { unit: WorkUnit },
    Cancelled { job: JobId, generation: u64 },
    Failed { job: JobId, unit: Option<WorkUnit>, code: WorkerError, detail: String },
    FirstWordTiming { unit: WorkUnit, generation: u64, timing: FirstWordTiming }, // streaming: sent once, independent of preview subscription
    // Daily role (1.1 minor addition):
    TakePreview { take: TakeId, stable: String, tentative: String, stable_through: SampleIndex }, // display only
    TakeResultBegin { take: TakeId, length: u32, digest: Sha256 },
    TakeResultChunk { take: TakeId, offset: u32, utf8: String },
    TakeResultEnd { take: TakeId },
    TakeFailed { take: TakeId, code: WorkerError, detail: String },
    Exiting,
}
pub enum WorkerError {
    Unsupported, Protocol, InvalidInput, ModelLoad, Runtime, Resource, Cancelled,
}
```

`VerifiedModelInput` contains the model key, pinned manifest digest, adapter ID and an agent-resolved immutable verified model root. The agent leases that root through Prepare/execution and acquisition checks digest and registry identity. A child gets no authority to request arbitrary paths. `WorkerConfig` is the versioned candidate runtime, repetition, engine, cleanup and rule configuration; its additive `language?` (BCP 47, absent = the model's default) is every unit's language hint, so a History re-run with another model replays the take with its frozen `ResolvedTakeSettings.language` as the live take had (ADR-112 "replays keep the take's language"; bench passes leave it absent). `WorkInput` has Take/artifact ID, canonical length/digest, capture key-up offset or labeled synthetic offset, replay mode and optional pinned reference inputs. The agent streams bounded canonical ranges in credit-controlled order. Each Samples starts at the exclusive accepted cursor, and end fence matches the admitted extent. Paced jobs honor recorded/effective key-up metadata and feed the canonical tail once. For Cleanup A/B, WorkInput selects immutable raw transcript input instead of PCM and the same bounded framing carries typed JSON chunks. Worker output is a hashed versioned JSON value containing raw Transcript, optional cleanup result, scores and diagnostic samples as defined by the job. Its footprint sample carries the worker's cumulative rusage CPU time (`cpu_ns`) and, on macOS, process-billed energy (`energy_nj`, `ri_energy_nj`), both defaulted minor additions, so Labs attributes CPU and process-billed energy to the candidate without sampling the PID from outside (09 §4.3). Stage at most 32 MiB per result, verify byte length, digest, types and current lease/generation, then accept in one writer transaction and acknowledge `ResultCommitted`. A duplicate reply returns the existing acceptance. Discard staging on error or deletion. A streaming Daily worker sends `FirstWordTiming` (05) once per take, tagged with its unit and generation, as soon as the first word is stable, so 03's onset detector gets it even with no preview subscribed; a stale generation is ignored. A batch unit sends none: the agent derives the timing from the returned transcript, because `finalize` consumes the session (04).

**Daily role (as built, protocol 1.1, ADR-108 "daily worker").** After the handshake the agent sends one `Prepare` (interactive timing, prewarm) and the worker answers `Prepared` once the model is loaded and warm. Each take is `TakeBegin`, contiguous `TakeSamples` from `SampleIndex(0)` (no credit: a live take never waits; the agent batches 100 ms), then `TakeEnd { fence }`; the worker's session generates the manifest lead-in itself and answers with `TakeResultBegin/Chunk/End` carrying a `WorkerResult` (raw `Transcript`, worker timing, footprint, QoS), staged and checked exactly like a unit's result, or `TakeFailed`. `TakeCancel` drops a session. Several takes may be open at once; a failure ends only its take. `TakePreview` is display-only (at most every 160 ms, only when it changed). A daily worker has no idle exit: it ends on `Shutdown` or EOF when the agent's residency parks the model, and the agent never pauses, freezes or Labs-admits it. FirstWordTiming isn't sent yet (batch and segmented sessions have none; the agent derives timing from the transcript).

Normal Labs jobs only admit work when dictation is idle and run at background QoS. Explicit isolated latency timing may use the idle-only override in [08](08-platform-build.md#system-notifications-memory-pressure-and-qos). At a physical press, close bench admission and offer Pause immediately. The worker checks cancellation/pause before every backend call and at chunk or take boundaries, and acknowledges the actual safe point. During dictation, no new bench compute is granted. Limit overlap-eligible paced input units to 1.12 s and validate the initial 40 ms pause grace under live contention. If a call does not reach a safe point during the grace, suspend the owned PID with `SIGSTOP` or terminate it and retry from the last committed unit. As built (M5, ADR-072), the pause is requested through a shareable `WorkerHandle` by the bench guard's own thread, woken lock-free from the coordinator's busy edge, and bench input goes to the worker in `Samples` of at most 1.12 s. A missed grace freezes the worker through `parliq_platform::ProcessSuspend` (`SIGSTOP` on macOS; `NtSuspendProcess` is the M7 seam), signalled under the lock that guards the reap so the PID is always the unreaped child's. The worker holds nothing the agent needs while stopped: it opens no SQLite connection or spool file, and its pipes have their own reader threads on the agent side. A freezable worker is spawned in its own process group, so if the agent dies while it is stopped, the kernel hangs up and continues the orphaned group (`SIGHUP` + `SIGCONT`) and it exits. The worker is thawed (`SIGCONT`) when the quiet interval ends; the pause it never acknowledged is then acknowledged at the next safe point and released by `Resume`. Terminate-and-reap remains the fallback when the stop or the thaw fails, after 60 s frozen, and on Warn/Critical memory pressure. Use a bounded grace before kill, and reap the exact owned PID. Resume the suspended PID only when its lease still matches and the quiet idle interval has passed. Terminate stale suspended children. Suspension/exit reduces worker scheduling and does not guarantee immediate device or daemon release. Run the concurrent fixture and report measured residue. A backend that cannot meet the dictation gate runs only in explicit foreground-only batch mode with dictation admission paused. Critical pressure stops Labs first. The daily worker has separate admission and remains accounted with the agent's live inference. [Residency and ownership](02-architecture.md#residency-and-failure-policy) · [Performance](10-performance.md) · [Spikes](12-spikes.md)

## Contract checks

1. Bootstrap a fresh SQLite DB, re-open, reject wrong/newer schema and test rollback on a failed migration. Assert foreign keys and FTS insert/update/delete. Round-trip typed values with deleted and unavailable dependency states.
2. Interleave settings/style/RT changes, dictionary revision compilation, exact audio replay, rerun and draft autosave. Check frozen effective inputs, matching editor revisions and byte-identical RT-on/off output.
3. Race lease acquisition/renewal, edit, pin, delete and expiry against playback, rerun, pending exports and worker result commit. Assert, after injected restart, no purged source has surviving managed derived text, search entries, scores, cache or an active read.
4. Kill the agent across spool acceptance, seal, clipboard stage, synthetic post and receipt commit. Assert at most one automatic native post per admitted Take and none from recovery. Check that possible-post state never becomes an automatic draft.
5. Test Studio frames, retries, stale cursors and coalescence before and after reconnect. Exercise resubscription, model progress, view revocation and explicit target selection.
6. Kill, stall or suspend a worker mid-candidate and after a result write. Observe daily admission and timing, reattach by committed work unit, and reject stale result chunks or leases. Repeat with pressure and a revoked corpus item.
7. Migration fixtures:
   - inserting a NULL ID into every bench table with a `TEXT PRIMARY KEY` is rejected;
   - one `text_only` cleanup result, one `offline` result without a key-up and one `paced_stream` result all insert, with NULL inapplicable metrics;
   - aggregates report cohort counts and ignore NULLs;
   - a take row with `start_coverage = 'full'` and a nonzero `start_uncovered_us` is rejected;
   - every `PasteRoute` kind round-trips.
8. Settings round-trip: `audio.warm_window` and `cleanup.lists` serialize, deserialize and survive a revision CAS with their exact wire keys. A legacy `capture.warm_window` key is rejected, not silently mapped. A Bluetooth input reports an effective `off` without changing the stored value.
9. Coverage persistence: inserting a take with `state = 'complete'` (or `audio_state = 'sealed'`) and NULL `start_coverage` fails; a `partial` take without `start_coverage_cause`, and `onset_clip_suspected = 1` without `onset_evidence`, both fail. Recovery of a take with no coverage evidence writes `partial` + `unknown`.
10. A `Ctl` client's out-of-order, duplicate, stale-epoch and ambiguous `ControlEdge`s get the documented replies.

## R2 changes

- Steno removed: `takes.steno_json`, the `steno_key` setting, steno outcomes in `CleanRecord` storage and steno resolution in `TakeView` are gone.
- `takes` gains `capture_start`, `ready_cue_us` and `onset_clip_suspected` for the first-word rule (02 `OnsetReport`, 03 policy).
- `mic_linger_ms` replaced by `audio.warm_window` = `off` / `120s` (default) / `always`.
- Retention defaults confirmed by the user: text forever, audio 30 days, pinned audio forever.
- `talk_key` defaults to Right Ctrl on Windows/Linux; Studio IPC on Windows (M7) uses a per-user named pipe with an owner-only DACL in place of the Unix socket and `getpeereid`.
- Bench tables unchanged in R2. R2b changed them, see below.

## R2b changes

- `takes` gains `start_coverage`, `start_uncovered_us` and `sample_ready_us`. `ready_cue_us` is now the renderer-presented `listening` time, signed i64 µs, and a `partial` take is always marked. `delivery_attempts.route` accepts every portable `PasteRoute` kind and persists the route actually used.
- Settings: the group is Audio, with the sole wire key `audio.warm_window` (Bluetooth makes it effectively `off`). New `cleanup.lists` (`off` / `labels` / `labels+commands`) with per-style defaults. `IpcTransport` owns transport and peer authentication.
- Bench: `sim_keyup_to_text_ms`, `encode_ms`, `decode_ms`, `rescore_ms` and `rtf` are nullable, and aggregates use measured values with cohort counts. Explicit `NOT NULL` on bench TEXT primary keys, with migration and settings round-trip fixtures. The 09 mirror must be re-synced verbatim.

## R2c changes

- `takes` gains `start_coverage_cause` (incl. `unknown` for recovery) and `onset_evidence`; coverage is mandatory once audio is sealed or the take is finished. `◆ cold start` becomes the ash `✂?` glyph.
- Bench `cleanup_ms` is nullable (cleanup-off candidates).
- `ClientKind::Ctl` and the `control_edge` request specify Linux control edges; the worker protocol gains a generation-tagged `FirstWordTiming` message.

## M5 changes (Studio Labs IPC)

As built in `parliq_ipc::bench` (ADR-073); the agent serves them, Studio only reads and asks.
- Served: `ListBenchCorpora` (answers `Corpora(BenchChoices)`: corpora with live sizes **and** the installed models, so the pickers need one round trip; `ListModels` stays unserved), `ListBenchRuns`, `StartBench`, `GetBenchRun` (run view with `progress?` while this agent runs it, attempts with their typed `Scorecard`), `GetBenchResults` (pages of 25, text excerpts ≤ 1200 bytes), `ControlBench` (`Cancel`; `Pause`/`Resume`/`RetryFailed` answer `Unsupported`: the bench pauses only for dictation), `ExportBench` + `ReadExport` (an in-memory export lease, 5 min, chunks ≤ 96 KiB base64; the client checks the SHA-256 and writes the file where the user chose; DTOs carry a suggested file name, never a path), and the new `RunCleanupAb { spec: CleanupAbSpec }` → `CleanupAb(CleanupAbView)` (text-only, answered inline).
- `BenchSpec` = corpus key, `CorpusFilter { limit?, reviewed_only, tag? }`, candidates `{ model, cleanup: Option<OutputStyle> (None = off), lists? }`, passes 1–7, timing mode; replay is `offline`. `ExportFormat` gains `ScorecardCsv` beside `Csv` (per unit) and `Markdown`.
- Event `BenchProgress { status_revision, run, state: BenchProgressView { stage, candidate, candidates, model, done, total } }` to `Topic::Bench`, after each committed unit and whenever the guard closes or reopens admission (`PausedForDictation`). Bench writer commits now invalidate `Topic::Bench` (they used to fall through to `History`). `StatusSnapshot` doesn't carry a bench summary yet; Studio's header derives `bench N/M` from the events.
- IDs are the store's ULID strings; `expected` revisions on `ControlBench`/`ExportBench` are accepted but not checked yet (0 = any).

## Models: choose and add (ADR-110, ADR-111)

- Served: `SelectDailyModel { model, expected }` (a mutation with a receipt): answers `Ack { revision }` after an engine-group revision that sets `daily_model` (and resets `language` when the new model can't take it); `Missing` for a key the list doesn't hold, `Precondition` when it isn't installed, `ModelUnavailable` when no daily engine runs its adapter (the message says why). The coordinator applies it between takes, and its settings hook switches the engine (`DailyEngine::switch`, ADR-108/ADR-110); GGUF models run in the daily worker.
- Additive: `ResolveHfLink { link }` → `HfListing(HfListingView { repo, commit, license?, files: [HfFileView { path, bytes, quant? }] })` (`InvalidArgument` for a non-Hugging Face link, `Missing` when the commit has no `.gguf`). `AddHfModel { repo, commit, path }` and `ImportModelFile { path }` answer `Ack` (`Busy` while another model job runs) and report on `Topic::Models` as `ModelAdded { status_revision, source, model?, error? }`; a Hugging Face add's download then reports as `ModelProgress`. The agent re-reads the file's pins from Hugging Face itself; the client never supplies a digest. `ImportModelFile` takes an absolute path to a `.gguf` the agent only reads (the one exception to "no arbitrary path through Studio IPC").
- `ModelView` gained (all defaulted): `needs?`, `adapter_id`, `family`, `streams`, `language_choices`, `license`, `published: [PublishedView { label, source }]`, `speed?`, `source_url?`, `added?`. `ListModels` lists the catalogue, the user's added pins (`models/user-catalog/`) and other installed imports; `ModelAction` works on all of them (`Delete` of a user add also removes its pins). `display_name` is what every client shows for a model; a user add's is derived when its manifest is written (`general.name` with the quantization, else `repo/file-stem`), and a pin set written before that (named by its file) is renamed when read (ADR-112 "models by name").
- `Rerun.model` may name another installed model: that take runs once in a fresh worker and the new version names that model (registered first). A cleanup-only re-run with another model is `InvalidArgument`.
- `BenchModelView` gained `sha256?` and `needs?` (Labs' Make active).

## M5 follow-ups (bench resume)

- A run stores all its candidates as `queued` attempts when it starts (`BenchWrite::QueueAttempt`), so a resumed run knows the ones that never began; `BeginAttempt` moves an attempt (and its run) to `running`. Quit parks a running bench: the run and its running attempt become `paused` (`PauseRun`). No DDL change: `queued` and `paused` were already in both CHECK lists.
- At launch the agent resumes the newest `queued`/`running`/`paused` run (09 M5 follow-ups): snapshot items are read back with their digest (`StoreReader::bench_snapshot_items`), each open attempt's frozen `cleanup_config_json` (now in `AttemptRow`) and committed units are reused, and only missing `(attempt, ordinal, pass)` units run ("resume by querying missing units"). Older unfinished runs are cancelled. The retention hold on snapshot takes of `queued`/`running`/`paused` runs keeps their audio until then. Resumed runs publish `BenchProgress` like any run, starting at the units already committed.
