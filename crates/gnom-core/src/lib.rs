#![deny(
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::dbg_macro,
    clippy::float_arithmetic
)]

//! Core domain types, exact financial primitives, validation helpers, and
//! provider-agnostic traits for `gnom`.

pub mod error;
pub mod models;
pub mod traits;
pub mod types;
pub mod validation;

pub use error::DomainError;
pub use models::*;
pub use types::*;
