//! macOS implementations of the `parliq-platform` traits.
//!
//! Everything native lives behind `cfg(target_os = "macos")`; on other targets
//! this crate is empty, so the workspace still builds on desk-1.

#![cfg(target_os = "macos")]

pub mod activate;
pub mod agent;
pub mod audio;
pub mod deliver;
pub mod hotkey;
pub mod hud;
pub mod ipc;
pub mod login_item;
pub mod permissions;
pub mod probes;
pub mod process;
pub mod procstats;
pub mod residency;
pub mod signpost;
pub mod studio;
