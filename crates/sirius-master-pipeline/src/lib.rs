//! Acquires Master snapshots by update or by synchronization and publishes them: the workers for
//! Git, PostgreSQL and update notices, their wake-ups and their status.

pub mod hub;
pub mod target;
