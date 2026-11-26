-- Parliq store v1. Copied verbatim from docs/plan/docs/02b-data-ipc.md
-- (§SQLite and migrations, then §Bench schema). Keep the two in sync.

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

-- Bench schema (02b §Bench schema, from 09).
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
