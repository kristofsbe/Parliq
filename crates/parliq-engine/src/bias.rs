//! `BiasContext` → the shared decoder's shadow trie (04 §8.1). Every transducer engine
//! (Core ML, ORT) builds its per-take [`BiasState`] here, so both get the same biasing.

use crate::BiasContext;
use parliq_decode::{BiasConfig, BiasPhrase, BiasState, BiasTrie, PieceIndex};
use std::sync::Arc;

/// The take's shadow-trie state, or `None` when biasing is off (no terms, zero boost, or
/// no term the model's pieces can spell). `base` carries the S2c-tuned knobs; the boost
/// comes from the context. Built at take start, off the release path (< 1 ms for 256
/// terms).
pub fn bias_state(ctx: &BiasContext, index: &PieceIndex, base: BiasConfig) -> Option<BiasState> {
    if ctx.terms.is_empty() || ctx.boost_nats <= 0.0 {
        return None;
    }
    let phrases: Vec<BiasPhrase> = ctx
        .terms
        .iter()
        .map(|t| BiasPhrase {
            term_id: t.term_id,
            forms: std::iter::once(t.canonical.clone())
                .chain(t.typed.clone())
                .collect(),
            weight: t.weight_scale,
        })
        .collect();
    let cfg = BiasConfig {
        boost_nats: ctx.boost_nats,
        ..base
    };
    let trie = BiasTrie::build(index, &phrases, cfg.boost_nats)?;
    Some(BiasState::new(Arc::new(trie), cfg))
}
