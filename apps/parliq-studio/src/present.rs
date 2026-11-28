//! What History shows, as plain strings and byte ranges (13 §3.3.2, 06 outcome wording).
//! No Rune types here: the view turns these into elements.

use parliq_core::{
    CleanRecord, CoverageCause, DeliveryEvidence, DeliveryOutcome, OnsetEvidence, Patch,
    PatchClass, Reason, Stage, StartCoverage,
};
use parliq_store::{
    HistoryRow, OutputRowState, TakeDetail, TakeRowState, TakeSummary, TranscriptPurpose,
};

/// One glyph per 250 ms of audio (13 §3.3.2 audio player).
pub const WAVE_BIN_MS: u64 = 250;
const WAVE_GLYPHS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
const SAMPLE_RATE: u64 = 16_000;

/// `m:ss`.
pub fn clock(ms: u64) -> String {
    let s = (ms + 500) / 1000;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Words in dictated text (the list's word count).
pub fn words(text: &str) -> usize {
    text.split_whitespace().count()
}

/// The list's first line: the final text's first line.
pub fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default().trim()
}

/// The app column: the display name, else the last part of the bundle ID.
pub fn app_label(name: Option<&str>, bundle: Option<&str>) -> String {
    name.map(str::to_owned)
        .or_else(|| bundle.and_then(|b| b.rsplit('.').next()).map(str::to_owned))
        .unwrap_or_else(|| "—".into())
}

/// The row's badges, in the order 13 §3.3.2 lists them.
pub fn row_badges(r: &HistoryRow) -> String {
    let mut b: Vec<String> = Vec::new();
    if r.held > 0 {
        b.push(format!("◆{}", r.held));
    }
    if r.edited {
        b.push("✎".into());
    }
    match r.output {
        OutputRowState::Draft => b.push("⌁".into()),
        OutputRowState::Unconfirmed => b.push("→".into()),
        _ => {}
    }
    if r.start_marked {
        b.push("✂?".into());
    }
    if r.state == TakeRowState::Cancelled || r.output == OutputRowState::Cancelled {
        b.push("×".into());
    }
    if r.pinned {
        b.push("▣".into());
    }
    if r.dump_takes > 1 {
        b.push(format!("+{}", r.dump_takes));
    }
    b.join(" ")
}

/// The list's text column: the first line, or what the take ended as.
pub fn row_text(r: &HistoryRow) -> String {
    if r.text_purged {
        return "text removed (retention)".into();
    }
    let line = first_line(&r.final_text);
    if !line.is_empty() {
        return line.to_owned();
    }
    match (r.state, r.output) {
        (TakeRowState::Cancelled, _) | (_, OutputRowState::Cancelled) => "cancelled".into(),
        (TakeRowState::Silent, _) | (_, OutputRowState::Empty) => "heard nothing".into(),
        (TakeRowState::Capturing, _) | (_, OutputRowState::Pending) => "in progress".into(),
        _ => "—".into(),
    }
}

/// The outcome line in 06's terms.
pub fn outcome_line(d: &TakeDetail) -> String {
    let s = &d.summary;
    let attempt = d.automatic();
    let reason = || {
        attempt
            .and_then(|a| a.reason.clone())
            .unwrap_or_else(|| "no reason recorded".into())
    };
    let base = match (s.state, s.output) {
        (TakeRowState::Cancelled, _) | (_, OutputRowState::Cancelled) => "cancelled ×".to_owned(),
        (TakeRowState::Silent, _) | (_, OutputRowState::Empty) => "heard nothing".to_owned(),
        (_, OutputRowState::Draft) => format!("kept as draft ⌁ ({})", reason()),
        (_, OutputRowState::Pending) => "pending".to_owned(),
        _ => match attempt.and_then(|a| a.outcome.zip(a.evidence)) {
            Some((DeliveryOutcome::Inserted, DeliveryEvidence::ExactText)) => {
                "pasted ✓ (exact text)".into()
            }
            Some((DeliveryOutcome::Inserted, DeliveryEvidence::CaretAndSelection)) => {
                "pasted ✓ (caret moved as expected)".into()
            }
            Some((DeliveryOutcome::Inserted, _)) => "pasted ✓".into(),
            Some((DeliveryOutcome::Unconfirmed, DeliveryEvidence::ObservedMismatch)) => {
                "sent → (couldn't verify: text differed)".into()
            }
            Some((DeliveryOutcome::Unconfirmed, DeliveryEvidence::CrashUncertain)) => {
                "sent → (couldn't verify: the agent stopped)".into()
            }
            Some((DeliveryOutcome::Unconfirmed, _)) => "sent → (no proof available)".into(),
            Some((DeliveryOutcome::Draft, _)) => format!("kept as draft ⌁ ({})", reason()),
            Some((DeliveryOutcome::Failed, _)) => format!("failed ! ({})", reason()),
            None => "no delivery recorded".into(),
        },
    };
    // screen review 2026-11-28 #11: never claim a newer held-override or re-run version was
    // pasted when only the original version was delivered.
    let latest = d.latest();
    let label = match latest.map(|v| v.purpose) {
        Some(TranscriptPurpose::HeldOverride) => {
            format!("held edit applied · not pasted (original: {base})")
        }
        Some(TranscriptPurpose::Rerun | TranscriptPurpose::CleanupRerun) => {
            format!("re-run · not pasted (original: {base})")
        }
        Some(TranscriptPurpose::Kept) => {
            format!("edited · not pasted (original: {base})")
        }
        _ if latest.is_some_and(|v| {
            attempt
                .and_then(|a| a.version)
                .is_some_and(|delivered| delivered != v.id)
        }) =>
        {
            format!("updated · not pasted (original: {base})")
        }
        _ => base,
    };
    let latency = latest
        .and_then(|v| v.timing["key_up_to_transcript_ns"].as_u64())
        .map(|ns| format!(" · {} ms key-up→transcript", ns / 1_000_000));
    format!("{label}{}", latency.unwrap_or_default())
}

fn cause_text(c: CoverageCause) -> &'static str {
    match c {
        CoverageCause::Cold => "cold start",
        CoverageCause::RingGap => "warm ring gap",
        CoverageCause::StaleEpoch => "stale epoch",
        CoverageCause::DelayedArm => "delayed arm",
        CoverageCause::Unknown => "unknown after recovery",
    }
}

/// The coverage marks (`✂?` and `◆ start may be cut`): which applied, and how much of the
/// start wasn't covered. Empty for a fully covered take.
pub fn coverage_lines(s: &TakeSummary) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(StartCoverage::Partial { cause }) = s.coverage {
        let ms = s.start_uncovered_us.unwrap_or(0) as f64 / 1000.0;
        out.push(format!(
            "✂? start not fully covered · {ms:.0} ms uncovered ({})",
            cause_text(cause)
        ));
    }
    if let Some(e) = s.clip_suspected {
        let why = match e {
            OnsetEvidence::EarlyGate => "speech at the first samples",
            OnsetEvidence::EarlyFirstWord => "first word at the first samples",
        };
        out.push(format!("◆ start may be cut ({why})"));
    }
    out
}

/// Text with byte-range decorations, for one Rune text element.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Marked {
    pub text: String,
    /// Deleted source text: struck, in ash.
    pub struck: Vec<(usize, usize)>,
    /// Term snaps: boxed `⟦…⟧`.
    pub boxed: Vec<(usize, usize)>,
    /// Numbers: underlined 1 px.
    pub underlined: Vec<(usize, usize)>,
}

impl Marked {
    fn push(&mut self, s: &str) -> (usize, usize) {
        let start = self.text.len();
        self.text.push_str(s);
        (start, self.text.len())
    }
}

fn is_term(p: &Patch) -> bool {
    matches!(p.reason, Reason::Term { .. }) || matches!(p.stage, Stage::S6Snap)
}

/// The raw → clean diff (13 §3.3.2): the source with each applied patch shown in place,
/// deletions struck, insertions in fg, term snaps as `⟦heard⟧→Term`, numbers underlined.
/// Whitespace-only patches are shown as their result. Overlapping patches (which cleanup
/// never emits) are skipped rather than drawn wrong.
pub fn diff(rec: &CleanRecord) -> Marked {
    let src = rec.source.as_str();
    let mut patches: Vec<&Patch> = rec.applied.iter().collect();
    patches.sort_by_key(|p| (p.span.start, p.span.end));
    let mut m = Marked::default();
    let mut pos = 0usize;
    for p in patches {
        let (start, end) = (p.span.start as usize, p.span.end as usize);
        let (Some(old), true) = (src.get(start..end), start >= pos) else {
            continue;
        };
        m.push(&src[pos..start]);
        pos = end;
        let new = p.replacement.as_ref();
        if p.class == PatchClass::Whitespace {
            m.push(new);
        } else if is_term(p) && !old.is_empty() {
            let r = m.push(&format!("⟦{old}⟧"));
            m.boxed.push(r);
            m.push(&format!("→{new}"));
        } else {
            if !old.is_empty() {
                let r = m.push(old);
                m.struck.push(r);
            }
            if !new.is_empty() {
                if !old.is_empty() {
                    m.push(" ");
                }
                let r = m.push(new);
                if p.class == PatchClass::Numeric {
                    m.underlined.push(r);
                }
            }
        }
    }
    m.push(&src[pos.min(src.len())..]);
    m
}

/// One "kept as said" item: what was held back, what applying it would change it to, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldLine {
    pub detail: String,
    pub said: String,
    pub proposed: String,
    pub rule: String,
}

pub fn held_lines(rec: &CleanRecord) -> Vec<HeldLine> {
    rec.held_back
        .iter()
        .map(|h| {
            let span = h.patch.span.start as usize..h.patch.span.end as usize;
            HeldLine {
                detail: h.detail.to_string(),
                said: rec.source.get(span).unwrap_or_default().trim().to_owned(),
                proposed: h.patch.replacement.to_string(),
                rule: h.patch.rule.to_string(),
            }
        })
        .collect()
}

/// Peak magnitude per 250 ms bin.
pub fn peaks(pcm: &[i16]) -> Vec<u16> {
    let bin = (SAMPLE_RATE * WAVE_BIN_MS / 1000) as usize;
    pcm.chunks(bin)
        .map(|c| c.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0))
        .collect()
}

/// The ASCII waveform: one glyph per bin, scaled to the loudest bin.
pub fn waveform(peaks: &[u16]) -> String {
    let max = peaks.iter().copied().max().unwrap_or(0).max(1) as f32;
    peaks
        .iter()
        .map(|&p| {
            let i = ((p as f32 / max) * (WAVE_GLYPHS.len() - 1) as f32).round() as usize;
            WAVE_GLYPHS[i.min(WAVE_GLYPHS.len() - 1)]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use parliq_core::{Authority, CleanPath, GuardReport, PatchId, RuleId};

    fn patch(span: std::ops::Range<u32>, new: &str, class: PatchClass, stage: Stage) -> Patch {
        Patch {
            id: PatchId(0),
            span,
            replacement: new.into(),
            stage,
            rule: RuleId::borrowed("filler.um"),
            class,
            authority: Authority::Rule,
            reason: Reason::Filler,
            evidence: None,
        }
    }

    fn record(source: &str, applied: Vec<Patch>) -> CleanRecord {
        CleanRecord {
            source: source.into(),
            text: String::new(),
            path: CleanPath::Patched,
            applied,
            held_back: vec![],
            suggestions: vec![],
            heard_nothing: false,
            report: GuardReport::default(),
            rules_revision: 1,
            language: None,
        }
    }

    // Protects 13 §3.3.2's raw → clean diff: byte ranges stay on the right characters
    // (multi-byte text included) for deletions, term snaps and numbers, and an overlapping
    // patch is skipped instead of corrupting the text.
    #[test]
    fn diff_marks_deletions_terms_and_numbers() {
        let src = "um so oh marky café has two bugs";
        let rec = record(
            src,
            vec![
                patch(6..14, "Omarchy", PatchClass::Lexical, Stage::S6Snap),
                patch(0..3, "", PatchClass::Deletion, Stage::S3Filler),
                patch(25..28, "2", PatchClass::Numeric, Stage::S7Number),
                patch(1..4, "x", PatchClass::Deletion, Stage::S3Filler), // overlaps 0..3
            ],
        );
        let m = diff(&rec);
        assert_eq!(m.text, "um so ⟦oh marky⟧→Omarchy café has two 2 bugs");
        let at = |r: &(usize, usize)| &m.text[r.0..r.1];
        assert_eq!(m.struck.iter().map(at).collect::<Vec<_>>(), ["um ", "two"]);
        assert_eq!(m.boxed.iter().map(at).collect::<Vec<_>>(), ["⟦oh marky⟧"]);
        assert_eq!(m.underlined.iter().map(at).collect::<Vec<_>>(), ["2"]);
    }

    // Protects 13 §3.3.2's ASCII waveform: one glyph per 250 ms, scaled to the loudest
    // bin, silence at the floor glyph.
    #[test]
    fn waveform_has_one_glyph_per_quarter_second() {
        let mut pcm = vec![0i16; 4_000]; // 250 ms of silence
        pcm.extend(std::iter::repeat_n(16_000i16, 4_000));
        pcm.extend(std::iter::repeat_n(-8_000i16, 2_000)); // a partial last bin
        let p = peaks(&pcm);
        assert_eq!(p, [0, 16_000, 8_000]);
        assert_eq!(waveform(&p), "▁█▅");
        assert_eq!(waveform(&[]), "");
    }

    // screen review 2026-11-28 #7: kept-as-said lines include the proposed replacement so
    // the user can see what `[A apply]` will change before clicking it.
    #[test]
    fn held_lines_include_proposed_replacement() {
        let mut rec = record("ship it on friday", vec![]);
        rec.held_back.push(parliq_core::HeldBack {
            patch: patch(11..17, "5", PatchClass::Lexical, Stage::S5Dictionary),
            by: parliq_core::HeldBy::Refusal(RuleId::borrowed("number")),
            detail: "number changed".into(),
        });
        let lines = held_lines(&rec);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].said, "friday");
        assert_eq!(lines[0].proposed, "5");
    }

    // screen review 2026-11-28 #11: once a held override or re-run creates a newer version,
    // outcome_line must not label that un-pasted version as `pasted ✓ (exact text)`.
    #[test]
    fn outcome_line_distinguishes_override_and_rerun_from_pasted_original() {
        use parliq_core::{
            AudioArtifactId, DeliveryAttemptId, DumpId, Sha256, TakeId, TranscriptVersionId,
        };
        use parliq_store::{
            AttemptDetail, AttemptSource, AudioInfo, AudioRowState, CleanData, VersionDetail,
        };

        let v1 = TranscriptVersionId::new();
        let v2 = TranscriptVersionId::new();
        let make_ver = |id, ordinal, purpose| VersionDetail {
            id,
            ordinal,
            purpose,
            parent: None,
            created_at_ms: 0,
            model_id: "nemotron-en".into(),
            model_sha256: Sha256([0; 32]),
            rule_revision: 1,
            raw_text: "hello".into(),
            clean_text: "Hello.".into(),
            kept_text: None,
            clean: CleanData::Absent,
            timing: serde_json::Value::Null,
        };
        let mut detail = TakeDetail {
            summary: TakeSummary {
                take: TakeId::new(),
                dump: DumpId::new(),
                ordinal: 1,
                revision: 1,
                state: TakeRowState::Complete,
                output: OutputRowState::Inserted,
                audio: AudioRowState::Sealed,
                capture_start: None,
                coverage: None,
                start_uncovered_us: None,
                sample_ready_us: None,
                ready_cue_us: None,
                clip_suspected: None,
            },
            accepted_at_ms: 0,
            app_name: None,
            app_bundle_id: None,
            audio: AudioInfo {
                artifact: AudioArtifactId::new(),
                state: AudioRowState::Sealed,
                samples: None,
                sha256: None,
            },
            key_up_sample: None,
            fence_sample: None,
            model: None,
            settings_revision: 1,
            rule_revision: 1,
            timing: serde_json::Value::Null,
            pinned: false,
            text_purged: false,
            versions: vec![make_ver(v1, 1, TranscriptPurpose::Original)],
            attempts: vec![AttemptDetail {
                id: DeliveryAttemptId::new(),
                created_at_ms: 0,
                source: AttemptSource::Automatic,
                version: Some(v1),
                outcome: Some(DeliveryOutcome::Inserted),
                evidence: Some(DeliveryEvidence::ExactText),
                clipboard: None,
                route: None,
                target_name: None,
                reason: None,
                payload_bytes: None,
            }],
        };
        assert_eq!(outcome_line(&detail), "pasted ✓ (exact text)");

        detail
            .versions
            .push(make_ver(v2, 2, TranscriptPurpose::HeldOverride));
        assert_eq!(
            outcome_line(&detail),
            "held edit applied · not pasted (original: pasted ✓ (exact text))"
        );

        detail.versions.last_mut().unwrap().purpose = TranscriptPurpose::Rerun;
        assert_eq!(
            outcome_line(&detail),
            "re-run · not pasted (original: pasted ✓ (exact text))"
        );
    }
}
