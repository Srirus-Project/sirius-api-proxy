//! Reads from the service that owns the Master data: its current manifest and pinned tables.
use super::{Config, Error};
use sirius_core::{error::AppError, region::Region, scope::Scope};
use sirius_internal::paths;
use sirius_master::{published::PublishedManifest, tables::File};
use sirius_net::{
    client::http_client,
    origin::Origin,
    response::{is_json, read_body, BodyError},
    token::ServiceToken,
};
use std::time::Duration;

const MAX_MANIFEST: u64 = 4 * 1024 * 1024;

pub(super) struct Owner {
    http: reqwest::Client,
    token: ServiceToken,
    root: reqwest::Url,
}
impl Owner {
    pub(super) fn new(policy: &Config, token: &str, region: Region) -> Result<Self, AppError> {
        let token =
            ServiceToken::new(token).map_err(|_| AppError::Config("invalid Master owner token"))?;
        let http = http_client(
            Duration::from_millis(policy.request_timeout_ms.min(10_000)),
            Duration::from_millis(policy.request_timeout_ms),
        )
        .map_err(|_| AppError::Config("Master sync HTTP initialization failed"))?;
        let root = Origin::parse(&policy.origin, policy.allow_http)
            .map_err(|_| AppError::Config("invalid Master owner origin"))?
            .at(&paths::master_data(region, policy.regional_paths));
        Ok(Self { http, token, root })
    }
    /// What the owner publishes now, for exactly this scope.
    pub(super) async fn manifest(&self, scope: &Scope) -> Result<PublishedManifest, Error> {
        let bytes = self.download("manifest", MAX_MANIFEST).await?;
        let value: PublishedManifest =
            serde_json::from_slice(&bytes).map_err(|_| Error::Integrity)?;
        value.validate(scope).map_err(|_| Error::Integrity)?;
        Ok(value)
    }
    /// One table of `snapshot`. The caller compares its content with `file`.
    pub(super) async fn table(&self, snapshot: &str, file: &File) -> Result<Vec<u8>, Error> {
        let table = file.name.trim_end_matches(".json");
        let path = format!("snapshots/{snapshot}/tables/{table}/{}", file.sha256);
        self.download(&path, file.size).await
    }
    async fn download(&self, path: &str, limit: u64) -> Result<Vec<u8>, Error> {
        let url = self.root.join(path).map_err(|_| Error::Integrity)?;
        let response = self
            .token
            .authorize(self.http.get(url))
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|_| Error::Download)?;
        // The status document tells these apart: too large an announced length is a failed request,
        // too large a body contradicts the manifest.
        if response.status() != reqwest::StatusCode::OK
            || response.content_length().is_some_and(|n| n > limit)
            || !is_json(&response)
        {
            return Err(Error::Download);
        }
        read_body(response, limit)
            .await
            .map_err(|error| match error {
                BodyError::TooLarge => Error::Integrity,
                BodyError::Incomplete(_) => Error::Download,
            })
    }
}
