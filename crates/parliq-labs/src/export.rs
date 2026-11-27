//! Exports of a **stored** run (09 §6 `[Export]`, 13 §2.13 step 5): Markdown, a per-unit
//! CSV and a per-metric scorecard CSV, rendered only from the store's rows (run, snapshot
//! references, attempts with their scorecards, `bench_take_results`), so an export always
//! matches what History holds. Floats are written in Rust's shortest round-trip form, so a
//! CSV cell parses back to the stored `REAL` exactly.

use parliq_core::bench::Scorecard;
use parliq_core::bench::fmt::{opt, pct_s, ratio_pct};
use parliq_ipc::bench::ExportFormat;
use parliq_store::StoreReader;
use parliq_store::bench::{AttemptRow, ResultRow, RunRow, SnapshotRef};
use std::fmt::Write as _;

/// Everything an export reads, loaded once.
pub struct StoredRun {
    pub run: RunRow,
    pub refs: Vec<SnapshotRef>,
    pub attempts: Vec<(AttemptRow, Option<Scorecard>, Vec<ResultRow>)>,
}

impl StoredRun {
    pub fn load(reader: &StoreReader, run_id: &str) -> Result<Option<StoredRun>, String> {
        let Some(run) = reader.bench_run(run_id).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let refs = reader
            .bench_snapshot_refs(&run.snapshot_id)
            .map_err(|e| e.to_string())?;
        let mut attempts = Vec::new();
        for a in reader.bench_attempts(run_id).map_err(|e| e.to_string())? {
            let sc = a
                .scorecard_json
                .as_deref()
                .and_then(|j| serde_json::from_str(j).ok());
            let rows = reader
                .bench_results(&a.attempt_id, None, u32::MAX)
                .map_err(|e| e.to_string())?;
            attempts.push((a, sc, rows));
        }
        Ok(Some(StoredRun {
            run,
            refs,
            attempts,
        }))
    }

    fn reference(&self, ordinal: u32) -> Option<&SnapshotRef> {
        self.refs.iter().find(|r| r.ordinal == ordinal)
    }

    /// `parliq-bench-<date>-<corpus>-<run tail>` (no private paths, 02b).
    pub fn stem(&self) -> String {
        let corpus: String = self
            .run
            .corpus_id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let tail = &self.run.run_id[self.run.run_id.len().saturating_sub(6)..];
        format!(
            "parliq-bench-{}-{corpus}-{}",
            utc_date(self.run.created_at_ms),
            tail.to_ascii_lowercase()
        )
    }

    pub fn render(&self, format: ExportFormat) -> String {
        match format {
            ExportFormat::Markdown => self.markdown(),
            ExportFormat::Csv => self.takes_csv(),
            ExportFormat::ScorecardCsv => self.scorecard_csv(),
        }
    }

    pub fn file_name(&self, format: ExportFormat) -> String {
        format!("{}{}", self.stem(), format.suffix())
    }

    fn host(&self) -> (String, String) {
        let v: serde_json::Value =
            serde_json::from_str(&self.run.env_stamp_json).unwrap_or_default();
        let s = |k: &str| v[k].as_str().unwrap_or("").to_owned();
        (
            s("label"),
            format!(
                "{} · {} · {} · git {}",
                s("cpu"),
                s("os"),
                s("arch"),
                s("git_rev")
            ),
        )
    }

    pub fn markdown(&self) -> String {
        let r = &self.run;
        let (label, detail) = self.host();
        let mut s = format!(
            "# Bench run `{}`\n\n\
             Corpus `{}`, snapshot `{}` (sha256 `{}`), {} item(s), {:.1} s of audio. \
             Replay `{}`, timing `{}`, {} pass(es). Status **{}**.\n\n\
             Measured on **{label}** ({detail}).\n\n\
             > Numbers from {label} only. They are not M1 Pro budgets (10-performance.md). \
             Energy rows are rusage attribution of the worker process (S6): process-billed \
             energy where macOS reports it, CPU time everywhere; SoC energy needs the \
             `powermetrics` calibration. References marked unreviewed weren't confirmed \
             against the audio.\n",
            r.run_id,
            r.corpus_id,
            r.snapshot_id,
            r.snapshot_sha256,
            r.item_count,
            r.total_audio_sec,
            r.replay_mode,
            r.timing_mode,
            r.passes_k,
            r.status,
        );
        for (a, sc, rows) in &self.attempts {
            let _ = write!(
                s,
                "\n## {} · {} (`{}`, {})\n\nmodel sha `{}` · cleanup `{}` · status **{}** · {} unit(s)\n",
                a.candidate_ordinal + 1,
                a.model_id,
                a.adapter_id,
                a.backend,
                a.model_sha256,
                a.cleanup_style,
                a.status,
                a.committed_units,
            );
            if let Some(e) = &a.error_tail {
                let _ = writeln!(s, "\n**Error:** {}", md(e));
            }
            if let Some(sc) = sc {
                s += "\n| metric | value | n |\n|---|---|---|\n";
                for (k, v, n) in sc.rows() {
                    let _ = writeln!(s, "| {k} | {v} | {n} |");
                }
            }
            s += "\n| # | pass | reference | delivered | WER | CWER | NER | held | key-up → text ms | RTF |\n\
                  |---|---|---|---|---|---|---|---|---|---|\n";
            for x in rows {
                let reference = self.reference(x.snapshot_ordinal);
                let _ = writeln!(
                    s,
                    "| {} | {} | {}{} | {} | {} | {} | {} | {}/{} | {} | {} |",
                    x.snapshot_ordinal,
                    x.pass_index,
                    md(reference.map_or("", |r| r.reference_text.as_str())),
                    if reference.is_some_and(|r| r.reviewed) {
                        ""
                    } else {
                        " _(unreviewed)_"
                    },
                    md(&x.cleaned_text),
                    ratio_pct(x.wer),
                    ratio_pct(x.cwer),
                    pct_s(x.ner_score),
                    x.held_back_patches,
                    x.total_proposed_patches,
                    opt(x.sim_keyup_to_text_ms, 1),
                    opt(x.rtf, 3),
                );
            }
        }
        s
    }

    pub const TAKES_HEADER: &'static str = "run_id,attempt_id,candidate,model_id,cleanup_style,snapshot_ordinal,pass_index,source,reference_reviewed,ref_word_count,class_a_ref_count,wer,cwer,ner_score,raw_penalty,clean_penalty,negation_errors,number_errors,term_hits,term_expected,false_term_inserts,held_back_patches,total_proposed_patches,sim_keyup_to_text_ms,encode_ms,decode_ms,rescore_ms,cleanup_ms,rtf,fallback_reason,completed_at_ms,reference_text,raw_text,cleaned_text";

    /// One row per stored unit, every column of `bench_take_results` that a reader needs.
    pub fn takes_csv(&self) -> String {
        let mut s = format!("{}\n", Self::TAKES_HEADER);
        for (a, _, rows) in &self.attempts {
            for x in rows {
                let reference = self.reference(x.snapshot_ordinal);
                let source = match (&x.take, &x.external_asset_id) {
                    (Some(t), _) => format!("take:{t}"),
                    (None, Some(e)) => format!("external:{e}"),
                    (None, None) => String::new(),
                };
                let cols = [
                    self.run.run_id.clone(),
                    a.attempt_id.clone(),
                    a.candidate_ordinal.to_string(),
                    a.model_id.clone(),
                    a.cleanup_style.clone(),
                    x.snapshot_ordinal.to_string(),
                    x.pass_index.to_string(),
                    source,
                    reference.is_some_and(|r| r.reviewed).to_string(),
                    x.ref_word_count.to_string(),
                    x.class_a_ref_count.to_string(),
                    num(x.wer),
                    num(x.cwer),
                    num(x.ner_score),
                    x.raw_penalty.to_string(),
                    x.clean_penalty.to_string(),
                    x.negation_errors.to_string(),
                    x.number_errors.to_string(),
                    x.term_hits.to_string(),
                    x.term_expected.to_string(),
                    x.false_term_inserts.to_string(),
                    x.held_back_patches.to_string(),
                    x.total_proposed_patches.to_string(),
                    num(x.sim_keyup_to_text_ms),
                    num(x.encode_ms),
                    num(x.decode_ms),
                    num(x.rescore_ms),
                    num(x.cleanup_ms),
                    num(x.rtf),
                    x.fallback_reason.clone().unwrap_or_default(),
                    x.completed_at_ms.to_string(),
                    reference
                        .map(|r| r.reference_text.clone())
                        .unwrap_or_default(),
                    x.raw_text.clone(),
                    x.cleaned_text.clone(),
                ];
                let line: Vec<String> = cols.iter().map(|c| csv_cell(c)).collect();
                s += &line.join(",");
                s.push('\n');
            }
        }
        s
    }

    /// One row per scorecard metric; a value and `n` column per candidate.
    pub fn scorecard_csv(&self) -> String {
        let mut s = String::from("metric");
        for (a, _, _) in &self.attempts {
            let _ = write!(
                s,
                ",{},n",
                csv_cell(&format!(
                    "{} [{}] {}",
                    a.model_id, a.cleanup_style, a.status
                ))
            );
        }
        s.push('\n');
        let empty = Scorecard::default();
        let rows: Vec<_> = self
            .attempts
            .iter()
            .map(|(_, sc, _)| sc.as_ref().unwrap_or(&empty).rows())
            .collect();
        if let Some(first) = rows.first() {
            for (i, (metric, _, _)) in first.iter().enumerate() {
                s += &csv_cell(metric);
                for (r, (_, sc, _)) in rows.iter().zip(&self.attempts) {
                    if sc.is_some() {
                        let _ = write!(s, ",{},{}", csv_cell(&r[i].1), csv_cell(&r[i].2));
                    } else {
                        s += ",—,";
                    }
                }
                s.push('\n');
            }
        }
        s
    }
}

/// A stored `REAL` as written by SQLite readers: empty for NULL, shortest round-trip form.
fn num(v: Option<f64>) -> String {
    v.map_or(String::new(), |x| x.to_string())
}

pub fn csv_cell(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_owned()
    }
}

fn md(s: &str) -> String {
    s.replace('|', "\\|").replace(['\n', '\r'], " ")
}

/// `YYYY-MM-DD` (UTC) of a Unix time in ms (civil-from-days, H. Hinnant).
pub fn utc_date(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects the export file names (dated in UTC, including the leap day and epoch).
    #[test]
    fn utc_dates() {
        assert_eq!(utc_date(0), "1970-01-01");
        assert_eq!(utc_date(951_782_400_000), "2000-02-29");
        assert_eq!(utc_date(1_795_737_600_000), "2026-11-27");
    }

    // Protects "the export matches the store": a CSV cell holding a stored REAL parses back
    // to the same f64, and quoting survives commas, quotes and newlines in dictated text.
    #[test]
    fn csv_cells_round_trip() {
        for x in [0.1 + 0.2, 1.0 / 3.0, 98.6, 0.0, 1e-9] {
            assert_eq!(num(Some(x)).parse::<f64>().ok(), Some(x));
        }
        assert_eq!(num(None), "");
        assert_eq!(csv_cell(r#"a, "b""#), r#""a, ""b""""#);
        assert_eq!(csv_cell("x\ny"), "\"x\ny\"");
    }
}
