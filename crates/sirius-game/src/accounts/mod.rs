//! Region-local account scheduling. Credentials never implement Debug or Serialize.
//!
//! JP accounts hold a static player ID and credential. Global (HK/EN/KR) accounts hold an SDK
//! identity file and obtain their game credential lazily with `PlayerLogin`, under the account's
//! session lock (see [`crate::login`]).
mod account;
mod config;
mod credentials;
mod health;
mod pool;

pub(crate) use account::{Account, AccountState, SessionGuard};
pub(crate) use config::{check, validate};
pub use config::{AccountConfig, PoolPolicy};
pub(crate) use credentials::Auth;
pub(crate) use health::{Charge, Suspension, Verdict};
pub(crate) use pool::Pool;
