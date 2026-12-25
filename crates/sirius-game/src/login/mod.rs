//! Logins of Global (HK/EN/KR) accounts: the game session that `PlayerLogin` gives for an SDK guest
//! identity.
//!
//! Two locks protect a login, and each of its steps asks for the proof that its lock is held:
//!
//! - A PlayerLogin needs the [`SessionGuard`](crate::accounts::SessionGuard) of the account. It
//!   rotates the credential, so nothing else of the account may run at the same time.
//! - A `cache.login` needs the `RevalidationGuard` of the SDK identity, which several regions and
//!   processes may use. The SDK keepalive takes only this one: it leaves the game session alone.
mod player_login;
mod revalidate;

#[cfg(test)]
pub(crate) use player_login::{login_request, parse_login};
pub(crate) use revalidate::sdk_client;
#[cfg(test)]
pub(crate) use revalidate::RevalidationGuard;

use crate::{path::Paths, rpc::Rpc, settings::GameSettings, state::State};
use sirius_core::region::Region;
use sirius_global_sdk::SdkClient;
use std::sync::Arc;
use tokio::sync::Mutex;

/// The logins of a region with Global accounts.
pub(crate) struct Logins {
    settings: Arc<GameSettings>,
    sdk: SdkClient,
    state: Arc<Mutex<State>>,
    paths: Arc<Paths>,
    rpc: Arc<Rpc>,
}
impl Logins {
    pub(crate) fn new(
        settings: Arc<GameSettings>,
        sdk: SdkClient,
        state: Arc<Mutex<State>>,
        paths: Arc<Paths>,
        rpc: Arc<Rpc>,
    ) -> Self {
        Self {
            settings,
            sdk,
            state,
            paths,
            rpc,
        }
    }
    pub(crate) fn region(&self) -> Region {
        self.settings.region
    }
}
