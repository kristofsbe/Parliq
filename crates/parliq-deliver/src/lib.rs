//! Portable delivery logic (06): the hold/latch reducer and, next, the delivery plan,
//! clipboard transaction rules and outcome reducer. Native posting lives in the platform
//! crates behind `parliq-platform`'s delivery traits.

pub mod hold;

pub use hold::{HoldAction, HoldConfig, HoldReducer, KeyInput};
