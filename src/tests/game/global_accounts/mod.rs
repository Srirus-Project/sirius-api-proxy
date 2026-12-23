//! Global (HK/EN/KR) accounts: lazy PlayerLogin, signals, shared sessions and redaction.
//!
//! Only local mocks are used: an HTTP SDK mock and an h2c game mock per region.

mod login;
mod sdk_failures;
mod secrets;
mod setup;
mod shared_session;
