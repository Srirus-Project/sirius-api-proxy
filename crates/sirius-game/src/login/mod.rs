//! Global (HK/EN/KR) accounts: an SDK guest identity file per account and the in-memory game
//! session obtained from `PlayerLogin`. Identity values and sessions never implement Debug or
//! Serialize, are never logged and never appear in status, errors or cache keys.
mod config;
mod player_login;
mod revalidate;
mod state;
mod verify;

pub use config::LoginConfig;
#[cfg(test)]
pub(crate) use player_login::{login_request, parse_login};
pub(crate) use revalidate::sdk_client;
pub(crate) use state::GlobalAccount;
