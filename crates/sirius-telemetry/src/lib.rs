//! The process log: outputs with rotation, the application log with its field and target rules, and
//! the metrics recorder. No routes; one-shot commands use it without an HTTP stack.

mod config;
mod fields;
mod layer;
pub mod sink;
mod targets;
#[cfg(test)]
mod tests;

pub use config::{Config, Level};
/// For tests that watch every crate of the program.
#[cfg(any(test, feature = "test-support"))]
pub use targets::CRATES;
