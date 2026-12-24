//! The process log and its metrics: outputs with rotation, the application log with its field and
//! target rules and the context from spans, and the metrics recorder. No routes; one-shot commands use
//! it without an HTTP stack.

mod config;
mod fields;
mod layer;
pub mod metrics;
pub mod sink;
mod spans;
mod targets;
#[cfg(test)]
mod tests;

pub use config::{Config, Level};
/// For tests that watch every crate of the program.
#[cfg(any(test, feature = "test-support"))]
pub use {fields::FIELDS, targets::CRATES};
