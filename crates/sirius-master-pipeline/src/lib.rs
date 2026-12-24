//! Acquires Master snapshots by update or by synchronization and publishes them: the workers for
//! Git, PostgreSQL and update notices, their wake-ups and their status.

#[cfg(any(test, feature = "test-support"))]
pub mod fixtures;
pub mod hub;
pub mod notify;
pub mod sync;
pub mod target;
#[cfg(test)]
mod tests;
pub mod update;
