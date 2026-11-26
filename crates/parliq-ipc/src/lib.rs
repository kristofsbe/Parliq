//! Portable IPC codec (02b): the frame format and typed messages, over any byte stream.
//! No sockets and no `libc`; transports come from `parliq-platform`.
//!
//! Built so far: [`frame`] (shared by Studio and the worker) and the [`worker`] protocol.
//! The Studio request/notification types land with M4.

pub mod frame;
pub mod worker;
