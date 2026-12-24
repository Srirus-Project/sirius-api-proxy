//! A call as an HTTP/2 request. The names, values and order of the headers are what the game sees,
//! so the transcripts of `tests/fixtures/game-wire` pin them.
use super::kind::RpcKind;
use crate::{accounts::Auth, client::GameClient, version::VersionHeaders};
use bytes::Bytes;
use http_body_util::Full;
use hyper::{header::HeaderValue, Request};
use sirius_core::{error::AppError, header::header_value};
use std::time::Duration;

/// On whose behalf a request is sent. The kind of the call decides what of it the game is told.
#[derive(Clone, Copy)]
pub(crate) enum Caller<'a> {
    /// Nobody in particular.
    Anyone,
    /// The player of an account.
    Player(&'a Auth),
    /// An account that has no player yet. `bid` is the ID of its SDK user.
    Login { account: &'a str, bid: &'a str },
}
impl<'a> Caller<'a> {
    /// The configured name of the account.
    pub(super) fn account(self) -> Option<&'a str> {
        match self {
            Self::Anyone => None,
            Self::Player(auth) => Some(&auth.account),
            Self::Login { account, .. } => Some(account),
        }
    }
    pub(super) fn player(self) -> Option<&'a Auth> {
        match self {
            Self::Player(auth) => Some(auth),
            Self::Anyone | Self::Login { .. } => None,
        }
    }
    fn bid(self) -> Option<&'a str> {
        match self {
            Self::Anyone => None,
            Self::Player(auth) => auth.bid.as_deref(),
            Self::Login { bid, .. } => Some(bid),
        }
    }
}
/// Whether `value` can be sent as the ID or the credential of a player.
pub(crate) fn sendable(value: &str) -> bool {
    !value.trim().is_empty() && header_value(value).is_some()
}
fn header(value: &str) -> Result<HeaderValue, AppError> {
    header_value(value).ok_or(AppError::Protocol)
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
    /// `remaining` is the time until the deadline of the call, and `versions` what
    /// [`RpcKind::headers`] lets this call state. A caller that cannot name what the call needs is
    /// refused.
    pub(super) fn request(
        &self,
        route: &str,
        encoded: &[u8],
        remaining: Duration,
        versions: &VersionHeaders,
        caller: Caller<'_>,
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
        let rules = RpcKind::of(route).headers(self.settings.region.family());
        if let Some(version) = &versions.master {
            request = request.header("x-master-version", header(version)?);
        }
        if rules.player {
            let auth = caller.player().ok_or(AppError::AccountUnavailable)?;
            request = request
                .header("x-player-id", header(&auth.player_id)?)
                .header("x-player-credential", header(&auth.credential)?);
        }
        if let Some(version) = &versions.resource {
            request = request.header("x-resource-version", header(version)?);
        }
        if rules.bid {
            let bid = caller.bid().ok_or(AppError::AccountUnavailable)?;
            request = request.header("x-player-bid", header(bid)?);
        }
        request
            .body(Full::new(Bytes::from(frame(encoded))))
            .map_err(|_| AppError::Protocol)
    }
}
