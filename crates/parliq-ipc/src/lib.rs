//! Portable IPC codec (02 crate table, 02b §Studio IPC): the frame format, the
//! handshake and version negotiation, and the typed request, response and event enums.
//! No sockets and no `libc`: transport and peer authentication come from the platform
//! `IpcTransport`; this crate works over any byte stream. [`worker`] is the 02b worker
//! protocol over the same frames.

pub mod bench;
pub mod frame;
pub mod proto;
pub mod worker;

pub use frame::{FrameError, MAX_FRAME, encode, read_frame, read_json, write_json};
pub use proto::*;
