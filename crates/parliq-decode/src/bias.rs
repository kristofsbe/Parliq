//! Shadow-trie vocabulary biasing for greedy RNN-T decoding (04 §8.1, 12 §S2c).
//!
//! Greedy decoding stays the primary path and is never slowed when nothing matches. At
//! each greedy word start, every vocabulary spelling whose first piece lies within
//! `spawn_window_nats` of the greedy best spawns a **shadow hypothesis**: a copy of the
//! predictor state that may emit only the pieces that spell that term (any segmentation)
//! or blank, with `boost` nats added to each term piece when it chooses. Shadows run
//! frame-synchronously with greedy, so no encoder frame is kept. Once a shadow has
//! spelled its whole term it continues as plain greedy.
//!
//! A complete shadow is judged at the next point where greedy starts a word on a fresh
//! frame (or at [`BiasState::finish`]): both paths have then consumed exactly the same
//! frames from the spawn point, so their log-probabilities compare. The shadow replaces
//! greedy's pieces since the spawn only if
//! `shadow_lp + accept_boost × boost × term_pieces > greedy_lp`. The decoder then
//! continues from the shadow's predictor state.
//!
//! RNN-T only: TDT duration jumps would put the two paths on different frames.

use crate::transducer::{DecodedPiece, DecoderRunner, DecoderState, LstmState, log_softmax_stats};
use crate::{DecodeError, MAX_SYMBOLS_PER_STEP, Tokenizer};
use std::sync::Arc;

const WORD_START: char = '\u{2581}';
/// 04 §8.1: the shadow trie holds at most 256 terms.
pub const MAX_BIAS_TERMS: usize = 256;

/// Biasing knobs (04 §8.1). `boost_nats` comes from `BiasContext`; the rest are S2c's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BiasConfig {
    /// Added per term piece while a shadow walks its term (2.5 = Normal).
    pub boost_nats: f32,
    /// A term's first piece must lie within this many nats of greedy's best to spawn.
    pub spawn_window_nats: f32,
    /// Shadows alive at once.
    pub max_active: usize,
    /// A shadow that hasn't spelled its term this many frames after spawning dies.
    pub max_term_frames: u32,
    /// A shadow still spelling its term dies after this many frames without a term piece.
    pub max_stall_frames: u32,
    /// Greedy pieces a complete shadow may add after its term before it must be judged.
    pub max_tail_pieces: u16,
    /// Fraction of the per-piece boost credited when judging a complete shadow
    /// (0 = the shadow must beat greedy on acoustics alone; 1 = 04 §8.2's rule).
    pub accept_boost: f32,
    /// A shadow whose boosted score falls this far below greedy's dies early.
    pub prune_nats: f32,
    /// Also judge complete shadows at the end of a frame greedy spent on blank alone, so
    /// they don't run on until the next word.
    pub judge_at_rest: bool,
}

impl Default for BiasConfig {
    fn default() -> Self {
        Self {
            boost_nats: 2.5,
            // S2c (desk-1, ORT): 3.0 keeps 4.0's recall with fewer spawns.
            spawn_window_nats: 3.0,
            max_active: 8,
            // 12 frames is 960 ms at Nemotron's 80 ms frames.
            max_term_frames: 12,
            max_stall_frames: 12,
            max_tail_pieces: 6,
            accept_boost: 1.0,
            prune_nats: 4.0,
            judge_at_rest: true,
        }
    }
}

/// Pieces indexed by their characters, built once per tokenizer.
#[derive(Clone, Debug, Default)]
pub struct PieceIndex {
    /// Char trie: `(first child, next sibling, char, piece id or u32::MAX)`.
    nodes: Vec<Node>,
}

#[derive(Clone, Copy, Debug)]
struct Node {
    child: u32,
    sibling: u32,
    ch: char,
    piece: u32,
}

const NONE: u32 = u32::MAX;

impl PieceIndex {
    pub fn new(tokenizer: &Tokenizer) -> Self {
        let mut nodes = vec![Node {
            child: NONE,
            sibling: NONE,
            ch: '\0',
            piece: NONE,
        }];
        for (id, piece) in tokenizer.pieces() {
            let mut at = 0usize;
            for ch in piece.chars() {
                let mut c = nodes[at].child;
                while c != NONE && nodes[c as usize].ch != ch {
                    c = nodes[c as usize].sibling;
                }
                if c == NONE {
                    let n = nodes.len() as u32;
                    nodes.push(Node {
                        child: NONE,
                        sibling: nodes[at].child,
                        ch,
                        piece: NONE,
                    });
                    nodes[at].child = n;
                    c = n;
                }
                at = c as usize;
            }
            if at != 0 {
                nodes[at].piece = id;
            }
        }
        Self { nodes }
    }

    /// Every piece that is a prefix of `s`, with its length in chars.
    fn prefixes(&self, s: &[char], out: &mut Vec<(u32, u16)>) {
        let mut at = 0usize;
        for (i, ch) in s.iter().enumerate() {
            let mut c = self.nodes[at].child;
            while c != NONE && self.nodes[c as usize].ch != *ch {
                c = self.nodes[c as usize].sibling;
            }
            if c == NONE {
                return;
            }
            at = c as usize;
            if self.nodes[at].piece != NONE {
                out.push((self.nodes[at].piece, (i + 1) as u16));
            }
        }
    }
}

/// One term as the engine hands it over: the forms it may be written in.
#[derive(Clone, Debug)]
pub struct BiasPhrase {
    pub term_id: u32,
    /// Canonical and typed spellings, as the user entered them.
    pub forms: Vec<String>,
    /// 1.0 for manual vocabulary.
    pub weight: f32,
}

#[derive(Clone, Debug)]
struct Variant {
    len: u16,
    boost: f32,
    /// `allowed[k]..allowed[k+1]` indexes `pieces` for char offset `k`.
    allowed: Vec<u32>,
    pieces: Vec<(u32, u16)>,
}

impl Variant {
    fn allowed_at(&self, k: u16) -> &[(u32, u16)] {
        let k = usize::from(k);
        &self.pieces[self.allowed[k] as usize..self.allowed[k + 1] as usize]
    }
}

/// The compiled spellings of one take's vocabulary. Built at take start, shared as `Arc`.
#[derive(Clone, Debug)]
pub struct BiasTrie {
    variants: Vec<Variant>,
}

impl BiasTrie {
    /// Spellings in the model's piece alphabet: each form as written, with a capital first
    /// letter (sentence start) and in lower case; words joined by `▁`. Forms no piece
    /// sequence can spell are skipped. `None` if nothing is spellable.
    pub fn build(index: &PieceIndex, phrases: &[BiasPhrase], boost_nats: f32) -> Option<Self> {
        let mut variants = Vec::new();
        let mut seen: Vec<Vec<char>> = Vec::new();
        let mut scratch = Vec::new();
        for p in phrases.iter().take(MAX_BIAS_TERMS) {
            for form in &p.forms {
                let words: Vec<&str> = form.split_whitespace().collect();
                if words.is_empty() {
                    continue;
                }
                let joined: String = words.join(" ");
                let mut cap = joined.clone();
                if let Some(first) = joined.chars().next() {
                    cap = first.to_uppercase().chain(joined.chars().skip(1)).collect();
                }
                for spelled in [joined.clone(), cap, joined.to_lowercase()] {
                    let chars: Vec<char> = std::iter::once(WORD_START)
                        .chain(
                            spelled
                                .chars()
                                .map(|c| if c == ' ' { WORD_START } else { c }),
                        )
                        .collect();
                    if chars.len() > usize::from(u16::MAX) || seen.contains(&chars) {
                        continue;
                    }
                    let mut allowed = Vec::with_capacity(chars.len() + 1);
                    let mut pieces = Vec::new();
                    for k in 0..chars.len() {
                        allowed.push(pieces.len() as u32);
                        scratch.clear();
                        index.prefixes(&chars[k..], &mut scratch);
                        pieces.extend_from_slice(&scratch);
                    }
                    allowed.push(pieces.len() as u32);
                    let v = Variant {
                        len: chars.len() as u16,
                        boost: boost_nats * p.weight,
                        allowed,
                        pieces,
                    };
                    if spellable(&v) {
                        seen.push(chars);
                        variants.push(v);
                    }
                }
            }
        }
        (!variants.is_empty()).then_some(Self { variants })
    }

    pub fn variant_count(&self) -> usize {
        self.variants.len()
    }
}

/// Some piece sequence reaches the end of the variant.
fn spellable(v: &Variant) -> bool {
    let n = usize::from(v.len);
    let mut reach = vec![false; n + 1];
    reach[0] = true;
    for k in 0..n {
        if reach[k] {
            for &(_, l) in v.allowed_at(k as u16) {
                reach[k + usize::from(l)] = true;
            }
        }
    }
    reach[n]
}

/// What biasing did in one take (S2c reports these).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BiasStats {
    pub spawned: u32,
    pub accepted: u32,
    /// Complete shadows that lost to greedy, or spelled what greedy already had.
    pub rejected: u32,
    pub pruned: u32,
    /// Joint and predictor calls made for shadows (greedy's are not counted).
    pub joint_calls: u64,
    pub predictor_calls: u64,
}

#[derive(Clone, Debug)]
struct Shadow {
    /// Still identical to greedy since the spawn: it costs no network call and has no state
    /// of its own until its choice first differs from greedy's (then it forks).
    riding: bool,
    /// Already took blank at this frame when it forked.
    skip_frame: Option<u32>,
    variant: u32,
    offset: u16,
    lstm: LstmState,
    pred_out: Vec<f32>,
    /// Acoustic log-probability of every decision since the spawn.
    score: f64,
    term_pieces: u16,
    tail: u16,
    /// Frame of the last term piece.
    last_piece_frame: u32,
    greedy_at_spawn: f64,
    out_at_spawn: usize,
    spawn_frame: u32,
    pieces: Vec<DecodedPiece>,
}

/// Per-take biasing state, carried across chunks with the [`DecoderState`].
pub struct BiasState {
    trie: Arc<BiasTrie>,
    cfg: BiasConfig,
    live: Vec<Shadow>,
    pool: Vec<Shadow>,
    /// Greedy's cumulative log-probability over every decision this take.
    greedy_lp: f64,
    logits: Vec<f32>,
    pub stats: BiasStats,
}

impl BiasState {
    pub fn new(trie: Arc<BiasTrie>, cfg: BiasConfig) -> Self {
        Self {
            trie,
            cfg,
            live: Vec::new(),
            pool: Vec::new(),
            greedy_lp: 0.0,
            logits: Vec::new(),
            stats: BiasStats::default(),
        }
    }

    fn release(&mut self, i: usize) {
        let s = self.live.swap_remove(i);
        self.pool.push(s);
    }

    /// Greedy took a decision with this log-probability.
    pub(crate) fn judge_at_rest(&self) -> bool {
        self.cfg.judge_at_rest
    }

    pub(crate) fn greedy_step(&mut self, lp: f32) {
        self.greedy_lp += f64::from(lp);
    }

    /// Greedy is about to start a word on a fresh frame (or the take ended): judges every
    /// complete shadow. With `resting`, greedy instead just spent a frame on blank alone,
    /// and only complete shadows that added nothing after their term are judged. On a win,
    /// replaces greedy's pieces since the spawn, moves the predictor to the shadow's state
    /// and returns true.
    pub(crate) fn judge(
        &mut self,
        state: &mut DecoderState,
        out: &mut Vec<DecodedPiece>,
        resting: bool,
    ) -> bool {
        let mut best: Option<(usize, f64)> = None;
        let mut i = 0;
        while i < self.live.len() {
            let s = &self.live[i];
            let v = &self.trie.variants[s.variant as usize];
            if s.offset < v.len || (resting && s.tail > 0) {
                i += 1;
                continue;
            }
            let same = out.len() - s.out_at_spawn == s.pieces.len()
                && out[s.out_at_spawn..]
                    .iter()
                    .zip(&s.pieces)
                    .all(|(a, b)| a.id == b.id);
            let margin = s.score
                + f64::from(self.cfg.accept_boost * v.boost) * f64::from(s.term_pieces)
                - (self.greedy_lp - s.greedy_at_spawn);
            if same || margin <= 0.0 {
                self.stats.rejected += 1;
                self.release(i);
                continue;
            }
            if best.is_none_or(|(_, m)| margin > m) {
                best = Some((i, margin));
            }
            i += 1;
        }
        let Some((i, _)) = best else {
            return false;
        };
        let s = self.live.swap_remove(i);
        out.truncate(s.out_at_spawn);
        out.extend_from_slice(&s.pieces);
        state.lstm.h.copy_from_slice(&s.lstm.h);
        state.lstm.c.copy_from_slice(&s.lstm.c);
        state.pred_out.copy_from_slice(&s.pred_out);
        self.greedy_lp = s.greedy_at_spawn + s.score;
        self.stats.accepted += 1;
        self.pool.push(s);
        while !self.live.is_empty() {
            self.release(0);
        }
        true
    }

    fn take_slot(&mut self, state: &DecoderState) -> Shadow {
        self.pool.pop().unwrap_or_else(|| Shadow {
            riding: false,
            skip_frame: None,
            variant: 0,
            offset: 0,
            lstm: state.lstm.clone(),
            pred_out: state.pred_out.clone(),
            score: 0.0,
            term_pieces: 0,
            tail: 0,
            last_piece_frame: 0,
            greedy_at_spawn: 0.0,
            out_at_spawn: 0,
            spawn_frame: 0,
            pieces: Vec::new(),
        })
    }

    /// Greedy is emitting the word-start `greedy` piece from `state`, with these joint
    /// `logits` (vocab + blank). Spawns a shadow for every spelling whose best first piece
    /// lies within the window. One whose first piece is greedy's own rides greedy.
    pub(crate) fn spawn(
        &mut self,
        runner: &mut dyn DecoderRunner,
        logits: &[f32],
        greedy: &DecodedPiece,
        state: &DecoderState,
        out_len: usize,
    ) -> Result<(), DecodeError> {
        let (best, best_lp, frame) = (greedy.id, greedy.log_prob, greedy.start_frame);
        let floor = best_lp - self.cfg.spawn_window_nats;
        let top = logits[best as usize];
        for vi in 0..self.trie.variants.len() {
            if self.live.len() >= self.cfg.max_active {
                break;
            }
            let v = &self.trie.variants[vi];
            let Some(&(root, len)) = v
                .allowed_at(0)
                .iter()
                .max_by(|a, b| logits[a.0 as usize].total_cmp(&logits[b.0 as usize]))
            else {
                continue;
            };
            let lp = best_lp + (logits[root as usize] - top);
            if lp < floor
                || self
                    .live
                    .iter()
                    .any(|s| s.variant == vi as u32 && s.out_at_spawn == out_len)
            {
                continue;
            }
            let riding = root == best;
            if riding && len >= v.len {
                // Greedy spells the whole term in its first piece: nothing to change.
                continue;
            }
            let mut s = self.take_slot(state);
            s.riding = riding;
            s.skip_frame = None;
            s.variant = vi as u32;
            s.offset = len;
            s.score = f64::from(lp);
            s.term_pieces = 1;
            s.tail = 0;
            s.last_piece_frame = frame;
            s.greedy_at_spawn = self.greedy_lp;
            s.out_at_spawn = out_len;
            s.spawn_frame = frame;
            s.pieces.clear();
            if riding {
                s.pieces.push(DecodedPiece {
                    biased: true,
                    ..greedy.clone()
                });
            } else {
                s.lstm.clone_from(&state.lstm);
                s.pred_out.clone_from(&state.pred_out);
                s.pieces.push(DecodedPiece {
                    id: root,
                    start_frame: frame,
                    frame_span: 1,
                    log_prob: lp,
                    normalized_entropy: greedy.normalized_entropy,
                    top2_margin: lp - best_lp,
                    alt_token: Some((best, best_lp)),
                    duration_anomaly: false,
                    biased: true,
                });
                runner.step_predictor(root, &mut s.lstm, &mut s.pred_out)?;
                self.stats.predictor_calls += 1;
            }
            self.stats.spawned += 1;
            self.live.push(s);
        }
        Ok(())
    }

    /// Greedy decided `greedy` (blank or a piece) from `state` with these `logits`. Every
    /// riding shadow makes its own choice on the same logits: the same one keeps it riding;
    /// another forks it from greedy's state.
    pub(crate) fn ride(
        &mut self,
        runner: &mut dyn DecoderRunner,
        logits: &[f32],
        greedy: &DecodedPiece,
        blank: u32,
        state: &DecoderState,
    ) -> Result<(), DecodeError> {
        let (best, best_lp, frame) = (greedy.id, greedy.log_prob, greedy.start_frame);
        let top = logits[best as usize];
        let lp = |id: u32| best_lp + (logits[id as usize] - top);
        let mut i = 0;
        while i < self.live.len() {
            if !self.live[i].riding {
                i += 1;
                continue;
            }
            let s = &mut self.live[i];
            let v = &self.trie.variants[s.variant as usize];
            let pick = v
                .allowed_at(s.offset)
                .iter()
                .max_by(|a, b| logits[a.0 as usize].total_cmp(&logits[b.0 as usize]));
            let (id, len) = match pick {
                Some(&(id, len)) if lp(id) + v.boost >= lp(blank) => (id, len),
                _ => (blank, 0),
            };
            s.score += f64::from(lp(id));
            if id != blank {
                s.offset += len;
                s.term_pieces += 1;
                s.last_piece_frame = frame;
            }
            if id == best {
                if id != blank {
                    s.pieces.push(DecodedPiece {
                        biased: true,
                        ..greedy.clone()
                    });
                }
                if s.offset >= v.len {
                    // Greedy spelled the term itself.
                    self.stats.rejected += 1;
                    self.release(i);
                    continue;
                }
                i += 1;
                continue;
            }
            s.riding = false;
            s.lstm.clone_from(&state.lstm);
            s.pred_out.clone_from(&state.pred_out);
            if id == blank {
                s.skip_frame = Some(frame);
            } else {
                s.pieces.push(DecodedPiece {
                    id,
                    start_frame: frame,
                    frame_span: 1,
                    log_prob: lp(id),
                    normalized_entropy: greedy.normalized_entropy,
                    top2_margin: lp(id) - best_lp,
                    alt_token: (best != blank).then_some((best, best_lp)),
                    duration_anomaly: false,
                    biased: true,
                });
                runner.step_predictor(id, &mut s.lstm, &mut s.pred_out)?;
                self.stats.predictor_calls += 1;
            }
            i += 1;
        }
        Ok(())
    }

    /// Runs every shadow through the rest of `frame` and prunes the hopeless ones.
    pub(crate) fn advance_frame(
        &mut self,
        runner: &mut dyn DecoderRunner,
        enc_t: &[f32],
        frame: u32,
        blank: u32,
        vocab: usize,
    ) -> Result<(), DecodeError> {
        if self.live.is_empty() {
            return Ok(());
        }
        let n = runner.spec().logits_len();
        self.logits.resize(n, 0.0);
        let greedy_lp = self.greedy_lp;
        let cfg = self.cfg;
        let mut i = 0;
        while i < self.live.len() {
            let s = &mut self.live[i];
            let v = &self.trie.variants[s.variant as usize];
            let mut emitted = 0usize;
            let rest = s.riding || s.skip_frame.take() == Some(frame);
            while !rest && emitted < MAX_SYMBOLS_PER_STEP {
                runner.step_joint(enc_t, &s.pred_out, &mut self.logits)?;
                self.stats.joint_calls += 1;
                let lg = &self.logits[..=vocab];
                let st = log_softmax_stats(lg);
                let lp = |id: u32| st.best_lp + (lg[id as usize] - lg[st.best as usize]);
                let blank_lp = lp(blank);
                let (id, term) = if s.offset < v.len {
                    let pick = v
                        .allowed_at(s.offset)
                        .iter()
                        .max_by(|a, b| lg[a.0 as usize].total_cmp(&lg[b.0 as usize]));
                    match pick {
                        Some(&(id, len)) if lp(id) + v.boost >= blank_lp => {
                            s.offset += len;
                            s.term_pieces += 1;
                            s.last_piece_frame = frame;
                            (id, true)
                        }
                        _ => (blank, true),
                    }
                } else {
                    (st.best, false)
                };
                let id_lp = lp(id);
                s.score += f64::from(id_lp);
                if id == blank {
                    break;
                }
                if !term {
                    s.tail += 1;
                }
                s.pieces.push(DecodedPiece {
                    id,
                    start_frame: frame,
                    frame_span: 1,
                    log_prob: id_lp,
                    normalized_entropy: st.entropy,
                    top2_margin: if id == st.best {
                        st.best_lp - st.second_lp
                    } else {
                        id_lp - st.best_lp
                    },
                    alt_token: if id == st.best {
                        (st.second != blank).then_some((st.second, st.second_lp))
                    } else {
                        (st.best != blank).then_some((st.best, st.best_lp))
                    },
                    duration_anomaly: false,
                    biased: term,
                });
                runner.step_predictor(id, &mut s.lstm, &mut s.pred_out)?;
                self.stats.predictor_calls += 1;
                emitted += 1;
            }
            let complete = s.offset >= v.len;
            let boosted = s.score + f64::from(v.boost) * f64::from(s.term_pieces);
            let dead = (!complete
                && (frame.saturating_sub(s.spawn_frame) >= cfg.max_term_frames
                    || frame.saturating_sub(s.last_piece_frame) >= cfg.max_stall_frames))
                || s.tail > cfg.max_tail_pieces
                || boosted < (greedy_lp - s.greedy_at_spawn) - f64::from(cfg.prune_nats);
            if dead {
                self.stats.pruned += 1;
                self.release(i);
            } else {
                i += 1;
            }
        }
        Ok(())
    }

    /// The take ended: judges the complete shadows against greedy over the same frames.
    /// Call once after the last chunk, before building words.
    pub fn finish(&mut self, state: &mut DecoderState, out: &mut Vec<DecodedPiece>) {
        self.judge(state, out, false);
        while !self.live.is_empty() {
            self.release(0);
        }
    }
}

#[cfg(test)]
mod tests {
    //! 12 §S2c on a toy network: the joint is a table keyed by (frame, last token), so a
    //! shadow and greedy see different distributions once their histories differ.
    use super::*;
    use crate::{DecoderScratch, DecoderSpec, decode_transducer_chunk_biased};
    use std::collections::HashMap;

    const BLANK: u32 = 6;
    /// (frame, last token) → logits that differ from the all-blank default.
    type Rows = Vec<((u32, u32), Vec<(u32, f32)>)>;
    /// (name, ▁Par logit, liq logit, "lick" frame follows, chunks, config, expected)
    type Case<'a> = (
        &'a str,
        f32,
        f32,
        bool,
        &'a [usize],
        Option<BiasConfig>,
        &'a str,
    );

    fn tok() -> Tokenizer {
        Tokenizer::from_pieces(
            ["▁the", "▁par", "▁lick", "▁Par", "liq", "."]
                .map(String::from)
                .to_vec(),
        )
    }

    /// Frame index in `enc_t[0]`, last emitted token in `pred_out[0]`.
    struct Table {
        spec: DecoderSpec,
        rows: HashMap<(u32, u32), Vec<(u32, f32)>>,
    }

    impl Table {
        fn new(rows: Rows) -> Self {
            Self {
                spec: DecoderSpec {
                    blank_id: BLANK,
                    vocab_size: 6,
                    enc_dim: 1,
                    pred_dim: 1,
                    lstm_layers: 1,
                    duration_bins: Vec::new(),
                },
                rows: rows.into_iter().collect(),
            }
        }
    }

    impl DecoderRunner for Table {
        fn spec(&self) -> &DecoderSpec {
            &self.spec
        }
        fn step_predictor(
            &mut self,
            token: u32,
            s: &mut LstmState,
            out: &mut [f32],
        ) -> Result<(), DecodeError> {
            s.h[0] = token as f32;
            out[0] = token as f32;
            Ok(())
        }
        fn step_joint(
            &mut self,
            enc: &[f32],
            pred: &[f32],
            out: &mut [f32],
        ) -> Result<(), DecodeError> {
            out.fill(0.0);
            out[BLANK as usize] = 5.0;
            if let Some(row) = self.rows.get(&(enc[0] as u32, pred[0] as u32)) {
                out[BLANK as usize] = 0.0;
                for &(id, x) in row {
                    out[id as usize] = x;
                }
            }
            Ok(())
        }
    }

    /// "the" at frame 0; "par"-ish at frame 1 where `▁Par` scores `par_cap` and, after
    /// `▁Par`, `liq` scores `liq` against blank 3; a clear "lick" at frame 2 (8 nats over
    /// `liq`, more than the boost buys) unless the take ends.
    fn net(par_cap: f32, liq: f32, lick_frame: bool) -> Table {
        let mut rows = vec![
            ((0, BLANK), vec![(0, 5.0)]),
            ((1, 0), vec![(1, 5.0), (3, par_cap)]),
            ((1, 3), vec![(4, liq), (BLANK, 3.0)]),
        ];
        if lick_frame {
            rows.push(((2, 1), vec![(2, 8.0)]));
        }
        Table::new(rows)
    }

    fn decode(net: &mut Table, chunks: &[usize], cfg: Option<BiasConfig>) -> (String, BiasStats) {
        let tokenizer = tok();
        let index = PieceIndex::new(&tokenizer);
        let phrases = [BiasPhrase {
            term_id: 1,
            forms: vec!["Parliq".into()],
            weight: 1.0,
        }];
        let mut bias = cfg.map(|cfg| {
            let trie = BiasTrie::build(&index, &phrases, cfg.boost_nats).expect("spellable");
            BiasState::new(Arc::new(trie), cfg)
        });
        let mut state = DecoderState::start(net).unwrap();
        let mut scratch = DecoderScratch::new(&net.spec.clone());
        let mut out = Vec::new();
        let mut base = 0u32;
        for &n in chunks {
            let enc: Vec<f32> = (base..base + n as u32).map(|f| f as f32).collect();
            decode_transducer_chunk_biased(
                net,
                &tokenizer,
                &enc,
                n,
                base,
                &mut state,
                &mut scratch,
                &mut out,
                bias.as_mut(),
            )
            .unwrap();
            base += n as u32;
        }
        if let Some(b) = bias.as_mut() {
            b.finish(&mut state, &mut out);
        }
        let map = crate::FrameMap {
            samples_per_frame: 1280,
            lead_in_samples: 0,
            audio_end: parliq_core::SampleIndex(u64::MAX),
            chunk_frames: 1,
        };
        let stats = bias.map(|b| b.stats).unwrap_or_default();
        (tokenizer.words(&out, &map).text, stats)
    }

    // Protects 12 §S2c (recall, zero false insertions, gate) on the toy network: a term
    // that acoustics plus boost support replaces greedy's words, mid-take and at the take's
    // end, across a chunk boundary; one outside the spawn window, without the vocabulary,
    // or without enough evidence leaves greedy's text alone.
    #[test]
    fn shadow_replaces_only_with_support() {
        let on = Some(BiasConfig::default());
        let strict = Some(BiasConfig {
            accept_boost: 0.0,
            ..BiasConfig::default()
        });
        let cases: &[Case] = &[
            ("no vocabulary", 3.5, 1.0, true, &[4], None, "the par lick"),
            ("mid-take", 3.5, 1.0, true, &[4], on, "the Parliq"),
            ("across chunks", 3.5, 1.0, true, &[2, 2], on, "the Parliq"),
            ("at the end", 3.5, 1.0, false, &[4], on, "the Parliq"),
            ("outside window", 0.5, 1.0, true, &[4], on, "the par lick"),
            ("weak evidence", 3.5, -3.0, true, &[4], on, "the par lick"),
            (
                "acoustics only",
                3.5,
                1.0,
                true,
                &[4],
                strict,
                "the par lick",
            ),
        ];
        for (name, cap, liq, lick, chunks, cfg, want) in cases {
            let mut n = net(*cap, *liq, *lick);
            let (text, stats) = decode(&mut n, chunks, *cfg);
            assert_eq!(text, *want, "{name}");
            let replaced = text.contains("Parliq");
            assert_eq!(stats.accepted, u32::from(replaced), "{name}: {stats:?}");
        }
    }

    // Protects 04 §8.1 spelling: a term reaches the trie in any piece segmentation, with a
    // sentence-start capital and lower case; a form no piece sequence spells is dropped.
    #[test]
    fn trie_spells_forms_in_pieces() {
        let tokenizer = tok();
        let index = PieceIndex::new(&tokenizer);
        let phrase = |f: &str| BiasPhrase {
            term_id: 1,
            forms: vec![f.into()],
            weight: 1.0,
        };
        // "Parliq" and "parliq"; the lower-case form via "▁par" + "liq".
        let t = BiasTrie::build(&index, &[phrase("Parliq")], 2.5).expect("spellable");
        assert_eq!(t.variant_count(), 2);
        assert!(BiasTrie::build(&index, &[phrase("Zork")], 2.5).is_none());
        let multi = BiasTrie::build(&index, &[phrase("the  par")], 2.5).expect("spellable");
        assert_eq!(multi.variant_count(), 1, "\"The par\" has no piece");
    }
}
