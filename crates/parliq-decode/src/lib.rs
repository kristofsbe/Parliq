//! Own transducer decoder and tokenizer (04 §4). Pure Rust, no native code.
//!
//! The single-step network sits behind [`DecoderRunner`]: [`CpuDecoderRunner`] (portable
//! reference over a `decoder.parliq-bin` pack, [`DecoderWeights`]), and in `parliq-coreml` the
//! Accelerate runner over the same pack plus the Core ML split predictor + joint fallback.
//! [`decode_transducer_chunk`] is the greedy TDT/RNN-T loop over encoder frames;
//! [`Tokenizer`] turns the emitted pieces into `Transcript` text and words.

mod bias;
mod net;
mod tokenizer;
mod transducer;
mod weights;

pub use bias::{
    BiasConfig, BiasPhrase, BiasState, BiasStats, BiasTrie, MAX_BIAS_TERMS, PieceIndex,
};
pub use net::{CpuDecoderRunner, NetRunner, PortableKernels, StepKernels};
pub use tokenizer::{FrameMap, Tokenizer, Words};
pub use transducer::{
    DecodedPiece, DecoderRunner, DecoderScratch, DecoderSpec, DecoderState, LstmState,
    MAX_SYMBOLS_PER_STEP, decode_transducer_chunk, decode_transducer_chunk_biased,
};
pub use weights::{DecoderWeights, LstmLayer};

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("shape mismatch: {0}")]
    Shape(String),
    #[error("vocabulary: {0}")]
    Vocab(String),
    #[error("decoder weights: {0}")]
    Weights(String),
    #[error("decoder runner: {0}")]
    Runner(String),
}
