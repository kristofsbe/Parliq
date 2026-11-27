//! Stored bench rows as 02b Labs views (`BenchRunSummary`, `BenchRunView`,
//! `BenchAttemptView`, `BenchTakeResultView`), shared by the agent's IPC replies and
//! Studio's read-only store fallback, so both show the same thing.

use crate::bench::{BenchItem, ItemSource};
use crate::cleanup_ab::AbItem;
use parliq_core::{SampleIndex, Transcript};
use parliq_ipc::bench::{
    BenchAttemptView, BenchRunSummary, BenchRunView, BenchTakeResultView, excerpt,
};
use parliq_store::StoreReader;
use parliq_store::bench::RunRow;

/// `(created_at_ms, run_id)` keyset cursor for the runs list.
pub fn runs_cursor(r: &BenchRunSummary) -> String {
    format!("{}:{}", r.created_at_ms, r.run_id)
}

fn parse_runs_cursor(c: &str) -> Option<(i64, String)> {
    let (ms, id) = c.split_once(':')?;
    Some((ms.parse().ok()?, id.to_owned()))
}

/// Runs newest first after `cursor`, and the next cursor when the page is full.
pub fn runs(
    reader: &StoreReader,
    cursor: Option<&str>,
    limit: u32,
) -> Result<(Vec<BenchRunSummary>, Option<String>), String> {
    let before = cursor.and_then(parse_runs_cursor);
    let rows = reader
        .bench_runs(before.as_ref().map(|(ms, id)| (*ms, id.as_str())), limit)
        .map_err(|e| e.to_string())?;
    let items = rows
        .iter()
        .map(|r| summary(reader, r))
        .collect::<Result<Vec<_>, _>>()?;
    let next = (rows.len() == limit as usize)
        .then(|| items.last().map(runs_cursor))
        .flatten();
    Ok((items, next))
}

pub fn summary(reader: &StoreReader, r: &RunRow) -> Result<BenchRunSummary, String> {
    let models = reader
        .bench_attempts(&r.run_id)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|a| a.model_id)
        .collect();
    Ok(BenchRunSummary {
        run_id: r.run_id.clone(),
        created_at_ms: r.created_at_ms,
        completed_at_ms: r.completed_at_ms,
        status: r.status.clone(),
        corpus_id: r.corpus_id.clone(),
        item_count: r.item_count,
        total_audio_sec: r.total_audio_sec,
        passes: r.passes_k,
        timing_mode: r.timing_mode.clone(),
        replay_mode: r.replay_mode.clone(),
        models,
    })
}

/// A run and its attempts; `None` when the run is gone. Progress is the caller's (only the
/// agent running it knows).
pub fn run(
    reader: &StoreReader,
    run_id: &str,
) -> Result<Option<(BenchRunView, Vec<BenchAttemptView>)>, String> {
    let Some(row) = reader.bench_run(run_id).map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    let attempts = reader.bench_attempts(run_id).map_err(|e| e.to_string())?;
    let stamp: serde_json::Value = serde_json::from_str(&row.env_stamp_json).unwrap_or_default();
    let st = |k: &str| stamp[k].as_str().unwrap_or("").to_owned();
    let total_units = row.item_count * u32::from(row.passes_k);
    let views = attempts
        .into_iter()
        .map(|a| BenchAttemptView {
            scorecard: a
                .scorecard_json
                .as_deref()
                .and_then(|j| serde_json::from_str(j).ok())
                .map(Box::new),
            error: a.error_tail.as_deref().map(excerpt),
            attempt_id: a.attempt_id,
            ordinal: a.candidate_ordinal,
            model_id: a.model_id,
            model_sha256: a.model_sha256,
            adapter_id: a.adapter_id,
            backend: a.backend,
            cleanup_style: a.cleanup_style,
            status: a.status,
            committed_units: a.committed_units,
            total_units,
        })
        .collect();
    let view = BenchRunView {
        summary: summary(reader, &row)?,
        snapshot_id: row.snapshot_id.clone(),
        snapshot_sha256: row.snapshot_sha256.clone(),
        host_label: st("label"),
        host_detail: format!(
            "{} · {} · {} · git {}",
            st("cpu"),
            st("os"),
            st("arch"),
            st("git_rev")
        ),
        progress: None,
    };
    Ok(Some((view, views)))
}

/// `(ordinal:pass)` keyset cursor for an attempt's results.
pub fn results(
    reader: &StoreReader,
    attempt: &str,
    cursor: Option<&str>,
    limit: u32,
) -> Result<(Vec<BenchTakeResultView>, Option<String>), String> {
    let after = cursor.and_then(|c| {
        let (o, p) = c.split_once(':')?;
        Some((o.parse::<u32>().ok()?, p.parse::<u16>().ok()?))
    });
    let rows = reader
        .bench_results(attempt, after, limit)
        .map_err(|e| e.to_string())?;
    let refs = reader
        .bench_attempts_run(attempt)
        .map_err(|e| e.to_string())?
        .and_then(|run| reader.bench_run(&run).ok().flatten())
        .map(|r| reader.bench_snapshot_refs(&r.snapshot_id))
        .transpose()
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let next = (rows.len() == limit as usize)
        .then(|| {
            rows.last()
                .map(|r| format!("{}:{}", r.snapshot_ordinal, r.pass_index))
        })
        .flatten();
    let items = rows
        .into_iter()
        .map(|r| {
            let rf = refs.iter().find(|x| x.ordinal == r.snapshot_ordinal);
            BenchTakeResultView {
                attempt_id: r.attempt_id,
                ordinal: r.snapshot_ordinal,
                pass: r.pass_index,
                take: r.take,
                external_asset_id: r.external_asset_id,
                reference: excerpt(rf.map_or("", |x| x.reference_text.as_str())),
                reviewed: rf.is_some_and(|x| x.reviewed),
                raw_text: excerpt(&r.raw_text),
                cleaned_text: excerpt(&r.cleaned_text),
                wer: r.wer,
                cwer: r.cwer,
                ner_score: r.ner_score,
                negation_errors: r.negation_errors,
                number_errors: r.number_errors,
                false_term_inserts: r.false_term_inserts,
                held_back_patches: r.held_back_patches,
                total_proposed_patches: r.total_proposed_patches,
                sim_keyup_to_text_ms: r.sim_keyup_to_text_ms,
                rtf: r.rtf,
            }
        })
        .collect();
    Ok((items, next))
}

/// A stored attempt's raw texts (pass 0) as frozen Cleanup A/B inputs, scored against the
/// snapshot's references. The store keeps raw text per unit, not word timings, so rules
/// that need timings see none. Returns the items and a title.
pub fn attempt_ab_items(
    reader: &StoreReader,
    attempt: &str,
) -> Result<(Vec<AbItem>, String), String> {
    let run_id = reader
        .bench_attempts_run(attempt)
        .map_err(|e| e.to_string())?
        .ok_or("that attempt is gone")?;
    let run = reader
        .bench_run(&run_id)
        .map_err(|e| e.to_string())?
        .ok_or("that run is gone")?;
    let refs = reader
        .bench_snapshot_refs(&run.snapshot_id)
        .map_err(|e| e.to_string())?;
    let model = reader
        .bench_attempts(&run_id)
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|a| a.attempt_id == attempt)
        .map(|a| a.model_id)
        .unwrap_or_default();
    let rows = reader
        .bench_results(attempt, None, u32::MAX)
        .map_err(|e| e.to_string())?;
    let items = rows
        .into_iter()
        .filter(|r| r.pass_index == 0)
        .map(|r| {
            let rf = refs.iter().find(|x| x.ordinal == r.snapshot_ordinal);
            let id = match (&r.take, &r.external_asset_id) {
                (Some(t), _) => t.to_string(),
                (None, Some(e)) => e.clone(),
                (None, None) => r.snapshot_ordinal.to_string(),
            };
            let mut item =
                BenchItem::external(id, Vec::new(), rf.map(|x| x.reference_text.clone()));
            if let Some(t) = r.take {
                item.source = ItemSource::Take(t.to_string());
            }
            item.reference_reviewed = rf.is_some_and(|x| x.reviewed);
            AbItem {
                item,
                raw: Transcript {
                    text: r.raw_text,
                    words: Vec::new(),
                    language: None,
                    audio_end: SampleIndex(0),
                    fallback_reason: None,
                    stats: Default::default(),
                },
            }
        })
        .collect();
    Ok((items, format!("{} · {model}", run.corpus_id)))
}
