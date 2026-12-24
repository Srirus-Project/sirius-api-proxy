//! Settings for the tests of every crate that uses the workers. The caller sets the variables that
//! hold their secrets.

use crate::{notify, sync, update::MasterUpdateConfig};
use sirius_net::authorization::CdnAuthorization;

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
