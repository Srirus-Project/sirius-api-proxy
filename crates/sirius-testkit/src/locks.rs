//! Locks for tests that share a service or a process-wide gate. Every test binary has its own ones,
//! and cargo runs one binary after the other.

/// Held by every test that uses the server of [`postgres`](crate::postgres).
pub static POSTGRES_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Held by the tests that fill the gate for whole Master bundles.
pub static BUNDLE_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
