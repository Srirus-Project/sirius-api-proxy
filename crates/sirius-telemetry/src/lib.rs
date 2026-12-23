//! The process log: outputs with rotation, the application log with its field and target rules, and
//! the metrics recorder. No routes; one-shot commands use it without an HTTP stack.

pub mod sink;
#[cfg(test)]
mod tests;
