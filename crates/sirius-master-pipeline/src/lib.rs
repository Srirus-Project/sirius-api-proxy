//! The way of a Master snapshot through one service. [`update`] installs what the game announces or
//! [`sync`] what another service publishes. [`git_stage`], [`database_stage`] and [`notify`] pass
//! the installed snapshot on, each at its own pace and without an effect on the others.
//!
//! Every worker runs in the same loop, the `reconciler`, and has a task of its own. The workers meet
//! only in the [`hub`], which wakes them and keeps their status documents; `status` has what these say
//! alike and `section` what their configurations ask alike. The game is known only through the port in
//! [`target`]. Every worker is built from the `Settings` beside it and checks its section of the
//! configuration again.

pub mod database_stage;
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures;
pub mod git_stage;
pub mod hub;
pub mod notify;
mod reconciler;
mod section;
mod status;
pub mod sync;
pub mod target;
#[cfg(test)]
mod tests;
pub mod update;
