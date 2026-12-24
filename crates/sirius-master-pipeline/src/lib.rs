//! The way of a Master snapshot through one service. [`update`] installs what the game announces or
//! [`sync`] what another service publishes. [`git_stage`], [`database_stage`] and [`notify`] pass
//! the installed snapshot on, each at its own pace and without an effect on the others.
//!
//! Every worker runs in the same loop, the [`reconciler`], and has a task of its own. The workers meet
//! only in the [`hub`], which wakes them and keeps their status documents; [`status`] has what these say
//! alike, [`installation`] what a new snapshot is, and [`metrics`] what the workers count. The registry has workers of its own that use these three
//! as well. The game is known only through the port in [`target`]. Every worker is built from the
//! `Settings` beside it and checks its section of the configuration again; `section` has what these
//! checks ask alike.

pub mod database_stage;
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures;
pub mod git_stage;
pub mod hub;
pub mod installation;
pub mod metrics;
pub mod notify;
pub mod reconciler;
mod section;
pub mod status;
pub mod sync;
pub mod target;
#[cfg(test)]
mod tests;
pub mod update;
