//! Clients that talk to local servers, and views into a client that only tests need. Nothing here is
//! part of the released program, which is built without `test-support`.

#[cfg(test)]
use crate::path_health::PathHealth;
use crate::{client::GameClient, settings::GameSettings};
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
    #[cfg(test)]
    pub(crate) fn for_test_with_sdk_sessions(
        settings: GameSettings,
        sdk_sessions: Arc<SdkSessions>,
    ) -> Arc<Self> {
        Self::build(settings, true, OriginPolicy::Loopback, Some(sdk_sessions)).unwrap()
    }
    #[cfg(test)]
    pub(crate) fn test_path(&self, sdk: bool) -> &PathHealth {
        if sdk {
            self.sdk_path.as_ref().unwrap()
        } else {
            &self.path
        }
    }
    /// Another deadline for every call. The client must not be shared yet.
    pub fn set_test_timeout(client: &mut Arc<Self>, duration: Duration) {
        Arc::get_mut(client).unwrap().timeout = duration;
    }
    /// Moves the version freshness deadline and the refresh retry window `by` into the past.
    #[cfg(test)]
    pub(crate) async fn age_version_for_test(&self, by: Duration) {
        let mut state = self.state.lock().await;
        let back = |at: tokio::time::Instant| at.checked_sub(by).expect("monotonic clock");
        state.version_fresh_until = state.version_fresh_until.map(back);
        state.version_retry_at = state.version_retry_at.map(back);
    }
    /// (time until the version is due for a refresh, suspect, retry window active).
    pub async fn version_state_for_test(&self) -> (Option<Duration>, bool, bool) {
        let state = self.state.lock().await;
        let now = tokio::time::Instant::now();
        (
            state
                .version_fresh_until
                .map(|at| at.saturating_duration_since(now)),
            state.version_suspect,
            state.version_retry_at.is_some_and(|at| at > now),
        )
    }
    #[cfg(test)]
    pub(crate) fn cool_down_accounts_for_test(&self, duration: Duration) {
        self.accounts
            .lock()
            .unwrap()
            .cool_down_all_for_test(duration);
    }
    #[cfg(test)]
    pub(crate) fn test_flight_key(&self, route: &str, expected_protocol: Option<&str>) -> [u8; 32] {
        self.flight_key(route, &json!({}), expected_protocol)
            .unwrap()
    }
}
