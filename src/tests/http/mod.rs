//! The inbound HTTP runtime both services use.

mod access_log;
mod compression;
mod error;
mod health;
mod listener;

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
