//! Optional per-client API credentials: restores the original multi-user JWT authorization.
//!
//! Clients present an HS256 JWT in `X-Sirius-Token` carrying `uid` and `credential`. The user
//! must exist in PostgreSQL with that credential and hold a grant for this region. Unlike the
//! original, a configured deployment never falls back to open access: the static API bearer
//! keeps working, and a user token that cannot be verified is rejected. Positive decisions are
//! cached in process for a bounded time, keyed by a credential digest rather than its value.

mod authenticator;
mod config;
/// For the tests of every crate that checks tokens.
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures;
mod store;
mod token;

pub use authenticator::Authenticator;
pub use config::{Config, Database};
/// For tests that present tokens to a service.
#[cfg(any(test, feature = "test-support"))]
pub use token::client_token;

/// The request header with the token.
pub const HEADER: &str = "x-sirius-token";
