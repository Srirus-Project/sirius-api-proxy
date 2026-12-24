//! Downloads from a CDN: timeouts, attempts, limits and an optional proxy.
use crate::{
    client,
    proxy::http_proxy,
    response::{read_body, BodyError},
};
use reqwest::StatusCode;
use serde::{Deserialize, Deserializer};
use sirius_core::problems::{collect, gather, ConfigProblems, Problems};
use std::time::Duration;

#[cfg(test)]
mod tests;

/// Never contains a URL, a credential or a part of the answer.
#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error("download policy, proxy or proxy credential is invalid")]
    Policy,
    #[error("download was interrupted")]
    Interrupted,
    #[error("CDN returned HTTP {0}")]
    Http(u16),
    #[error("download is larger than allowed")]
    TooLarge,
}
impl From<BodyError> for DownloadError {
    fn from(error: BodyError) -> Self {
        match error {
            BodyError::TooLarge => Self::TooLarge,
            BodyError::Incomplete(_) => Self::Interrupted,
        }
    }
}
/// HTTP policy for CDN traffic, independent of game RPC transport.
///
/// Omitted fields take the defaults of where the block appears: [`Network::master`] under
/// `master_update`, [`Network::default`] elsewhere (see [`Network::deserialize_master`]).
#[derive(Clone)]
pub struct Network {
    pub connect_timeout_ms: u64,
    pub request_timeout_ms: u64,
    pub update_timeout_seconds: u64,
    pub attempts: usize,
    pub retry_delay_ms: u64,
    pub max_retry_delay_ms: u64,
    pub proxy_url_env: Option<String>,
    pub proxy_authorization_env: Option<String>,
}
impl Default for Network {
    fn default() -> Self {
        Self {
            connect_timeout_ms: 10_000,
            request_timeout_ms: 60_000,
            update_timeout_seconds: 600,
            attempts: 1,
            retry_delay_ms: 250,
            max_retry_delay_ms: 5_000,
            proxy_url_env: None,
            proxy_authorization_env: None,
        }
    }
}
/// The written fields of a `network` block; the rest come from the context's defaults.
/// A written value must be present: `attempts: ~` is an error, not the default.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PartialNetwork {
    #[serde(default, deserialize_with = "present")]
    connect_timeout_ms: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    request_timeout_ms: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    update_timeout_seconds: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    attempts: Option<usize>,
    #[serde(default, deserialize_with = "present")]
    retry_delay_ms: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    max_retry_delay_ms: Option<u64>,
    #[serde(default)]
    proxy_url_env: Option<String>,
    #[serde(default)]
    proxy_authorization_env: Option<String>,
}
fn present<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(d).map(Some)
}
impl PartialNetwork {
    fn over(self, base: Network) -> Network {
        Network {
            connect_timeout_ms: self.connect_timeout_ms.unwrap_or(base.connect_timeout_ms),
            request_timeout_ms: self.request_timeout_ms.unwrap_or(base.request_timeout_ms),
            update_timeout_seconds: self
                .update_timeout_seconds
                .unwrap_or(base.update_timeout_seconds),
            attempts: self.attempts.unwrap_or(base.attempts),
            retry_delay_ms: self.retry_delay_ms.unwrap_or(base.retry_delay_ms),
            max_retry_delay_ms: self.max_retry_delay_ms.unwrap_or(base.max_retry_delay_ms),
            proxy_url_env: self.proxy_url_env.or(base.proxy_url_env),
            proxy_authorization_env: self
                .proxy_authorization_env
                .or(base.proxy_authorization_env),
        }
    }
}
impl<'de> Deserialize<'de> for Network {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(PartialNetwork::deserialize(d)?.over(Self::default()))
    }
}
impl Network {
    /// Master CDN defaults. A Master update downloads every table, so like the original
    /// updater (3 attempts, `Haruki-Sekai-API@9a53714:src/updater/master.rs:22-23`) a
    /// transient failure is retried instead of discarding the whole pass. The delays stay
    /// those of 1.2.3 so configs that only lower `max_retry_delay_ms` remain valid.
    pub fn master() -> Self {
        Self {
            attempts: 3,
            ..Self::default()
        }
    }
    /// `deserialize_with` for `master_update.network`: omitted fields use [`Network::master`].
    pub fn deserialize_master<'de, D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(PartialNetwork::deserialize(d)?.over(Self::master()))
    }
    pub fn validate(&self) -> Result<(), DownloadError> {
        collect(|problems| self.check(problems)).map_err(|_| DownloadError::Policy)
    }
    pub fn check(&self, problems: &mut Problems) {
        problems.range("connect_timeout_ms", self.connect_timeout_ms, 100..=300_000);
        problems.range("request_timeout_ms", self.request_timeout_ms, 100..=300_000);
        problems.range(
            "update_timeout_seconds",
            self.update_timeout_seconds,
            1..=3600,
        );
        problems.range("attempts", self.attempts, 1..=8);
        problems.range("retry_delay_ms", self.retry_delay_ms, 1..=10_000);
        problems.unless(
            (self.retry_delay_ms..=30_000).contains(&self.max_retry_delay_ms),
            "max_retry_delay_ms",
            "must be retry_delay_ms to 30000",
        );
        problems.unless(
            self.proxy_url_env.is_some() || self.proxy_authorization_env.is_none(),
            "proxy_authorization_env",
            "needs proxy_url_env",
        );
        for (setting, name) in [
            ("proxy_url_env", &self.proxy_url_env),
            ("proxy_authorization_env", &self.proxy_authorization_env),
        ] {
            if let Some(name) = name {
                problems.variable(setting, name, 256);
            }
        }
    }
    /// Reports variables of the proxy that [`Self::client`] cannot use.
    pub fn check_environment(&self, problems: &mut Problems) {
        problems.keep("", self.proxy());
    }
    fn proxy(&self) -> Result<Option<reqwest::Proxy>, ConfigProblems> {
        let Some(name) = &self.proxy_url_env else {
            return Ok(None);
        };
        gather(|problems| {
            let url = problems.secret("proxy_url_env", name);
            let setting = "proxy_authorization_env";
            let authorization = match &self.proxy_authorization_env {
                Some(name) => {
                    let value = problems.secret(setting, name)?;
                    let valid = value.len() <= 4096 && !value.trim().is_empty();
                    problems.holds(valid, setting, name, "must hold 1 to 4096 characters");
                    Some(value)
                }
                None => None,
            };
            let proxy = http_proxy(&url?, authorization.as_deref()).ok();
            problems.holds(
                proxy.is_some(),
                "proxy_url_env",
                name,
                "must hold an HTTP or HTTPS origin without credentials",
            );
            proxy.map(Some)
        })
    }
    /// A client with these timeouts and this proxy. `user_agent` is what the CDN sees of the
    /// program.
    pub fn client(&self, user_agent: &str) -> Result<reqwest::Client, DownloadError> {
        self.validate()?;
        let mut builder = client::builder(
            Duration::from_millis(self.connect_timeout_ms),
            Duration::from_millis(self.request_timeout_ms),
        )
        .user_agent(user_agent);
        if let Some(proxy) = self.proxy().map_err(|_| DownloadError::Policy)? {
            builder = builder.proxy(proxy);
        }
        builder.build().map_err(|_| DownloadError::Policy)
    }
    /// The body of an exact 200 answer to a GET with optional Basic credentials, of at most
    /// `limit` bytes. Interrupted requests and answers that promise a recovery are repeated up to
    /// `attempts`; nothing here bounds all of them together.
    pub async fn download(
        &self,
        http: &reqwest::Client,
        url: &str,
        basic: Option<(&str, &str)>,
        limit: u64,
    ) -> Result<Vec<u8>, DownloadError> {
        for attempt in 0..self.attempts {
            match download_once(http, url, basic, limit).await {
                Err(error) if self.retry(&error, attempt) => {
                    tokio::time::sleep(self.delay(attempt)).await
                }
                result => return result,
            }
        }
        Err(DownloadError::Interrupted)
    }
    fn retry(&self, error: &DownloadError, attempt: usize) -> bool {
        attempt + 1 < self.attempts
            && matches!(
                error,
                DownloadError::Interrupted | DownloadError::Http(429 | 500..=599)
            )
    }
    fn delay(&self, attempt: usize) -> Duration {
        Duration::from_millis((self.retry_delay_ms * (1 << attempt)).min(self.max_retry_delay_ms))
    }
}
async fn download_once(
    http: &reqwest::Client,
    url: &str,
    basic: Option<(&str, &str)>,
    limit: u64,
) -> Result<Vec<u8>, DownloadError> {
    let mut request = http.get(url);
    if let Some((username, password)) = basic {
        request = request.basic_auth(username, Some(password));
    }
    let response = request
        .send()
        .await
        .map_err(|_| DownloadError::Interrupted)?;
    if response.status() != StatusCode::OK {
        return Err(DownloadError::Http(response.status().as_u16()));
    }
    Ok(read_body(response, limit).await?)
}
