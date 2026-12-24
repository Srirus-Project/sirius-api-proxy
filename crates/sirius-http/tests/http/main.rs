//! The inbound runtime as the services use it, in one test binary.

use sirius_http::access_log::Config;
use sirius_telemetry::sink::{Output, Rotation};

mod access_log;
mod compression;
mod listener;
mod metrics;
mod request_id;

/// One line of an access log in JSON.
#[derive(serde::Deserialize)]
struct AccessRecord {
    request_id: String,
    method: String,
    route: String,
    peer_ip: Option<String>,
    client_ip: Option<String>,
    status: Option<u16>,
    outcome: String,
}

/// A log file, with forwarding headers trusted from loopback and private networks.
fn access_log_config(path: std::path::PathBuf) -> Config {
    Config {
        output: Output::File {
            path,
            rotation: Rotation::Never,
            max_files: 7,
        },
        trusted_proxies: vec![
            "127.0.0.0/8".into(),
            "10.0.0.0/8".into(),
            "::1/128".into(),
            "fd00::/8".into(),
        ],
        ..Default::default()
    }
}
