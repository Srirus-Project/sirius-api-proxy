//! Clients that talk to local servers, and views into a client that only tests need. Nothing here is
//! part of the released program, which is built without `test-support`.

use super::GameClient;
use crate::settings::GameSettings;
#[cfg(test)]
use crate::{
    accounts::{Account, Accounts},
    admission::Admission,
    path_health::PathHealth,
    protocol::Protocol,
    responses::Responses,
    upstream::Upstream,
};
#[cfg(test)]
use serde_json::json;
use sirius_global_sdk::OriginPolicy;
#[cfg(test)]
use sirius_global_sdk::SdkSessions;
use std::{sync::Arc, time::Duration};

impl GameClient {
    /// A client that reaches the game without TLS and an SDK mock on the loopback address.
    pub fn for_test(settings: GameSettings) -> Arc<Self> {
        Self::build(settings, true, OriginPolicy::Loopback, None).unwrap()
    }
    /// Another deadline for every call. The client must not be shared yet.
    pub fn set_test_timeout(client: &mut Arc<Self>, duration: Duration) {
        Arc::get_mut(client).unwrap().timeout = duration;
    }
    /// (time until the version is due for a refresh, suspect, retry window active).
    pub async fn version_state_for_test(&self) -> (Option<Duration>, bool, bool) {
        let state = self.state.lock().await;
        state.version().for_test(tokio::time::Instant::now())
    }
}
#[cfg(test)]
impl GameClient {
    pub(crate) fn for_test_with_sdk_sessions(
        settings: GameSettings,
        sdk_sessions: Arc<SdkSessions>,
    ) -> Arc<Self> {
        Self::build(settings, true, OriginPolicy::Loopback, Some(sdk_sessions)).unwrap()
    }
    pub(crate) fn test_path(&self, sdk: bool) -> &PathHealth {
        let upstream = if sdk { Upstream::Sdk } else { Upstream::Game };
        self.paths.for_test(upstream)
    }
    pub(crate) fn test_admission(&self) -> &Admission {
        &self.admission
    }
    pub(crate) fn test_accounts(&self) -> &Accounts {
        &self.accounts
    }
    pub(crate) fn test_account(&self, name: &str) -> Arc<Account> {
        self.accounts.find(name).unwrap().unwrap()
    }
    pub(crate) fn test_protocol(&self) -> &Protocol {
        &self.protocol
    }
    pub(crate) fn test_responses(&self) -> &Responses {
        &self.responses
    }
    /// Moves the version freshness deadline and the refresh retry window `by` into the past.
    pub(crate) async fn age_version_for_test(&self, by: Duration) {
        let mut state = self.state.lock().await;
        state.version_for_test().age_for_test(by);
    }
    pub(crate) fn test_flight_key(&self, route: &str, expected_protocol: Option<&str>) -> [u8; 32] {
        let protocol = self.protocol.status().unwrap();
        let key = self
            .flights
            .key(&protocol, route, &json!({}), expected_protocol);
        key.unwrap()
    }
}
