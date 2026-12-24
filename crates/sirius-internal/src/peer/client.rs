//! One-attempt peer HTTP transport. Node ordering and replay policy belong to the router.
use super::{Failure, Identity, Outcome, Reply, Request, CONTRACT_VERSION};
use crate::paths;
use reqwest::{header, StatusCode, Url};
use serde::Deserialize;
use sirius_core::{
    problems::{collect, Problems},
    region::Region,
};
use sirius_net::{
    client::http_client,
    origin::Origin,
    response::{is_json, read_body, BodyError},
    token::ServiceToken,
};
use std::time::Duration;

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    pub connect_timeout_ms: u64,
    pub request_timeout_ms: u64,
    pub max_response_bytes: usize,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            connect_timeout_ms: 5_000,
            request_timeout_ms: 20_000,
            max_response_bytes: 16 * 1024 * 1024,
        }
    }
}
impl Policy {
    pub fn validate(&self) -> Result<(), Error> {
        collect(|problems| self.check(problems)).map_err(|_| Error::Config)
    }
    pub fn check(&self, problems: &mut Problems) {
        problems.range("connect_timeout_ms", self.connect_timeout_ms, 100..=300_000);
        problems.range("request_timeout_ms", self.request_timeout_ms, 100..=300_000);
        problems.unless(
            self.connect_timeout_ms <= self.request_timeout_ms,
            "connect_timeout_ms",
            "must not exceed request_timeout_ms",
        );
        problems.range(
            "max_response_bytes",
            self.max_response_bytes,
            1024..=128 * 1024 * 1024,
        );
    }
}
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid peer destination, policy or request")]
    Config,
    #[error("peer deadline expired before transmission")]
    NotSent,
    #[error("peer connection failed before transmission")]
    Connect,
    #[error("peer request timed out; execution is uncertain")]
    Timeout,
    #[error("peer transport failed; execution is uncertain")]
    Transport,
    #[error("peer returned HTTP {0}")]
    Status(u16),
    #[error("invalid peer response; execution is uncertain")]
    Protocol,
}
/// HTTP statuses a Sirius executor (1.2.0 onward) answers on the peer route only before its
/// handler dispatches a game call: bearer rejection (401), a route or method it does not serve
/// (404, 405), the 16 KiB body limit (413), the content type (415) and malformed, invalid or
/// untyped request bodies (400, 422). Every dispatched query answers 200 with a typed outcome.
pub const PRE_DISPATCH_STATUSES: &[u16] = &[400, 401, 404, 405, 413, 415, 422];
impl Error {
    /// Only these failures prove that this transport did not submit the query.
    pub fn definitely_not_sent(&self) -> bool {
        matches!(self, Self::Config | Self::NotSent | Self::Connect)
    }
    /// The query was submitted, but the executor provably rejected it before game dispatch.
    /// Assumes no intermediary synthesizes these statuses after forwarding the request.
    pub fn rejected_before_dispatch(&self) -> bool {
        matches!(self, Self::Status(s) if PRE_DISPATCH_STATUSES.contains(s))
    }
}
pub struct Client {
    http: reqwest::Client,
    url: Url,
    region: Region,
    token: ServiceToken,
    policy: Policy,
}
impl Client {
    pub fn new(
        origin: &str,
        token: &str,
        region: Region,
        regional_paths: bool,
        allow_http: bool,
        policy: Policy,
    ) -> Result<Self, Error> {
        policy.validate()?;
        if region == Region::Cn {
            return Err(Error::Config);
        }
        let origin = Origin::parse(origin, allow_http).map_err(|_| Error::Config)?;
        let token = ServiceToken::new(token).map_err(|_| Error::Config)?;
        let http = http_client(
            Duration::from_millis(policy.connect_timeout_ms),
            Duration::from_millis(policy.request_timeout_ms),
        )
        .map_err(|_| Error::Config)?;
        Ok(Self {
            http,
            url: origin.at(&paths::peer_query(region, regional_paths)),
            region,
            token,
            policy,
        })
    }
    pub async fn call(
        &self,
        request: &Request,
        deadline: tokio::time::Instant,
    ) -> Result<Reply, Error> {
        validate_identity(&request.identity)?;
        let (route, _) = request.operation.rpc().map_err(|_| Error::Config)?;
        if request.identity.region != self.region
            || !sirius_core::rpc::for_family(self.region.family()).contains(&route)
            || uuid::Uuid::parse_str(&request.request_id)
                .map_or(true, |id| id.to_string() != request.request_id)
        {
            return Err(Error::Config);
        }
        let bytes = serde_json::to_vec(request).map_err(|_| Error::Config)?;
        if bytes.len() > 16 * 1024 {
            return Err(Error::Config);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(Error::NotSent);
        }
        tokio::time::timeout_at(deadline, self.send(request, bytes))
            .await
            .map_err(|_| Error::Timeout)?
    }
    async fn send(&self, request: &Request, bytes: Vec<u8>) -> Result<Reply, Error> {
        let response = self
            .token
            .authorize(self.http.post(self.url.clone()))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json")
            .body(bytes)
            .send()
            .await
            .map_err(transport_error)?;
        if response.status() != StatusCode::OK {
            return Err(Error::Status(response.status().as_u16()));
        }
        if !is_json(&response)
            || response
                .headers()
                .get(header::CONTENT_ENCODING)
                .is_some_and(|v| v != "identity")
        {
            return Err(Error::Protocol);
        }
        let bytes = read_body(response, self.policy.max_response_bytes as u64)
            .await
            .map_err(|error| match error {
                BodyError::TooLarge => Error::Protocol,
                BodyError::Incomplete(error) => transport_error(error),
            })?;
        let reply: Reply = serde_json::from_slice(&bytes).map_err(|_| Error::Protocol)?;
        if reply.request_id != request.request_id || reply.identity != request.identity {
            return Err(Error::Protocol);
        }
        match &reply.outcome {
            Outcome::Success { data } if !data.is_object() => return Err(Error::Protocol),
            Outcome::Failure {
                kind: Failure::Game { grpc_status },
            } if !(1..=16).contains(grpc_status) => return Err(Error::Protocol),
            _ => {}
        }
        Ok(reply)
    }
}
fn transport_error(error: reqwest::Error) -> Error {
    if error.is_connect() {
        Error::Connect
    } else if error.is_timeout() {
        Error::Timeout
    } else {
        Error::Transport
    }
}
fn validate_identity(identity: &Identity) -> Result<(), Error> {
    if identity.contract_version != CONTRACT_VERSION
        || identity.region == Region::Cn
        || identity.environment.is_empty()
        || identity.environment.len() > 256
        || !identity
            .environment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || semver::Version::parse(&identity.client_version).is_err()
        || identity.protocol_sha256.len() != 64
        || !identity
            .protocol_sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(Error::Config);
    }
    Ok(())
}
