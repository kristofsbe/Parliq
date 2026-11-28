# 09 · Labs: Model Bench, Metrics & Experiments

**Scope:** Local model benchmark runner (`parliq-labs`), versioned corpus & canonical SQLite bench schema (mirrored verbatim in [02b-data-ipc.md](02b-data-ipc.md)), exact formulas for WER, CWER, NER-score, and hold-back rates, fresh-process footprint/energy probing, Cleanup A/B comparison, v1 experimental cards, and the end-to-end workflow for adding and promoting a new model.

**Related docs:** [01-product.md](01-product.md) · [02-architecture.md](02-architecture.md) · [02b-data-ipc.md](02b-data-ipc.md) · [03-audio.md](03-audio.md) · [04-models-runtime.md](04-models-runtime.md) · [05-streaming.md](05-streaming.md) · [07-cleanup-guards.md](07-cleanup-guards.md) · [10-performance.md](10-performance.md) · [12-spikes.md](12-spikes.md) · [13-ui-design.md](13-ui-design.md)

---

## 1. Purpose & Execution Isolation

Labs is Parliq's second face: whenever a new local ASR checkpoint drops on Hugging Face, you import it, replay your pinned voice takes through it, and get an objective **Scorecard** comparing speed, footprint/energy, critical-word errors, and meaning preservation against your active baseline.

### Mandatory Isolation Rules

1. **Separate signed executable (`Contents/Helpers/parliq-worker`):** Every `BenchRun` executes inside `parliq-worker` over two inherited private pipes + length-prefixed JSON and credit-controlled `WorkerCmd::Samples` / `TextInputChunk` transfer ([02b-data-ipc.md](02b-data-ipc.md#worker-protocol), [04-models-runtime.md](04-models-runtime.md) §5.1, [08-platform-build.md](08-platform-build.md)) — even when benchmarking Core ML ANE models. The resident `parliq` agent never shares model weights, Metal state, or scratch arenas with a bench run.
2. **Fresh process per candidate:** Each `bench_attempts` candidate runs in a **fresh `parliq-worker` PID** so kernel lifetime peaks (`ri_lifetime_max_phys_footprint`, `ri_lifetime_max_neural_footprint`) and `ri_energy_nj` are isolated per candidate without cross-model contamination ([10-performance.md](10-performance.md) §2.1).
3. **Dictation always wins (idle-only, cooperative pause + hard stop):**
   - Bench work runs **only when dictation is idle**, at **`QOS_CLASS_BACKGROUND`** (`0x09`, per [02b-data-ipc.md](02b-data-ipc.md#worker-protocol) and [08-platform-build.md](08-platform-build.md)), with overlap-eligible bench work units capped at **≤ 1.12 s** chunks while dictation could start.
   - On physical key-down, the agent immediately stops admitting new bench work units and sends `WorkerCmd::Pause`. If a non-preemptible prediction stalls past the pause grace window (**40 ms**), the agent freezes the worker (`SIGSTOP`, through `parliq_platform::ProcessSuspend`) and thaws it (`SIGCONT`) when the bench resumes, so the interrupted call finishes and the attempt continues on the same worker with its model loaded. It kills the worker instead (`SIGKILL` + idempotent retry of the uncommitted work unit from its last SQLite checkpoint) when the freeze fails, once it has been frozen **60 s**, or on Warn/Critical memory pressure, because a frozen worker still holds its model (ADR-072).
   - Bench execution resumes **5 s after the last active dictation lease releases (all take work done) with no new press pending** (resetting the 5 s timer on any new press). Optional backends that cannot keep `dictation-during-bench` within budget ([10-performance.md](10-performance.md)) run foreground-only.
4. **Formal latency-timing mode:** Normal Labs execution runs at `QOS_CLASS_BACKGROUND` under 02b's worker contract (`timing_mode = 'background'`). Only an explicit isolated latency-timing run (`cargo xtask bench --timing-mode interactive`) uses the idle override in 08. A physical press closes admission, invalidates the timing interval and invokes the same pause/freeze/hard stop. A unit that ran across a freeze stores its timings (`sim_keyup_to_text_ms`, compute, RTF, stage times) as NULL and records `frozen_ms`, because the worker's wall clock kept running while it was stopped; its text and scores stand, and the resource window subtracts frozen time from wall time. Record the effective QoS and observed contention with each attempt.
5. **Crash containment & power hygiene:** If an experimental model crashes or OOMs `parliq-worker`, the agent records `bench_attempts.status = 'failed'`, captures up to 4 KiB of stderr in `error_tail`, marks that candidate `✗`, and continues remaining candidates. Studio warns before starting formal runs on battery `< 20%` or Low Power Mode.

---

## 2. Corpus & Canonical Bench Schema (`parliq-store` & `parliq-labs`)

### 2.1 Corpus Composition & Canonical Spool Replay

A `Corpus` is a named set of takes whose membership is frozen into an immutable **`bench_corpus_snapshots`** version whenever a `BenchRun` starts:

| Built-in Corpus | Contents | Purpose |
|---|---|---|
| **`pinned`** (default, last 50 pinned takes) | Real user takes pinned from History (`bench_pinned = 1`), tagged with `braindump`, `tech-names`, `negation-trap`, `numbers`, `nl-be`, `noisy` | Primary decision bar on the user's own voice, phrasing, and vocabulary |
| **`golden`** | Hand-curated 20–40 take subset with explicitly audio-reviewed `reference_text` and `expected_terms` | Fast regression check & README publication |
| **`rapid-start`** (R2, R2b) | The S8/S2a **live presses**: ≥ 50 cold (mic `Closed`) and ≥ 50 warm (`WarmIdle`) on the built-in mic, spoken the instant the key goes down (weak onsets, a missing whole word followed by silence), plus 20 waited-for controls. Each take keeps its audio-reviewed `reference_text` **from the synchronized continuous reference recording**, plus `capture_start`, `start_coverage`, `start_uncovered_us`, `onset_clip_suspected` and `ready_cue_us` ([03-audio.md](03-audio.md), [02b](02b-data-ipc.md)) | Engine, lead-in and cleanup first-word recall by replay (§3.6). Replays can't show what the mic missed, so the live cold gates stay in S8 / [10 §1.4](10-performance.md) |
| **`punctuation`** (R2b) | 25 natural clips: 15 casual enumerations ("use sol gemini and opus as subagents") and 10 explicit spoken lists ("numbered list: …", "number one … number two …") with reviewed references | Punctuation floors (§3.7): enumeration comma recall, explicit-list hit rate, false lists; part of S2b model selection and M3 exit |
| **`term-free-guard`** | 50–100 external clean LibriSpeech (or non-jargon) clips containing **zero** user vocabulary terms (`external_asset_id`) | Measures **false-positive vocabulary insertions** (must stay `0` for promotion) |
| **`cleanup-full`** / **`cleanup-fast`** | Full text fixture suite (`cleanup-full`, every live case in [07-cleanup-guards.md](07-cleanup-guards.md) §6.9.3, including the R2 explicit-list and first-word cases) and the fast subset (`cleanup-fast`). **Both suites are generated from 07's fixture table** (membership flag per case, totals in 07 §6.9.3); 09 never re-lists case IDs. Cases marked `(removed in R2)` in 07 drop out of both automatically | Instant (`< 20 ms`) Cleanup A/B regression gate |

**Replay & reference rules:**
- **Canonical Spool only:** History takes are read on the agent side by artifact ID via leased **`SpoolReader::range`** over canonical `takes/<take_id>/audio.pcm` + `blocks.idx` + `capture.json` ([03-audio.md](03-audio.md)), verified by the sealed canonical PCM SHA-256, and streamed to `parliq-worker` in credit-controlled `WorkerCmd::Samples` frames ([02b-data-ipc.md](02b-data-ipc.md#worker-protocol)) — never by hardcoded `audio.wav` paths.
- **Gold-reference review gate:** A manually edited `kept_text` from History becomes a gold corpus reference (`reference_reviewed_at_ms IS NOT NULL`) **only after explicit user confirmation against audio** (unreviewed edits are flagged as unverified references and excluded from formal `golden` gates).
- **Retention, leases & purge links (owned by [02b-data-ipc.md](02b-data-ipc.md#recovery-and-retention)):**
  - Bench-pinned History takes (`bench_pinned = 1`) are exempt from 30-day audio retention until unpinned or explicitly deleted.
  - While a `BenchRun` is `running` or `paused`, the store holds bounded renewable read leases on all referenced artifacts so background retention never unlinks audio mid-run.
  - If the user **explicitly deletes a take from History** (or text retention expires), the agent's purge transaction invalidates affected frozen corpus snapshots, cascades removal of derived per-take rows in `bench_corpus_takes`, `bench_corpus_snapshot_items`, and `bench_take_results`, **drops the affected `bench_runs`** (so no aggregate `scorecard_json` can retain derived evidence), and **purges cached managed exports** linked to those runs ([02b-data-ipc.md](02b-data-ipc.md#recovery-and-retention)). User-exported Markdown/CSV files already saved outside `Application Support/Parliq` remain under user control and are noted in the deletion preview.

### 2.2 Canonical Labs SQLite DDL (Owned by `02b-data-ipc.md`, Mirrored Verbatim)

The authoritative SQLite DDL and lease rules live in [02b-data-ipc.md](02b-data-ipc.md#bench-schema) (copied verbatim below). All writes occur through the single agent-owned SQLite WAL connection (`PRAGMA foreign_keys = ON;`). Each completed `(attempt_id, snapshot_ordinal, pass_index)` work unit commits **conflict-safely** once under its active lease: repeat delivery of an identical accepted result acknowledges the existing row (`WorkerCmd::ResultCommitted`), while a stale or conflicting result for that key fails closed (enabling exact checkpoint resume after a pause or worker crash).

<!-- BEGIN CANONICAL LABS DDL (mirrored verbatim in 02b-data-ipc.md) -->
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
<!-- END CANONICAL LABS DDL -->

### 2.3 Rust `Scorecard` Type (`parliq-labs`)

```rust
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Scorecard {
    pub take_count: u32,
    pub total_audio_sec: f64,

    // Accuracy (corpus-level micro-averages; None when denominator is 0)
    pub wer_raw: Option<f64>,
    pub wer_term_norm: Option<f64>,
    pub cer: Option<f64>,
    pub cwer: Option<f64>,                  // Includes I_C from zero-ref takes in numerator
    pub ner_score: Option<f64>,             // Meaning-weighted NER in [0.0, 100.0]
    pub ner_raw_penalty: f64,               // Total weighted ASR errors (raw_text)
    pub ner_clean_penalty: f64,             // Total weighted end-to-end errors (cleaned_text)
    pub ner_cleanup_delta: f64,             // clean_penalty - raw_penalty (< 0 = net cleanup gain)

    // Critical-word breakdown
    pub negation_errors: u32,
    pub number_errors: u32,
    pub term_recall_pct: Option<f64>,       // None if total term_expected == 0
    pub false_term_insertions: u32,

    // First-word rule (R2/R2b; computed on `rapid-start` takes, None elsewhere)
    pub first_word_recall_warm_pct: Option<f64>, // §3.6 (must be 100)
    pub first_word_recall_cold_pct: Option<f64>, // §3.6, published as a number
    pub partial_coverage_unmarked: Option<u32>,  // takes with start_coverage = partial and no marker (must be 0)
    pub first_word_recall_all_pct: Option<f64>,  // diagnostic over every referenced take, raw text (M5)
    pub cleanup_first_word_deletions: u32,       // protected first content origin deleted by cleanup (must be 0)

    // Punctuation floors (R2b; computed on the `punctuation` corpus, None elsewhere)
    pub enum_comma_recall_pct: Option<f64>,      // §3.7, floor >= 80
    pub explicit_list_hits: Option<(u32, u32)>,  // (hits, total), floor >= 8/10
    pub false_lists: Option<(u32, u32)>,         // (lists emitted, casual enumerations), floor 0/15

    // Cleanup / streaming reliability (distinct denominators)
    pub held_takes_pct: Option<f64>,        // % of takes with >= 1 held-back patch (<= 2% product bar)
    pub held_patch_rate: Option<f64>,       // held_back_patches / total_proposed_patches (rule diagnostic)
    pub token_survival: Option<f64>,        // Mean G8 token survival
    pub fallback_rate: Option<f64>,         // Fraction of paced takes falling back to batch

    // Simulated replay speed (media replay without target app; real end-to-end traces live in 10).
    // None when no take in the run measured it (text-only cleanup runs, offline runs without key-up).
    pub sim_keyup_to_text_p50_ms: Option<f64>,
    pub sim_keyup_to_text_p95_ms: Option<f64>,
    pub sim_keyup_to_text_max_ms: Option<f64>,
    pub rtf_median: Option<f64>,
    pub rtfx_median: Option<f64>,
    pub cold_load_ms: Option<f64>,
    pub warm_reload_ms: Option<f64>,

    // Footprint & energy (fresh worker PID per candidate; None for text-only runs)
    pub phys_footprint_peak_mib: Option<f64>,
    pub neural_footprint_peak_mib: Option<f64>,
    pub aned_footprint_delta_mib: Option<f64>,       // Reported separately from worker phys_footprint
    pub process_billed_energy_mj_per_min: Option<f64>, // From proc_pid_rusage ri_energy_nj (process-billed)
    pub cpu_s_per_audio_min: Option<f64>,            // Worker rusage CPU s per audio minute (every OS; M5)
    pub cpu_util_pct: Option<f64>,                   // Worker CPU over measured wall time, % of a core (M5)
    pub soc_energy_raw_j_per_min: Option<f64>,       // From sudo powermetrics (unadjusted SoC)
    pub soc_energy_net_j_per_min: Option<f64>,       // Baseline-subtracted SoC J/min

    // Cohort counts: how many takes actually contributed to each aggregate above
    pub measured_counts: std::collections::BTreeMap<String, u32>, // metric name -> n measured
}
```

**As built (M5, ADR-068):** the struct lives in `parliq_labs::bench::Scorecard` with the fields above, plus `cleanup_p95_ms`. Still `None` until their inputs exist: `wer_term_norm` (needs the active vocabulary), `token_survival` (G8 survival isn't exposed by `parliq-clean`), the punctuation floors, `partial_coverage_unmarked`, `neural_footprint_peak_mib`, `aned_footprint_delta_mib`, `warm_reload_ms` and the `powermetrics` fields (S6). `cer` uses `unicode-segmentation` graphemes. CWER and NER score the delivered (`cleaned_text`) side; WER-raw scores `raw_text`.

**Aggregation rule (R2b):** every aggregate is computed over **measured values only**. A per-take metric that doesn't apply (no key-up in an offline or text-only run, no encode or decode step in a cleanup-only run, no rescoring, no audio for RTF) is stored as `NULL` in `bench_take_results` ([02b](02b-data-ipc.md), mirrored in §2.2) and excluded, never written as `0`. Each aggregate reports its cohort count in `measured_counts`, and the scorecard UI and exports show `n/K` next to it. An aggregate with `n = 0` is `None`, shown as `—`.

---

## 3. Exact Metric Definitions & Formulas

All scoring runs deterministically in pure Rust inside `parliq-labs::metrics` with zero Python dependencies. Any rate whose denominator is `0` returns `None` (`NULL` in SQLite).

### 3.1 Pre-Lowercase Span Classification & Normalization Contract

To prevent lowercasing from destroying proper-noun and code signals:
1. **Unicode NFC & quote folding:** Apply NFC, fold curly quotes/apostrophes (`’` → `'`, `“`/`”` → `"`), collapse whitespace.
2. **Step A — Classify Class-A spans on cased text first:** Before lowercasing, run the exact same span classifiers as `parliq-clean`'s protection map ([07-cleanup-guards.md](07-cleanup-guards.md) §6.2 & §6.5) on `reference_text` and hypothesis text to tag mid-sentence proper nouns, acronyms, code identifiers (`mbp-m1`, `AGENTS.md`, `--flag`), multi-word vocabulary terms (`"T3 Code"`, `"sol 6.2 high"`), negations (incl. `"no one"` and contracted forms), numbers/quantities, and modals/quantifiers.
3. **Step B — Semantic unit grouping:** Collapse multi-word Class-A spans (`"T3 Code"`, `"no one"`, `"twenty five"`) into single alignment units and attach parsed numeric values to number spans so `"twenty five"` ↔ `"25"` align 1-to-1 as a single semantic unit rather than splitting into substitution + deletion.
4. **Step C — Normalizers:**
   - **WER-raw:** Lowercase, strip standalone punctuation outside numbers/identifiers, split into tokens $W_{\text{ref}}, W_{\text{hyp}}$.
   - **WER-term-norm:** Additionally normalize known active-vocabulary compound spacing (`"t3 code"` ↔ `"t3code"`) and allowlist apostrophe variants (`"dont"` ↔ `"don't"`).
5. **Exact Levenshtein alignment:** Deterministic Wagner–Fischer DP minimizing $S + D + I$ with tie-break (`Match < Sub < Del < Ins`), yielding $\mathcal{A} = \{(op_k, r_k, h_k)\}$.

### 3.2 WER & CER

For a corpus of $K$ takes with $\sum_j N_j > 0$:

$$\text{WER}_{\text{corpus}} = \frac{\sum_{j=1}^{K} (S_j + D_j + I_j)}{\sum_{j=1}^{K} N_j}$$

**CER** applies the same micro-average over Unicode grapheme clusters (`unicode-segmentation`), critical for Dutch compounds.

### 3.3 Critical-Word Error Rate (CWER)

Over semantic-unit alignments $\mathcal{A}_j$:
- $S_{C,j}$: substitutions where $r_k \in C_{\text{ref}}$ or where $h_k \in C_{\text{hyp}}$ replaces a non-critical word.
- $D_{C,j}$: deletions where $r_k \in C_{\text{ref}}$.
- $I_{C,j}$: insertions where $h_k \in C_{\text{hyp}}$ is a spurious Class-A token.
- **Zero-reference takes still penalize spurious insertions:** If a take has $N_{C,j} = 0$, its per-take `cwer` is `NULL`, **but** its $I_{C,j}$ still enters the corpus numerator:

$$\text{CWER}_{\text{corpus}} = \frac{\sum_{j=1}^{K} (S_{C,j} + D_{C,j} + I_{C,j})}{\sum_{j=1}^{K} N_{C,j}} \quad \text{(undefined / }\texttt{None}\text{ if } \sum N_{C,j} = 0\text{)}$$

- **Equivalence rules:** Allowlist apostrophe variants (`don't` ↔ `dont` under AIT) and value-equal numeric units (`"twenty five"` ↔ `"25"`) count as `0` CWER error; value mismatches (`"fifteen"` ↔ `"50"`) count as `1` number error.

### 3.4 Meaning-Weighted NER-Score

Computed directly on aligned reference vs. output with total reference word count $N = \sum_j N_j$ (`None` if $N = 0$):
- **Raw ASR penalty** $R_{\text{raw}}$: weighted sum of alignment errors between `reference_text` and `raw_text`.
- **Cleaned end-to-end penalty** $R_{\text{clean}}$: weighted sum of alignment errors between `reference_text` and `cleaned_text`. In Labs-only `cleanup_style = off` mode, `parliq_clean::clean` is **not called** (`cleaned_text = raw_text`, $R_{\text{clean}} = R_{\text{raw}}$).
- **Signed cleanup delta:** $\Delta_{\text{clean}} = R_{\text{clean}} - R_{\text{raw}}$ (negative means cleanup reduced net meaning errors, e.g., fixing `"oh marky" → "Omarchy"`; positive means cleanup introduced errors).

$$\text{NER} = \max\!\left(0,\; \frac{N - R_{\text{clean}}}{N}\right) \times 100\%$$

| Severity | Weight $w$ | Exact Rule (Highest Matching Class Wins) |
|---|---|---|
| **Serious** | **`1.00`** | Any error touching a pre-classified **Class-A critical unit** (negation, number/version/unit, expected vocab term or proper name, CLI flag/code identifier, modal/quantifier) |
| **Standard** | **`0.50`** | Ordinary content-word substitution, insertion, or deletion |
| **Minor** | **`0.25`** | Punctuation, casing, allowlist contraction apostrophe style, articles (`a`/`an`/`the`), or English fillers (`um`/`umm`/`uh`/`uhh`/`erm`/`er`/`ah`) |

**Qualifying floors:** $\text{NER} \ge 98.0\%$ on `golden` EN takes ($\ge 97.5\%$ in Spike S2 on personal Flemish-accented jargon takes).

### 3.5 Hold-Back Rates (Split Denominators)

Derived directly from `CleanResult.held_back` and `CleanResult.applied` ([07-cleanup-guards.md](07-cleanup-guards.md) — no `PatchOutcome` enum):
- **Take-level hold-back rate (product bar `≤ 2%` diagnostic, [01-product.md](01-product.md)):**
  $$\text{held\_takes\_pct} = 100 \times \frac{\sum_j \mathbb{1}\big(|\text{held\_back}_j| > 0\big)}{K}$$
- **Patch-level hold-back rate (per-rule / per-guard diagnostic):**
  $$\text{held\_patch\_rate} = \frac{\sum_j |\text{held\_back}_j|}{\sum_j \big(|\text{applied}_j| + |\text{held\_back}_j|\big)}$$

---

## 4. Replay Modes, Thermal Hygiene & Energy/Footprint Probing

### 4.1 Replay Modes

1. **Offline Whole-Clip (`offline`):** Agent reads canonical PCM via leased `SpoolReader::range` and streams credit-controlled `WorkerCmd::Samples` to `parliq-worker` (`SpeechEngine::transcribe_batch`; [02b-data-ipc.md](02b-data-ipc.md#worker-protocol)). Measures batch accuracy and RTFx.
2. **Paced Streaming (`paced_stream`):** Agent reads canonical PCM via leased `SpoolReader::range` and streams credit-controlled 20 ms (`320`-sample) frames to `parliq-worker` through the exact `EngineSession::push` + cadence/DTX state machine ([05-streaming.md](05-streaming.md)). Uses recorded `key_up_offset_ms` from `capture.json` when available (or explicitly labeled `synthetic_end` when absent), **feeding the stored acoustic tail exactly once** (never duplicating stored tail + extra tail). Records `sim_keyup_to_text_ms` (simulated key-up → finalized text; real physical key-up → target-observed traces live in [10-performance.md](10-performance.md)).

### 4.2 Alternating Pass Order & Fresh Worker PIDs

To cancel M1 Pro thermal ramp *and* isolate per-candidate memory/energy peaks:
1. Spawn a **fresh `parliq-worker` PID** per candidate attempt (and per alternating block of `alternating_block_size` takes when comparing `A ↔ B`), running 1 unmeasured warm-up pass (recording `cold_load_ms` and `warm_reload_ms` separately) followed by $K$ measured passes (`K = 3` quick UI run; `K = 7` formal run) alternating `A → B → A → B` while logging `NSProcessInfo.thermalState`.
2. Because each candidate executes in its own fresh PID, `ri_lifetime_max_phys_footprint` and `ri_energy_nj` are strictly scoped to that candidate.

### 4.3 Footprint & Energy Measurement in Labs

- **Every Labs UI run (no `sudo` required):** Samples the candidate's fresh `parliq-worker` PID via `proc_pid_rusage(pid, RUSAGE_INFO_V6)` ([10-performance.md](10-performance.md) §2.1):
  - `phys_footprint_peak_mib` from `ri_lifetime_max_phys_footprint`
  - `neural_footprint_peak_mib` from `ri_lifetime_max_neural_footprint` (if non-zero; `None` if unsupported/0)
  - `process_billed_energy_mj_per_min` from $\Delta \text{ri\_energy\_nj}$ — explicitly labeled **`Process-billed mJ/min`** (never "CPU energy"), because out-of-process `aned` / GPU energy attribution is calibrated in Spike S6.
  - `aned_footprint_delta_mib` sampled separately alongside the worker process when permitted.
- **Gold-standard SoC Energy (`cargo xtask bench --powermetrics`):** Wraps the full workload with NUL-separated `sudo powermetrics --samplers cpu_power,gpu_power,ane_power,tasks` ([10-performance.md](10-performance.md) §2.3), reporting both **raw SoC J/min** and **baseline-subtracted SoC J/min**.

---

## 5. Cleanup A/B & Other v1 Lab Experiments

### 5.1 Cleanup A/B (`Labs › Cleanup A/B`)

Replays frozen `raw_transcript_json` (preserving exact `WordToken` byte ranges, timings, and confidences) from `pinned`, `golden`, `punctuation`, **`cleanup-fast`**, or **`cleanup-full`** (membership generated from 07's live cases; no hard-coded counts) through two `parliq-clean` configs (`< 20 ms` CPU-only). R2 adds two standard A/B pairs:
- **Explicit lists on/off.** The 07 `list.explicit` step on vs off, and the `cleanup.lists` values `off` / `labels` / `labels+commands`. It reports how many takes became lists, G5 hold-backs, and any list emitted without an explicit trigger, which must be 0.
- **Pause-comma candidate** (Labs only, never a v1 default). It inserts a comma at a pause of at least **initial** 300 ms between enumeration items the model left unpunctuated, guarded like any other punctuation patch. It reports insertions, hold-backs and CWER delta.

Each run reports `ner_cleanup_delta`, CWER delta, G8 survival, `held_takes_pct`, `held_patch_rate` by `(rule_id, guard_id)`, and side-by-side patch diffs.

### 5.2 Other v1 Experimental Lab Cards (All Off by Default)

| Card ID | What It Tests | Runtime Cost Badge | Safety Boundary |
|---|---|---|---|
| `words_on_screen` | Reads visible identifiers from the focused window via AX at key-down; injects up to 32 transient `BiasTerm`s (`weight_scale = 0.7`) into `BiasContext` and S6 snap | `+1 AX read / take (off critical path)` | Ephemeral per-take only; never persisted to Vocabulary |
| `correction_watch` | Watches same-element AX text for 10 s after a verified paste; queues high-similarity 1–3 word edits to Vocabulary suggestions inbox | `Bounded 10 s AX poll after paste` | Never silently adds terms; explicit accept required |
| `pause_comma` | Cleanup A/B candidate above: pause-based commas in unpunctuated enumerations ("use sol gemini and opus as subagents" → "use sol, gemini and opus as subagents") | `+<0.1 ms cleanup` `[unverified]` | Punctuation-only patch under G0/G5. Never inserts list markers or newlines |
| `verbal_repair_r3` | Enables broader phrase-level self-repair (`"scratch that"`, general `"I mean"` clause replacement) in `parliq-clean` S4 | `+0.1 ms cleanup` | Guarded by G0–G8; negation flips still held back |

### 3.6 First-Word Recall (R2, R2b)

For each `rapid-start` take $j$, let $w_j$ be the first word of the reviewed reference (transcribed from the synchronized continuous reference recording) after the §3.1 normalization. The take's first word is **recalled** when the hypothesis' first one or two words contain $w_j$ (an exact normalized match, or the term-normalized form for vocabulary terms).
$$\text{first\_word\_recall\_pct} = 100 \times \frac{\sum_j \mathbb{1}(\text{recalled}_j)}{K_{\text{rapid}}}$$
Reported separately for `capture_start = warm` and `cold`, and for raw (`raw_text`) vs cleaned (`cleaned_text`):
- **Warm gate:** `first_word_recall_warm_pct` is 100% on raw and cleaned.
- **Cold:** `first_word_recall_cold_pct` is published as a number. In Labs it's a replay of the captured PCM, so it measures the engine, the lead-in and cleanup, not what the mic missed. The live cold gates (coverage marking, zero silent losses, the > 10% decision rule) belong to S8 and [10 §1.4](10-performance.md).
- **Coverage:** `partial_coverage_unmarked == 0`: every take with `start_coverage = partial` carries a marker.
- **Cleanup gate:** `cleanup_first_word_deletions == 0` on every corpus. It counts takes where raw keeps the protected first content origin (as defined in [07](07-cleanup-guards.md)) and cleaned doesn't.

### 3.7 Punctuation Floors (R2b)

On the `punctuation` corpus, with the candidate engine's raw output run through the active cleanup config:
- **Enumeration comma recall:** over the 15 casual enumerations, the share of reference item boundaries (between consecutive items, excluding the final "and") where the output has a comma. Floor **≥ 80%** (initial).
- **Explicit-list hit rate:** of the 10 explicit spoken lists, how many become the expected list through S5L. Floor **≥ 8/10**.
- **False lists:** of the 15 casual enumerations, how many become a list. Floor **0/15**.

These floors are qualifying floors in S2b model selection, together with the manifest capability `punctuation: full` for the daily EN engine ([04](04-models-runtime.md), [12](12-spikes.md)), and part of M3's exit criteria. In v1, cleanup inserts no commas; `pause_comma` stays a Labs candidate.

A candidate engine that fails the warm gate can't be promoted ([12-spikes.md](12-spikes.md) S2b/S4).

---

## 6. Adding & Promoting a New Model End-to-End

All v1 developer commands run via **`cargo xtask`** or **Parliq Studio UI** (the user-facing `parliq` CLI binary is deferred to v2 per [11-v2-extensions.md](11-v2-extensions.md)).

### Fast Path: Evaluate a New HF ONNX Model (~2 Minutes)

1. Build the worker binary only with the optional feature (default `parliq` stays pure Core ML). In M0–M6 that's `backend-ort`; `backend-transcribe-cpp` (GGUF) is built too (ADR-108 "daily worker"), and the same worker runs the daily engine for GGUF and ORT models (04 §5.2):
   ```bash
   cargo xtask bundle --worker-features backend-ort
   ```
2. Import with an explicit supported `adapter_id` (via Studio › Labs › Import or `cargo xtask model import /path/to/model.onnx --adapter ort-parakeet-tdt --in-place`).
3. Run in **Studio › Labs › Bench** or `cargo xtask bench --corpus pinned --models baseline,custom-<id>` and inspect speed, footprint, `NER%`, `CWER`, `false_term_insertions`, and per-take diffs.

### Promotion Path: Daily Core ML ANE Model (~30–60 Minutes)

1. Convert upstream checkpoint using `tools/convert/` (`MLComputePlan` preferred-placement check `≥ 95%` ANE + real M1 Pro timing + PyTorch parity + `manifest.json` pinned SHA-256s).
2. Import via Studio or `cargo xtask model import ./out/new-model-ane/ --adapter <id>`, then run `cargo xtask bench --corpus golden --timing-mode interactive --powermetrics`.
3. Verify qualifying floors (`NER ≥ 98.0%`, `false_term_insertions == 0`, budget compliance in [10-performance.md](10-performance.md)), then click **`[Make active]`** in Studio › Labs and **`[Export]`** (`cargo xtask bench --export`) to write `bench/<date>-<slug>.{md,csv,jsonl}` for the README.

## R2 changes
- New built-in corpus `rapid-start`: cold and warm live presses (sizes in §2 since R2b). Uses the 02b `capture_start` / `onset_clip_suspected` columns. No bench DDL change.
- New metric §3.6, first-word recall, plus Scorecard fields `first_word_recall_pct`, `onset_silent_losses` and `cleanup_first_word_deletions`, with warm, cold and cleanup gates.
- Cleanup A/B adds explicit-lists on/off and the Labs-only `pause_comma` candidate and card.
- Cleanup fixture counts now follow 07 instead of a hard-coded 89. Removed-in-R2 case IDs drop out.
- No steno references existed here, so nothing was removed.
- R2b: `rapid-start` is the live-press corpus (≥ 50 cold + ≥ 50 warm + 20 controls, references from a synchronized recording); Labs replays measure engine/lead-in/cleanup recall only, and the live cold gates stay in S8/10. New `punctuation` corpus and §3.7 floors (comma recall ≥ 80%, list hits ≥ 8/10, false lists 0/15).
- R2b: Scorecard speed, footprint and RTF fields are optional; aggregates use measured values only, with `measured_counts`. Cleanup suites are generated from 07 (no hard-coded counts). The bench DDL block is re-synced from 02b by the orchestrator.

## R2c changes

- `cleanup-full`/`cleanup-fast` are generated from 07; no re-listed case IDs.
- The fast path uses `backend-ort` in M0–M6; `transcribe-cpp` GGUF arrives after M6b (ADR-032). Stale rapid-start count fixed.

## M5 changes (Studio Labs)

- Studio › Labs drives the bench through the agent (13 §2.13): `StartBench` freezes the corpus and stores the run in the agent, which runs each candidate in a fresh worker under the same `BenchGuard` the busy edge feeds, so §1 rule 3 holds for Studio runs (ADR-073). Runs left unfinished by a stopped agent were marked `cancelled` at the next launch (superseded: they resume, see M5 follow-ups).
- New built-in corpus `fixtures:reference-clips` (kind `external`): every installed model's pinned `reference_audio` clips with their `reference_text` lines, references unreviewed. Stored as a snapshot like a History corpus (`external_asset_id = <model>:<path>`), so fixture runs appear in past runs and exports. `cargo xtask bench --corpus fixtures:reference-clips` runs the same code.
- History corpora take filters at admission: the newest `limit` members, reviewed references only, one tag.
- Exports render only from stored rows: Markdown (run, snapshot, host stamp, each candidate's scorecard rows and per-unit table), a per-unit CSV (`bench_take_results` columns, floats in shortest round-trip form so cells parse back to the stored `REAL`), and the per-metric scorecard CSV.
- Cleanup A/B can replay a stored attempt's raw texts (pass 0; the store keeps text, not word timings) as well as a History corpus.

## M5 follow-ups (Labs)

- The agent's looping bench (the harness's `dictation-during-bench` load) keeps one worker for as long as it runs: `RunOptions::repeat` repeats the passes on that worker until the stop, so the model loads once. §1 rules 2 and 3 are unchanged: one candidate, one PID, and a pause or freeze resumes on it; only a hard stop, a kill past the freeze limit or memory pressure respawns it (ADR-088).
- A running Studio bench shows in the status item's menu as one line, `bench 33/50 · ~3 min left` (`· paused · dictating` while dictation holds it), set when the menu opens (13 §3.4). Time left is this session's admitted time per committed unit × units left; pauses for dictation don't count (`parliq_labs::eta`, ADR-089).
- **Resume.** A run left unfinished because the agent quit, was killed or crashed resumes at the next launch, 5 s after start, under the same guard as any run: completed units stay exactly as stored, and the run continues from its first unfinished `(attempt, ordinal, pass)` on a fresh worker. The snapshot's audio is read again and must match its frozen SHA-256, and each open candidate must still be installed with the same root SHA-256; otherwise the run fails with the reason instead of benching other inputs. A resumed attempt's scorecard covers all its units (committed rows re-scored from their text; timings from the rows); its footprint and resource window cover the resumed part only. Quit parks a running bench as `paused` first. Only the newest unfinished run resumes; older ones are cancelled. A bench never delivers text, so nothing is pasted, then or ever (ADR-090).
- The freeze was measured with the Core ML worker too: 20 presses → 13 cooperative, 7 frozen and thawed, 0 hard stops, 0 lost units; release latency inside budget (ADR-091). §1 rule 3 needs nothing backend-specific.
