//! A call as an HTTP/2 request. The names, values and order of the headers are what the game sees,
//! so the transcripts of `tests/fixtures/game-wire` pin them.
use crate::{accounts::Auth, client::GameClient, version::VersionHeaders};
use bytes::Bytes;
use http_body_util::Full;
use hyper::{header::HeaderValue, Request};
use sirius_core::{
    error::AppError,
    rpc::{authenticated, PLAYER_LOGIN},
};
use std::time::Duration;

/// Whether `value` can be sent as the ID or the credential of a player.
pub(crate) fn header_value(value: &str) -> bool {
    !value.trim().is_empty() && value.parse::<HeaderValue>().is_ok()
}
/// Milliseconds, rounded up: a call with time left never announces none.
fn grpc_timeout(remaining: Duration) -> String {
    format!(
        "{}m",
        remaining
            .as_millis()
            .saturating_add(u128::from(
                !remaining.subsec_nanos().is_multiple_of(1_000_000)
            ))
            .max(1)
    )
}
/// One uncompressed gRPC message.
fn frame(encoded: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(encoded.len() + 5);
    frame.push(0);
    frame.extend_from_slice(&(encoded.len() as u32).to_be_bytes());
    frame.extend_from_slice(encoded);
    frame
}
impl GameClient {
    /// `remaining` is the time until the deadline of the call.
    pub(super) fn request(
        &self,
        route: &str,
        encoded: &[u8],
        remaining: Duration,
        versions: &VersionHeaders,
        auth: Option<&Auth>,
    ) -> Result<Request<Full<Bytes>>, AppError> {
        let mut request = Request::post(format!("{}{route}", self.settings.endpoint))
            .header("content-type", "application/grpc+proto")
            .header("user-agent", self.settings.user_agent)
            .header("te", "trailers")
            .header("grpc-accept-encoding", "identity")
            .header("grpc-timeout", grpc_timeout(remaining))
            .header("x-platform", self.settings.platform.header())
            .header("x-client-version", &self.settings.client_version)
            .header("x-request-id", uuid::Uuid::new_v4().to_string());
        let family = self.settings.region.family();
        if let Some(version) = &versions.master {
            request = request.header("x-master-version", version);
        }
        // Anonymous endpoints never receive game credentials.
        if authenticated(route) {
            let auth = auth.ok_or(AppError::AccountUnavailable)?;
            request = request
                .header("x-player-id", &auth.player_id)
                .header("x-player-credential", &auth.credential);
            if family.requires_resource_version() {
                if let Some(version) = &versions.resource {
                    request = request.header("x-resource-version", version);
                }
            }
        }
        if family.sends_player_bid() && (route == PLAYER_LOGIN || authenticated(route)) {
            let bid = auth
                .and_then(|a| a.bid.as_deref())
                .ok_or(AppError::AccountUnavailable)?;
            request = request.header("x-player-bid", bid);
        }
        request
            .body(Full::new(Bytes::from(frame(encoded))))
            .map_err(|_| AppError::Protocol)
    }
}
