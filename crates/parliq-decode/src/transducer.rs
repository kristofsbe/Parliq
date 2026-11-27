//! Greedy TDT / RNN-T decoding (04 §4.2).

use crate::{BiasState, DecodeError, Tokenizer};

/// Most symbols emitted at one encoder frame before the loop forces a step.
pub const MAX_SYMBOLS_PER_STEP: usize = 10;

/// Immutable shape of one decoder network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecoderSpec {
    pub blank_id: u32,
    /// Non-blank pieces; logits carry `vocab_size + 1` token slots (blank last).
    pub vocab_size: usize,
    pub enc_dim: usize,
    /// Predictor output width (the LSTM hidden size).
    pub pred_dim: usize,
    pub lstm_layers: usize,
    /// Empty for RNN-T; e.g. `[0, 1, 2, 3, 4]` for TDT.
    pub duration_bins: Vec<u8>,
}

impl DecoderSpec {
    pub fn logits_len(&self) -> usize {
        self.vocab_size + 1 + self.duration_bins.len()
    }
}

/// Recurrent state of the prediction network, `[layers, hidden]` row-major.
#[derive(Clone, Debug, PartialEq)]
pub struct LstmState {
    pub h: Vec<f32>,
    pub c: Vec<f32>,
}

/// Mutable per-take decoder state, carried across chunks.
#[derive(Clone, Debug)]
pub struct DecoderState {
    pub lstm: LstmState,
    /// Predictor output for the last emitted token (blank at the start).
    pub pred_out: Vec<f32>,
    /// TDT jump that crossed the previous chunk boundary.
    pub carry_frame_skip: usize,
}

impl DecoderState {
    /// Zero state primed with the blank context, the predictor's start symbol.
    pub fn start(runner: &mut dyn DecoderRunner) -> Result<Self, DecodeError> {
        let spec = runner.spec().clone();
        let n = spec.lstm_layers * spec.pred_dim;
        let mut s = Self {
            lstm: LstmState {
                h: vec![0.0; n],
                c: vec![0.0; n],
            },
            pred_out: vec![0.0; spec.pred_dim],
            carry_frame_skip: 0,
        };
        runner.step_predictor(spec.blank_id, &mut s.lstm, &mut s.pred_out)?;
        Ok(s)
    }
}

/// Preallocated per-step buffers, reused across frames.
#[derive(Clone, Debug)]
pub struct DecoderScratch {
    pub logits_buf: Vec<f32>,
}

impl DecoderScratch {
    pub fn new(spec: &DecoderSpec) -> Self {
        Self {
            logits_buf: vec![0.0; spec.logits_len()],
        }
    }
}

/// One emitted piece with its encoder-frame position and score evidence.
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedPiece {
    pub id: u32,
    pub start_frame: u32,
    pub frame_span: u16,
    pub log_prob: f32,
    pub normalized_entropy: f32,
    pub top2_margin: f32,
    pub alt_token: Option<(u32, f32)>,
    pub duration_anomaly: bool,
    /// Spelled by a vocabulary shadow that replaced greedy's pieces (04 §8.1).
    pub biased: bool,
}

/// The single-step network. Native runners stay on the engine thread, so no `Send` bound
/// (04 §2.2).
pub trait DecoderRunner {
    fn spec(&self) -> &DecoderSpec;

    /// Advances the prediction network by `token_id`, writing its output into `pred_out`.
    fn step_predictor(
        &mut self,
        token_id: u32,
        state: &mut LstmState,
        pred_out: &mut [f32],
    ) -> Result<(), DecodeError>;

    /// Joint logits (vocab + blank [+ duration bins]) for one encoder frame.
    fn step_joint(
        &mut self,
        enc_t: &[f32],
        pred_out: &[f32],
        logits_out: &mut [f32],
    ) -> Result<(), DecodeError>;

    /// Called once per chunk before its frames are decoded (`[t_len, enc_dim]` row-major), so
    /// a runner can prepare per-frame work in one batch. A hint only: `step_joint` must give
    /// the same result whether or not it was called.
    fn begin_chunk(&mut self, _enc_frames: &[f32], _t_len: usize) -> Result<(), DecodeError> {
        Ok(())
    }
}

/// Decodes `t_len` encoder frames (`[t_len, enc_dim]` row-major) greedily, appending pieces.
/// `base_enc_frame` is the take-timeline index of frame 0 of this chunk.
#[allow(clippy::too_many_arguments)]
pub fn decode_transducer_chunk(
    runner: &mut dyn DecoderRunner,
    tokenizer: &Tokenizer,
    enc_frames: &[f32],
    t_len: usize,
    base_enc_frame: u32,
    state: &mut DecoderState,
    scratch: &mut DecoderScratch,
    out: &mut Vec<DecodedPiece>,
) -> Result<(), DecodeError> {
    decode_transducer_chunk_biased(
        runner,
        tokenizer,
        enc_frames,
        t_len,
        base_enc_frame,
        state,
        scratch,
        out,
        None,
    )
}

/// [`decode_transducer_chunk`] with optional vocabulary shadows (04 §8.1). `out` must be
/// the take's whole piece list: an accepted shadow rewrites pieces emitted in earlier
/// chunks. Call [`BiasState::finish`] after the last chunk. Ignored for TDT.
#[allow(clippy::too_many_arguments)]
pub fn decode_transducer_chunk_biased(
    runner: &mut dyn DecoderRunner,
    tokenizer: &Tokenizer,
    enc_frames: &[f32],
    t_len: usize,
    base_enc_frame: u32,
    state: &mut DecoderState,
    scratch: &mut DecoderScratch,
    out: &mut Vec<DecodedPiece>,
    bias: Option<&mut BiasState>,
) -> Result<(), DecodeError> {
    let spec = runner.spec().clone();
    let (blank, vocab, dim) = (spec.blank_id, spec.vocab_size, spec.enc_dim);
    if enc_frames.len() < t_len * dim {
        return Err(DecodeError::Shape(format!(
            "{} encoder values for {t_len} frames of {dim}",
            enc_frames.len()
        )));
    }
    if scratch.logits_buf.len() != spec.logits_len() {
        return Err(DecodeError::Shape("scratch sized for another spec".into()));
    }
    runner.begin_chunk(&enc_frames[..t_len * dim], t_len)?;
    let durs = spec.duration_bins.as_slice();
    let mut bias = bias.filter(|_| durs.is_empty());
    let mut t = state.carry_frame_skip;
    while t < t_len {
        let enc_t = &enc_frames[t * dim..(t + 1) * dim];
        let frame = base_enc_frame + u32::try_from(t).unwrap_or(u32::MAX);
        let mut emitted = 0usize;
        let mut advanced = false;
        while emitted < MAX_SYMBOLS_PER_STEP {
            runner.step_joint(enc_t, &state.pred_out, &mut scratch.logits_buf)?;
            let stats = log_softmax_stats(&scratch.logits_buf[..=vocab]);
            let jump = if durs.is_empty() {
                usize::from(stats.best == blank)
            } else {
                usize::from(durs[argmax(&scratch.logits_buf[vocab + 1..]) as usize])
            };
            let piece = DecodedPiece {
                id: stats.best,
                start_frame: frame,
                frame_span: u16::try_from(jump.max(1)).unwrap_or(u16::MAX),
                log_prob: stats.best_lp,
                normalized_entropy: stats.entropy,
                top2_margin: stats.best_lp - stats.second_lp,
                alt_token: (stats.second != blank).then_some((stats.second, stats.second_lp)),
                duration_anomaly: !durs.is_empty()
                    && jump >= 3
                    && tokenizer.piece_len(stats.best) <= 2,
                biased: false,
            };
            if let Some(b) = bias.as_deref_mut() {
                let logits = &scratch.logits_buf[..=vocab];
                let word_start = stats.best != blank && tokenizer.is_word_start(stats.best);
                // A word starting on a fresh frame is where shadows are judged; a win swaps
                // the predictor state, so this frame's joint is redone.
                if word_start && emitted == 0 && b.judge(state, out, false) {
                    continue;
                }
                b.ride(runner, logits, &piece, blank, state)?;
                if word_start {
                    b.spawn(runner, logits, &piece, state, out.len())?;
                }
                b.greedy_step(stats.best_lp);
            }
            if stats.best == blank {
                t += jump.max(1);
                advanced = true;
                break;
            }
            out.push(piece);
            runner.step_predictor(stats.best, &mut state.lstm, &mut state.pred_out)?;
            emitted += 1;
            if jump > 0 {
                t += jump;
                advanced = true;
                break;
            }
        }
        if !advanced {
            t += 1;
        }
        if let Some(b) = bias.as_deref_mut() {
            b.advance_frame(runner, enc_t, frame, blank, vocab)?;
            if emitted == 0 && b.judge_at_rest() {
                b.judge(state, out, true);
            }
        }
    }
    state.carry_frame_skip = t.saturating_sub(t_len);
    Ok(())
}

pub(crate) struct Stats {
    pub best: u32,
    pub best_lp: f32,
    pub second: u32,
    pub second_lp: f32,
    /// Entropy of the token distribution divided by `ln(n)`, in [0, 1].
    pub entropy: f32,
}

fn argmax(v: &[f32]) -> u32 {
    let mut best = 0usize;
    for (i, x) in v.iter().enumerate() {
        if *x > v[best] {
            best = i;
        }
    }
    u32::try_from(best).unwrap_or(0)
}

/// Best and second token with log-probabilities and normalized entropy, in two passes.
pub(crate) fn log_softmax_stats(logits: &[f32]) -> Stats {
    let (mut b, mut s) = (0usize, usize::MAX);
    for (i, &x) in logits.iter().enumerate() {
        if x > logits[b] {
            s = b;
            b = i;
        } else if i != b && (s == usize::MAX || x > logits[s]) {
            s = i;
        }
    }
    let max = logits[b];
    let mut sum = 0.0f64;
    let mut weighted = 0.0f64;
    for &x in logits {
        let z = f64::from(x - max);
        let e = z.exp();
        sum += e;
        weighted += e * z;
    }
    let log_z = sum.ln();
    // H = log Z - E[z], with z = logit - max.
    let h = log_z - weighted / sum;
    let n = logits.len().max(2) as f64;
    let lp = |i: usize| (f64::from(logits[i] - max) - log_z) as f32;
    let s = if s == usize::MAX { b } else { s };
    Stats {
        best: u32::try_from(b).unwrap_or(0),
        best_lp: lp(b),
        second: u32::try_from(s).unwrap_or(0),
        second_lp: lp(s),
        entropy: (h / n.ln()).clamp(0.0, 1.0) as f32,
    }
}

#[cfg(test)]
mod tests {
    //! The mandatory decoder golden tests (04 §4.2): zero-duration TDT emission, blank
    //! advance, the symbol cap with and without a jump, and cross-chunk carry.
    use super::*;

    /// Scripted network: each joint call pops the next (token, duration index).
    struct Script {
        spec: DecoderSpec,
        steps: Vec<(u32, usize)>,
        joints: usize,
        predicted: Vec<u32>,
    }

    impl Script {
        fn new(durs: &[u8], steps: &[(u32, usize)]) -> Self {
            Self {
                spec: DecoderSpec {
                    blank_id: 4,
                    vocab_size: 4,
                    enc_dim: 1,
                    pred_dim: 1,
                    lstm_layers: 1,
                    duration_bins: durs.to_vec(),
                },
                steps: steps.iter().rev().copied().collect(),
                joints: 0,
                predicted: Vec::new(),
            }
        }
    }

    impl DecoderRunner for Script {
        fn spec(&self) -> &DecoderSpec {
            &self.spec
        }
        fn step_predictor(
            &mut self,
            token: u32,
            _: &mut LstmState,
            _: &mut [f32],
        ) -> Result<(), DecodeError> {
            self.predicted.push(token);
            Ok(())
        }
        fn step_joint(&mut self, _: &[f32], _: &[f32], out: &mut [f32]) -> Result<(), DecodeError> {
            self.joints += 1;
            let (tok, dur) = self.steps.pop().unwrap_or((4, 0));
            out.fill(0.0);
            out[tok as usize] = 10.0;
            if out.len() > 5 {
                out[5 + dur] = 10.0;
            }
            Ok(())
        }
    }

    fn tok() -> Tokenizer {
        Tokenizer::from_pieces(["▁a", "b", "▁c", "."].map(String::from).to_vec())
    }

    fn run(
        r: &mut Script,
        frames: usize,
        state: Option<DecoderState>,
    ) -> (Vec<u32>, Vec<u32>, DecoderState) {
        let mut state = match state {
            Some(s) => s,
            None => DecoderState::start(r).unwrap(),
        };
        let mut scratch = DecoderScratch::new(&r.spec.clone());
        let mut out = Vec::new();
        let enc = vec![0.0; frames];
        decode_transducer_chunk(
            r,
            &tok(),
            &enc,
            frames,
            0,
            &mut state,
            &mut scratch,
            &mut out,
        )
        .unwrap();
        (
            out.iter().map(|p| p.id).collect(),
            out.iter().map(|p| p.start_frame).collect(),
            state,
        )
    }

    #[test]
    fn rnnt_blank_advances_one_frame_and_tokens_stay() {
        // frame0: a, b, blank; frame1: blank; frame2: c, blank
        let mut r = Script::new(&[], &[(0, 0), (1, 0), (4, 0), (4, 0), (2, 0), (4, 0)]);
        let (ids, frames, _) = run(&mut r, 3, None);
        assert_eq!(ids, [0, 1, 2]);
        assert_eq!(frames, [0, 0, 2]);
        assert_eq!(
            r.predicted,
            [4, 0, 1, 2],
            "predictor starts on blank, then each emission"
        );
    }

    #[test]
    fn tdt_zero_duration_emits_in_place_then_jumps() {
        // durs [0,1,2,3,4]: a@0 dur0, b@0 dur2 -> t=2, blank dur1 -> t=3, c@3 dur4 -> t=7
        let mut r = Script::new(&[0, 1, 2, 3, 4], &[(0, 0), (1, 2), (4, 1), (2, 4)]);
        let (ids, frames, state) = run(&mut r, 5, None);
        assert_eq!(ids, [0, 1, 2]);
        assert_eq!(frames, [0, 0, 3]);
        assert_eq!(
            state.carry_frame_skip, 2,
            "jump past the chunk carries over"
        );
    }

    #[test]
    fn symbol_cap_without_jump_advances_exactly_once() {
        let mut steps = vec![(0, 0); MAX_SYMBOLS_PER_STEP];
        steps.push((4, 1));
        let mut r = Script::new(&[0, 1, 2, 3, 4], &steps);
        let (ids, frames, state) = run(&mut r, 2, None);
        assert_eq!(ids.len(), MAX_SYMBOLS_PER_STEP);
        assert!(frames.iter().all(|f| *f == 0));
        // Frame 0 hits the cap (forced +1), frame 1 sees blank dur 1 -> t=2, no carry.
        assert_eq!(r.joints, MAX_SYMBOLS_PER_STEP + 1);
        assert_eq!(state.carry_frame_skip, 0);
    }

    #[test]
    fn jump_on_last_allowed_symbol_is_not_doubled() {
        let mut steps = vec![(0, 0); MAX_SYMBOLS_PER_STEP - 1];
        steps.push((1, 1)); // the 10th symbol jumps one frame itself
        steps.push((4, 1));
        let mut r = Script::new(&[0, 1, 2, 3, 4], &steps);
        let (ids, frames, _) = run(&mut r, 2, None);
        assert_eq!(ids.len(), MAX_SYMBOLS_PER_STEP);
        assert_eq!(frames.last(), Some(&0));
        assert_eq!(
            r.joints,
            MAX_SYMBOLS_PER_STEP + 1,
            "frame 1 decoded once, not skipped"
        );
    }

    #[test]
    fn carry_skip_is_consumed_by_the_next_chunk() {
        let mut r = Script::new(&[0, 1, 2, 3, 4], &[(0, 4), (2, 1)]);
        let (_, _, state) = run(&mut r, 2, None);
        assert_eq!(state.carry_frame_skip, 2);
        let (ids, frames, state) = run(&mut r, 3, Some(state));
        assert_eq!(ids, [2]);
        assert_eq!(frames, [2], "chunk-local frame after skipping two");
        assert_eq!(state.carry_frame_skip, 0);
    }
}
