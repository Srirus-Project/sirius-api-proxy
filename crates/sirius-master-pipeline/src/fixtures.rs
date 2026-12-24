//! Settings for the tests of every crate that uses the workers. The caller sets the variables that
//! hold their secrets.

use crate::{
    hub::PublicationHub,
    notify,
    status::{Report, Tally},
    sync,
    update::MasterUpdateConfig,
};
use serde_json::{json, Value};
use sirius_net::authorization::CdnAuthorization;
use std::time::Duration;

/// HTTP Basic with the user in `username_env`; without one the updater is anonymous. `keys` names
/// the variables of the key and the IV.
pub fn update_policy(username_env: Option<String>, keys: (String, String)) -> MasterUpdateConfig {
    let (key_hex_env, iv_hex_env) = keys;
    MasterUpdateConfig {
        network: Default::default(),
        cdn_authorization: match username_env {
            Some(_) => CdnAuthorization::Basic,
            None => CdnAuthorization::None,
        },
        username_env,
        key_hex_env,
        iv_hex_env,
        interval_seconds: 60,
    }
}

/// An owner on this host, with short deadlines.
pub fn sync_policy(origin: String, token_env: String) -> sync::Config {
    sync::Config {
        origin,
        token_env,
        regional_paths: false,
        allow_http: true,
        interval_seconds: 60,
        timeout_seconds: 5,
        request_timeout_ms: 2000,
    }
}

/// One consumer on this host. The interval is longer than any test.
pub fn notification_policy(origin: String, token_env: String) -> notify::Config {
    notify::Config {
        targets: vec![notify::TargetConfig {
            name: "consumer".into(),
            origin,
            token_env,
            regional_paths: false,
            allow_http: true,
        }],
        interval_seconds: 3600,
        request_timeout_ms: 1000,
    }
}

/// As if the updater or the synchronization had installed a snapshot.
pub fn install(hub: &PublicationHub) {
    hub.snapshot_installed();
}
/// As if the updater or the synchronization had come this far.
pub fn report_update(hub: &PublicationHub, tally: Tally) {
    let document = json!({"status":"any"});
    hub.record_update(Report { document, tally });
}
/// Waits until the synchronization is woken, and takes that away from it.
pub async fn sync_requested(hub: &PublicationHub) {
    hub.sync_requested().await;
}
/// The same for the Git worker.
pub async fn installed_for_git(hub: &PublicationHub) {
    hub.installed_for_git().await;
}
/// The same for the notices.
pub async fn installed_for_notices(hub: &PublicationHub) {
    hub.installed_for_notices().await;
}

/// Waits until the Git worker reports `status`, and then with another commit than `different`.
pub async fn wait_git_status(hub: &PublicationHub, status: &str, different: Option<&str>) -> Value {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let value = hub.git_status();
            if value["status"] == status
                && different.is_none_or(|old| {
                    value["last_success"]["commit"]
                        .as_str()
                        .is_some_and(|c| c != old)
                })
            {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap()
}
