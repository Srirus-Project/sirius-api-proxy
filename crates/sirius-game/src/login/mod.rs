//! Global (HK/EN/KR) accounts: an SDK guest identity file per account and the in-memory game
//! session obtained from `PlayerLogin`. Identity values and sessions never implement Debug or
//! Serialize, are never logged and never appear in status, errors or cache keys.
//!
//! Two locks protect a login, and each of its steps asks for the proof that its lock is held:
//!
//! - A PlayerLogin needs the [`SessionGuard`](crate::accounts::SessionGuard) of the account. It
//!   rotates the credential, so nothing else of the account may run at the same time.
//! - A `cache.login` needs the `RevalidationGuard` of the SDK identity, which several regions and
//!   processes may use. The SDK keepalive takes only this one: it leaves the game session alone.
mod account;
mod config;
mod player_login;
mod revalidate;
mod state;
mod verify;

pub(crate) use account::{GlobalAccount, LoginStatus};
pub use config::LoginConfig;
#[cfg(test)]
pub(crate) use player_login::{login_request, parse_login};
pub(crate) use revalidate::{sdk_client, SdkLogin};
