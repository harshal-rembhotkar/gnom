#![deny(
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::dbg_macro,
    clippy::float_arithmetic
)]

//! Deterministic fixed-point financial calculation engine and M1 intra-source reconciliation.
//! Floating-point arithmetic is forbidden at compile time inside this crate.

pub mod engine;
pub mod reconciliation;
pub mod service;

pub use engine::*;
pub use reconciliation::*;
pub use service::*;
