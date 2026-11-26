//! Platform traits (02 · Workspace and public API). Traits only, no native code.
//!
//! `parliq-macos` (and later `parliq-windows`, `parliq-linux`) implement these;
//! executables pick the implementation at their composition root. Every trait
//! names the thread it must be used on. Types here are deliberately small in M0
//! and grow with the milestone that first exercises them (M1 for capture,
//! hotkey and delivery).

pub mod audio;
pub mod deliver;
pub mod input;
pub mod system;

pub use audio::*;
pub use deliver::*;
pub use input::*;
pub use system::*;
