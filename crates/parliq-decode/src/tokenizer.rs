//! SentencePiece vocabulary and detokenization (04 §4.3).

use crate::{DecodeError, DecodedPiece};
use parliq_core::{SampleIndex, WordFlags, WordToken};
use smallvec::SmallVec;

const WORD_START: char = '\u{2581}';

/// Piece table loaded from the manifest-pinned `tokenizer.json` / `vocab.json`.
#[derive(Clone, Debug)]
pub struct Tokenizer {
    pieces: Vec<String>,
    special: Vec<bool>,
}

/// How encoder frames map onto the take timeline (frame-derived, not forced-aligned).
#[derive(Clone, Copy, Debug)]
pub struct FrameMap {
    pub samples_per_frame: u64,
    /// Lead-in zeros in front of the take (04 §2.2), removed from every range.
    pub lead_in_samples: u64,
    /// Exclusive end of the take's audio; ranges are clamped to it.
    pub audio_end: SampleIndex,
}

/// Detokenized output: raw `Transcript::text` and its words.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Words {
    pub text: String,
    pub words: Vec<WordToken>,
    /// Words that lay wholly inside the lead-in (trace only).
    pub lead_in_words_dropped: u32,
}

impl Tokenizer {
    pub fn from_pieces(pieces: Vec<String>) -> Self {
        // Backend special tokens (04 §2.1): <unk>, <|…|>, language tags like <nl-NL>.
        let special = pieces
            .iter()
            .map(|p| p.len() > 1 && p.starts_with('<') && p.ends_with('>'))
            .collect();
        Self { pieces, special }
    }

    /// `{"0": "<unk>", "1": "▁t", …}`: ids as keys, pieces as values.
    pub fn from_vocab_json(json: &str) -> Result<Self, DecodeError> {
        let v: serde_json::Value =
            serde_json::from_str(json).map_err(|e| DecodeError::Vocab(e.to_string()))?;
        let obj = v
            .as_object()
            .ok_or_else(|| DecodeError::Vocab("not a JSON object".into()))?;
        let mut pieces = vec![None; obj.len()];
        for (k, p) in obj {
            let id: usize = k
                .parse()
                .map_err(|_| DecodeError::Vocab(format!("id {k:?} is not a number")))?;
            let piece = p
                .as_str()
                .ok_or_else(|| DecodeError::Vocab(format!("piece {id} is not a string")))?;
            let slot = pieces
                .get_mut(id)
                .ok_or_else(|| DecodeError::Vocab(format!("ids are not dense at {id}")))?;
            *slot = Some(piece.to_owned());
        }
        let pieces = pieces
            .into_iter()
            .enumerate()
            .map(|(i, p)| p.ok_or_else(|| DecodeError::Vocab(format!("missing id {i}"))))
            .collect::<Result<_, _>>()?;
        Ok(Self::from_pieces(pieces))
    }

    pub fn len(&self) -> usize {
        self.pieces.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pieces.is_empty()
    }

    pub fn is_word_start(&self, id: u32) -> bool {
        self.piece(id).is_some_and(|p| p.starts_with(WORD_START))
    }

    /// Visible characters of a piece, without the word-start mark.
    pub fn piece_len(&self, id: u32) -> usize {
        self.piece(id)
            .map_or(0, |p| p.trim_start_matches(WORD_START).chars().count())
    }

    fn piece(&self, id: u32) -> Option<&str> {
        self.pieces.get(id as usize).map(String::as_str)
    }

    fn is_special(&self, id: u32) -> bool {
        self.special.get(id as usize).copied().unwrap_or(true)
    }

    /// Builds text and words. Words are split at `▁`, joined by one space, with exact byte
    /// ranges into the returned text and frame-derived sample ranges shifted back by the
    /// lead-in. A word wholly inside the lead-in is dropped; one straddling it starts at 0.
    pub fn words(&self, pieces: &[DecodedPiece], map: &FrameMap) -> Words {
        struct Acc {
            text: String,
            first: u32,
            end: u32,
            anomaly: bool,
        }
        let mut groups: Vec<Acc> = Vec::new();
        let mut open = false;
        for p in pieces {
            if self.is_special(p.id) {
                continue;
            }
            let Some(raw) = self.piece(p.id) else {
                continue;
            };
            let starts = raw.starts_with(WORD_START);
            let body = raw.trim_start_matches(WORD_START);
            let end = p.start_frame + u32::from(p.frame_span);
            if starts || !open {
                groups.push(Acc {
                    text: String::new(),
                    first: p.start_frame,
                    end,
                    anomaly: false,
                });
                open = true;
            }
            if let Some(g) = groups.last_mut() {
                // A bare `▁` piece only marks a boundary; its frames don't start the word.
                if g.text.is_empty() {
                    g.first = p.start_frame;
                }
                g.text.push_str(body);
                g.end = end;
                g.anomaly |= p.duration_anomaly;
            }
        }
        let spf = map.samples_per_frame;
        let lead = map.lead_in_samples;
        let end_cap = map.audio_end.0;
        let mut out = Words::default();
        for g in groups.into_iter().filter(|g| !g.text.is_empty()) {
            let s0 = u64::from(g.first) * spf;
            let s1 = u64::from(g.end) * spf;
            if s1 <= lead {
                out.lead_in_words_dropped += 1;
                continue;
            }
            let start = (s0.saturating_sub(lead)).min(end_cap);
            let end = (s1 - lead).min(end_cap).max(start);
            if !out.text.is_empty() {
                out.text.push(' ');
            }
            let b0 = u32::try_from(out.text.len()).unwrap_or(u32::MAX);
            out.text.push_str(&g.text);
            let b1 = u32::try_from(out.text.len()).unwrap_or(u32::MAX);
            let mut flags = WordFlags::FRAME_DERIVED;
            if g.anomaly {
                flags |= WordFlags::DURATION_ANOMALY;
            }
            out.words.push(WordToken {
                text: g.text,
                byte_range: Some(b0..b1),
                samples: Some(SampleIndex(start)..SampleIndex(end)),
                confidence: None,
                alternates: SmallVec::new(),
                flags,
                speaker: None,
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(id: u32, frame: u32) -> DecodedPiece {
        DecodedPiece {
            id,
            start_frame: frame,
            frame_span: 1,
            log_prob: 0.0,
            normalized_entropy: 0.0,
            top2_margin: 0.0,
            alt_token: None,
            duration_anomaly: false,
        }
    }

    fn tok() -> Tokenizer {
        let v = r#"{"0":"<unk>","1":"▁hel","2":"lo","3":"▁world","4":".","5":"<nl-NL>","6":"▁"}"#;
        Tokenizer::from_vocab_json(v).unwrap()
    }

    const MAP: FrameMap = FrameMap {
        samples_per_frame: 1280,
        lead_in_samples: 2560,
        audio_end: SampleIndex(40_000),
    };

    // Protects 04 §2.1 (specials stripped) and §4.3 (exact raw byte ranges for 07 S0).
    #[test]
    fn words_join_pieces_strip_specials_and_carry_byte_ranges() {
        let p = [
            piece(5, 2),
            piece(1, 3),
            piece(2, 4),
            piece(0, 5),
            piece(3, 6),
            piece(4, 9),
        ];
        let w = tok().words(&p, &MAP);
        assert_eq!(w.text, "hello world.");
        let ranges: Vec<_> = w
            .words
            .iter()
            .map(|x| x.byte_range.clone().unwrap())
            .collect();
        assert_eq!(ranges, [0..5, 6..12]);
        for x in &w.words {
            let r = x.byte_range.clone().unwrap();
            assert_eq!(&w.text[r.start as usize..r.end as usize], x.text);
        }
        // hello: frames 3..5 -> samples 3840..6400, minus the 2560 lead-in.
        assert_eq!(
            w.words[0].samples,
            Some(SampleIndex(1280)..SampleIndex(3840))
        );
    }

    // Protects 04 §2.2 lead-in offset rule: drop words inside the lead-in, clamp straddlers.
    #[test]
    fn lead_in_words_dropped_and_straddler_clamped_to_zero() {
        let p = [piece(3, 0), piece(1, 1), piece(2, 2)];
        let w = tok().words(&p, &MAP);
        assert_eq!(
            w.lead_in_words_dropped, 1,
            "'world' at frame 0 lies in the lead-in"
        );
        assert_eq!(w.text, "hello");
        assert_eq!(w.words[0].samples, Some(SampleIndex(0)..SampleIndex(1280)));
    }

    #[test]
    fn bare_word_mark_then_piece_forms_one_word() {
        let p = [piece(6, 3), piece(2, 4), piece(1, 5)];
        let w = tok().words(&p, &MAP);
        assert_eq!(w.text, "lo hel");
    }
}
