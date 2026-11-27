# S2c · Offline shadow-trie vocabulary biasing (desk-1, ORT)

**Verdict: pass.** With decoder biasing, recall of custom terms goes from 4/36 to 19/36 (+375 % relative). There are **0 false term insertions** on all 80 clips, including the 50 term-free ones. Decoder time is **1.084×**. The pass bar is ≥ +25 % recall, 0 insertions and ≤ 1.10× decoder time. The ADR is in 15 (*S2c shadow-trie biasing as built*).

- **Host:** desk-1 (Ryzen 5 7600X, CPU EP, shared with other agents' builds). The model is `nemotron-en-ort-1120ms-int8` (Nemotron Speech Streaming EN 0.6B, RNN-T, 1024 pieces) on ONNX Runtime 1.31.0. Its predictor, joint, greedy loop and tokenizer are the same Rust code the Core ML engine runs.
- **Run:** `cargo run --release -p parliq-ort --example s2c -- <model-root> bench/spikes/s2c/clips.json fixtures/s2c/wav bench/spikes/s2c.json`. Raw results with every clip's text are in [s2c.json](s2c.json).
- **Clips:** [s2c/make_clips.py](s2c/make_clips.py) writes `clips.json`. It has 12 terms, 30 sentences that use them (36 occurrences) and 50 term-free sentences. Several term-free sentences sit close to a term (parked/parlor, monarch, Christopher, hyperactive, ghost, tail, scale, glided, Nemo, code). Every clip was rendered with macOS `say` on mini-m4 (macOS 27.2.1), rotating five voices (Samantha, Daniel, Karen, Moira, Reed) at 16 kHz mono. The WAVs aren't committed; `fixtures/s2c/wav.sha256` pins them. The terms and their sounds-like spellings were written before any model output was seen.
- **Scoring:** a term counts when its canonical or typed spelling appears as whole words, case-insensitively. A false insertion is any term occurrence beyond the reference count, on any clip. Decoder time is `InferenceStats::decode_us` (greedy loop plus shadows). Each clip was decoded three times interleaved with three unbiased passes, and the fastest of each counts.

| Config | Decoder recall | + cleanup, terms only (S5 recase, S6 snap) | + cleanup with sounds-like (S5 map) | False insertions (decoder / after cleanup) | Decoder time | Shadows spawned / accepted |
|---|---|---|---|---|---|---|
| baseline (no biasing) | 4/36 | 11/36 | 20/36 | 0 / 0 | 1.000× | 0 / 0 |
| **default** (boost 2.5 Normal) | **19/36** | 24/36 | **26/36** | **0 / 0** | **1.084×** | 214 / 18 |
| boost 2.0 (Light) | 16/36 | 21/36 | 23/36 | 0 / 0 | 1.078× | 214 / 15 |
| boost 4.0 (Strong) | 22/36 | 27/36 | 29/36 | 0 / 0 | 1.095× | 214 / 21 |
| accept with 0.5 × boost | 14/36 | 19/36 | 22/36 | 0 / 0 | 1.083× | 214 / 13 |
| accept on acoustics alone | 4/36 | 11/36 | 20/36 | 0 / 0 | 1.090× | 222 / 0 |
| spawn window 4.0 (04 §8.1's value) | 19/36 | 24/36 | 26/36 | 0 / 0 | 1.100× | 237 / 18 |
| no judging at rest | 19/36 | 24/36 | 26/36 | 0 / 0 | 1.085× | 213 / 16 |

## What it took
- **Riding shadows.** 177 of the first 237 spawns had greedy's own first piece as their root. Those shadows now share greedy's joint outputs until their choice differs, and only then fork and pay for their own network calls. Before that change, decoder time was 1.18–1.20× at the same recall, and tighter pruning didn't move it.
- **Spawn window 3.0 nats** instead of 04 §8.1's 4.0: the same recall with 10 % fewer spawns. Also prune at 4 nats behind greedy, give up on a term after 12 frames (960 ms), and judge complete shadows at the end of any frame greedy spent on blank alone.
- **Acceptance credits the whole boost**, as in 04 §8.2's rule: `shadow_lp + boost × term_pieces > greedy_lp` over the same frames. A shadow must beat greedy on acoustics alone in the "acoustics only" row, and that wins nothing.

## Cleanup-side findings (fixed in this change)
The first run (before the fixes) had **2 false insertions from cleanup S6**: `ghost story` became `Ghostty story` on a term-free clip, and `the GPU` became `the GPUI`. The interim common-word list (ADR-037, 1,351 hand-written words) lacked both words. Two fixes:
- The list now also carries SCOWL levels 10 and 20 (12,365 words).
- The S6 gate treats an all-caps ASR acronym like a common word.

The fixtures for this are C139 and C140. The baseline cleanup-only recall dropped from 14/36 to 11/36: some snaps had been riding on words the old list didn't know were common.

## Misses that remain (default config)
- `Pali can` (Parliq), `are marky` (Omarchy), `Lado`/`Paulik`, `Harlick` (sentence start), `T Three code` (fixed by cleanup's sounds-like), `Shockert`, `Gosti`, `Dhammako` (Omakub).
- The model often hears a different first sound, so no term piece lands in the spawn window at that word start. Strong boost recovers three more.
- `Schockaert` was never recovered.
- Real voices may differ from `say`. The personal-corpus S2c on the M1 Pro (30 dumps and 50 term-free clips, 12's original definition) is still to run.

## Not measured here
- **Core ML path:** it runs the same decoder code, and the e2e `vocabulary` scenario on mini-m4 exercises it.
- **M1 Pro timing:** the decoder overhead is a ratio of the same calls, so it should carry over, but it isn't measured there.
