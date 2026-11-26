//! Own transducer decoder and tokenizer (04 §4). Pure Rust, no native code.
//!
//! The single-step network sits behind [`DecoderRunner`]: the Core ML split
//! predictor + joint today (`parliq-coreml`), the Accelerate runner after S2b.
//! [`decode_transducer_chunk`] is the greedy TDT/RNN-T loop over encoder frames;
//! [`Tokenizer`] turns the emitted pieces into `Transcript` text and words.

mod tokenizer;
mod transducer;

pub use tokenizer::{FrameMap, Tokenizer, Words};
pub use transducer::{
    DecodedPiece, DecoderRunner, DecoderScratch, DecoderSpec, DecoderState, LstmState,
    MAX_SYMBOLS_PER_STEP, decode_transducer_chunk,
};

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("shape mismatch: {0}")]
    Shape(String),
    #[error("vocabulary: {0}")]
    Vocab(String),
    #[error("decoder runner: {0}")]
    Runner(String),
}
