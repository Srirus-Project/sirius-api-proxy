//! Global (HK/EN/KR) accounts: lazy PlayerLogin, signals and shared sessions.
//!
//! Only local mocks are used: an HTTP SDK mock and an h2c game mock per region.

mod login;
mod outdated_client;
mod reload;
mod sdk_failures;
mod setup;
mod shared_session;
