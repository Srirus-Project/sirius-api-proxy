//! Delivery of a notice to one consumer.
use reqwest::{header, StatusCode};
use serde::Deserialize;
use sirius_core::scope::Scope;
use sirius_internal::{hint::UpdateHint, paths};
use sirius_net::{client::http_client, origin::Origin, response::read_body, token::ServiceToken};
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid Master notification destination or hint")]
    Config,
    #[error("installed Master snapshot could not be read")]
    Snapshot,
    #[error("Master notification delivery failed")]
    Delivery,
}
impl Error {
    /// For the log.
    pub(super) fn code(&self) -> &'static str {
        match self {
            Self::Config => "configuration",
            Self::Snapshot => "snapshot",
            Self::Delivery => "delivery_incomplete",
        }
    }
}

/// One consumer's delivery state. A restart may resend the current hint safely.
/// Failed requests do not advance the acknowledgement, so the caller can retry.
pub struct Target {
    http: reqwest::Client,
    url: reqwest::Url,
    token: ServiceToken,
    scope: Scope,
    accepted: Option<String>,
}
impl Target {
    pub fn new(
        origin: &str,
        token: &str,
        scope: Scope,
        regional_paths: bool,
        allow_http: bool,
        timeout_ms: u64,
    ) -> Result<Self, Error> {
        if !scope.region.master_supported() || !(100..=30_000).contains(&timeout_ms) {
            return Err(Error::Config);
        }
        let origin = Origin::parse(origin, allow_http).map_err(|_| Error::Config)?;
        let token = ServiceToken::new(token).map_err(|_| Error::Config)?;
        let http = http_client(
            Duration::from_millis(timeout_ms.min(5_000)),
            Duration::from_millis(timeout_ms),
        )
        .map_err(|_| Error::Config)?;
        Ok(Self {
            http,
            url: origin.at(&paths::master_sync(scope.region, regional_paths)),
            token,
            scope,
            accepted: None,
        })
    }
    /// The content that the consumer acknowledged last.
    pub(super) fn accepted(&self) -> Option<&str> {
        self.accepted.as_deref()
    }
    /// Returns false when this content was already acknowledged. Callers must
    /// obtain the hash from committed CURRENT, never an uncommitted staging tree.
    pub async fn deliver(&mut self, content_sha256: &str) -> Result<bool, Error> {
        if content_sha256.len() != 64 || !content_sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Config);
        }
        if self.accepted.as_deref() == Some(content_sha256) {
            return Ok(false);
        }
        let hint = UpdateHint {
            scope: self.scope.clone(),
            content_sha256: content_sha256.into(),
        };
        let response = self
            .token
            .authorize(self.http.post(self.url.clone()))
            .header(header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&hint).map_err(|_| Error::Config)?)
            .send()
            .await
            .map_err(|_| Error::Delivery)?;
        if response.status() != StatusCode::ACCEPTED {
            return Err(Error::Delivery);
        }
        let bytes = read_body(response, 1024)
            .await
            .map_err(|_| Error::Delivery)?;
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Reply {
            status: String,
        }
        let reply: Reply = serde_json::from_slice(&bytes).map_err(|_| Error::Delivery)?;
        if reply.status != "accepted" {
            return Err(Error::Delivery);
        }
        self.accepted = Some(content_sha256.into());
        Ok(true)
    }
}
