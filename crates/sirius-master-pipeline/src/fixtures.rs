//! Settings for the tests of every crate that uses the workers. The caller sets the variables that
//! hold their secrets.

use crate::update::MasterUpdateConfig;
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
