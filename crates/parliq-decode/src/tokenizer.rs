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
    /// Encoder frames per streaming chunk, counted from the stream's first (lead-in)
    /// frame. Every output frame of a chunk may see input anywhere in that chunk, so a
    /// token emitted on a lead-in frame can come from take audio later in the same chunk.
    /// `1` for frame-local output.
    pub chunk_frames: u32,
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

    /// Every non-special piece with its id (the vocabulary trie indexes them).
    pub fn pieces(&self) -> impl Iterator<Item = (u32, &str)> {
        self.pieces
            .iter()
            .zip(&self.special)
            .enumerate()
            .filter(|(_, (_, special))| !**special)
            .map(|(i, (p, _))| (i as u32, p.as_str()))
    }

    fn piece(&self, id: u32) -> Option<&str> {
        self.pieces.get(id as usize).map(String::as_str)
    }

    fn is_special(&self, id: u32) -> bool {
        self.special.get(id as usize).copied().unwrap_or(true)
    }

    /// Builds text and words. Words are split at `▁`, joined by one space, with exact byte
    /// ranges into the returned text and frame-derived sample ranges shifted back by the
    /// lead-in. A word is dropped as lead-in only when its last frame's chunk lies wholly
    /// inside the lead-in (that chunk saw nothing but digital zeros). Cache-aware encoders
    /// emit a take's first token on a lead-in frame of the take's first chunk, before the
    /// onset (M2 finding): that word is kept with no sample range; one straddling the
    /// lead-in end starts at 0.
    pub fn words(&self, pieces: &[DecodedPiece], map: &FrameMap) -> Words {
        struct Acc {
            text: String,
            first: u32,
            end: u32,
            anomaly: bool,
            biased: bool,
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
                    biased: false,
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
                g.biased |= p.biased;
            }
        }
        let spf = map.samples_per_frame;
        let lead = map.lead_in_samples;
        let end_cap = map.audio_end.0;
        let chunk = u64::from(map.chunk_frames.max(1));
        let mut out = Words::default();
        for g in groups.into_iter().filter(|g| !g.text.is_empty()) {
            let s0 = u64::from(g.first) * spf;
            let s1 = u64::from(g.end) * spf;
            let last = u64::from(g.end.max(g.first + 1)) - 1;
            if (last / chunk + 1) * chunk * spf <= lead {
                out.lead_in_words_dropped += 1;
                continue;
            }
            let start = (s0.saturating_sub(lead)).min(end_cap);
            let end = s1.saturating_sub(lead).min(end_cap).max(start);
            // Emitted ahead of the onset, before any take sample: its frames say nothing about
            // where in the chunk the word starts, so it has no range. A range at 0 would read
            // as speech at the first sample (03's EarlyFirstWord) when it may be ~0.5 s in.
            let samples = (s1 > lead).then_some(SampleIndex(start)..SampleIndex(end));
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
            if g.biased {
                flags |= WordFlags::VOCAB_BIASED;
            }
            out.words.push(WordToken {
                text: g.text,
                byte_range: Some(b0..b1),
                samples,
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
            biased: false,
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
        chunk_frames: 1,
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

    // Protects the first-word rule (AGENTS.md, 07) against the M2 finding: Nemotron emits a
    // take's first word ("Please" in fixtures/e2e/long/5s.txt) one or two frames before the
    // onset, on a lead-in frame of a chunk that also holds take audio. It is kept, with no
    // sample range (so 03's EarlyFirstWord can't misread it, e2e long-take); only words from
    // chunks that saw nothing but lead-in zeros are dropped.
    #[test]
    fn chunked_lead_in_keeps_words_whose_chunk_saw_the_take() {
        let chunked = |lead_frames: u64| FrameMap {
            samples_per_frame: 1280,
            lead_in_samples: lead_frames * 1280,
            audio_end: SampleIndex(400_000),
            chunk_frames: 14,
        };
        // (lead-in frames, pieces as (id, frame), text, first word's range: none when it was
        // emitted before any take sample)
        type Case<'a> = (u64, &'a [(u32, u32)], &'a str, Option<(u64, u64)>);
        let cases: [Case; 4] = [
            // 160 ms lead-in: "hel lo" on frame 1, inside chunk 0 with the take.
            (2, &[(1, 1), (2, 1), (3, 4)], "hello world", None),
            // 1280 ms lead-in: chunk 1 (frames 14..28) holds the take from frame 16.
            (16, &[(1, 14), (3, 18)], "hel world", None),
            // Two whole chunks of lead-in: a token on frame 20 saw only zeros.
            (28, &[(1, 20), (3, 30)], "world", Some((2560, 3840))),
            // Straddling the lead-in end: unchanged, starts at 0.
            (2, &[(1, 1), (2, 3)], "hello", Some((0, 2560))),
        ];
        for (lead, pieces, text, first) in cases {
            let p: Vec<_> = pieces.iter().map(|&(id, f)| piece(id, f)).collect();
            let w = tok().words(&p, &chunked(lead));
            assert_eq!(w.text, text, "lead {lead}");
            let r = w.words[0].samples.clone();
            assert_eq!(r.map(|r| (r.start.0, r.end.0)), first, "lead {lead}");
        }
    }

    #[test]
    fn bare_word_mark_then_piece_forms_one_word() {
        let p = [piece(6, 3), piece(2, 4), piece(1, 5)];
        let w = tok().words(&p, &MAP);
        assert_eq!(w.text, "lo hel");
    }
}
