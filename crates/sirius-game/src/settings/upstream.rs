//! The `upstream` section: how the game is called.
use serde::Deserialize;
use sirius_core::{
    error::AppError,
    problems::{collect, Problems},
};
use sirius_net::proxy::proxy_uri;
use std::time::Duration;

#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpstreamConfig {
    pub connect_timeout_ms: u64,
    pub proxy_url_env: Option<String>,
    pub proxy_authorization_env: Option<String>,
    pub timeout_ms: u64,
    pub max_response_bytes: usize,
    pub max_inflight: usize,
    /// Total attempts for verified anonymous read RPCs; authenticated reads never replay.
    pub anonymous_attempts: usize,
    pub retry_delay_ms: u64,
    /// Anonymous calls in flight at once while `session_lock` is true; omitted means
    /// min(4, `max_inflight`). 1 restores the 1.2.x serialization of anonymous calls.
    pub anonymous_max_inflight: Option<usize>,
    /// Also share one execution among identical concurrent ranking reads (one account's result).
    pub coalesce_public_reads: bool,
    /// HTTP/2 PING interval while a call is open on a silent connection; omitted means
    /// min(10000, `timeout_ms` / 2) and 0 disables keepalive (see `http2_keepalive`).
    pub http2_keepalive_interval_ms: Option<u64>,
    /// Wait for a PING acknowledgement before closing the connection; omitted means
    /// min(5000, `timeout_ms` / 4).
    pub http2_keepalive_timeout_ms: Option<u64>,
    /// Age after which `x-master-version` is refreshed by a Version call before the next RPC.
    pub version_max_age_seconds: u64,
}
impl Default for UpstreamConfig {
    fn default() -> Self {
        Self {
            connect_timeout_ms: 10_000,
            proxy_url_env: None,
            proxy_authorization_env: None,
            timeout_ms: 20_000,
            max_response_bytes: 8 * 1024 * 1024,
            max_inflight: 64,
            anonymous_attempts: 1,
            retry_delay_ms: 250,
            anonymous_max_inflight: None,
            coalesce_public_reads: false,
            http2_keepalive_interval_ms: None,
            http2_keepalive_timeout_ms: None,
            version_max_age_seconds: 600,
        }
    }
}
impl UpstreamConfig {
    pub fn validate(&self) -> Result<(), AppError> {
        Ok(collect(|problems| self.check(problems))?)
    }
    pub fn check(&self, problems: &mut Problems) {
        problems.range("connect_timeout_ms", self.connect_timeout_ms, 100..=300_000);
        for (setting, name) in [
            ("proxy_url_env", &self.proxy_url_env),
            ("proxy_authorization_env", &self.proxy_authorization_env),
        ] {
            if let Some(name) = name {
                problems.present(setting, name);
            }
        }
        problems.unless(
            self.proxy_url_env.is_some() || self.proxy_authorization_env.is_none(),
            "proxy_authorization_env",
            "needs proxy_url_env",
        );
        problems.range("timeout_ms", self.timeout_ms, 100..=300_000);
        problems.range(
            "max_response_bytes",
            self.max_response_bytes,
            1024..=128 * 1024 * 1024,
        );
        problems.range("max_inflight", self.max_inflight, 1..=4096);
        problems.range("anonymous_attempts", self.anonymous_attempts, 1..=5);
        problems.range("retry_delay_ms", self.retry_delay_ms, 1..=10_000);
        if let Some(calls) = self.anonymous_max_inflight {
            problems.range("anonymous_max_inflight", calls, 1..=64);
            problems.unless(
                calls <= self.max_inflight,
                "anonymous_max_inflight",
                "must not exceed max_inflight",
            );
        }
        self.check_keepalive(problems);
        problems.range(
            "version_max_age_seconds",
            self.version_max_age_seconds,
            60..=86_400,
        );
    }
    /// Reports variables of the proxy that the transport cannot use.
    pub fn check_environment(&self, problems: &mut Problems) {
        if let Some(name) = &self.proxy_url_env {
            let address = problems.secret("proxy_url_env", name);
            problems.holds(
                address.is_none_or(|address| proxy_uri(&address).is_ok()),
                "proxy_url_env",
                name,
                "must hold an HTTP or HTTPS origin without credentials",
            );
        }
        if let Some(name) = &self.proxy_authorization_env {
            let header = problems.secret("proxy_authorization_env", name);
            problems.holds(
                header.is_none_or(|header| header.len() <= 4096),
                "proxy_authorization_env",
                name,
                "must hold at most 4096 bytes",
            );
        }
    }
    fn check_keepalive(&self, problems: &mut Problems) {
        let interval = self.http2_keepalive_interval_ms;
        problems.unless(
            interval.is_none_or(|v| v == 0 || (1_000..=300_000).contains(&v)),
            "http2_keepalive_interval_ms",
            "must be 0 or 1000 to 300000",
        );
        if let Some(timeout) = self.http2_keepalive_timeout_ms {
            problems.range("http2_keepalive_timeout_ms", timeout, 1_000..=60_000);
            problems.unless(
                interval != Some(0),
                "http2_keepalive_timeout_ms",
                "must be absent when http2_keepalive_interval_ms is 0",
            );
        }
        let both_and_deadline = "together with http2_keepalive_timeout_ms must be less than \
                                 timeout_ms, or the deadline of a call comes first";
        problems.unless(
            !self.explicit_keepalive_misses_deadline(),
            "http2_keepalive_interval_ms",
            both_and_deadline,
        );
    }
    /// HTTP/2 keepalive (PING interval, acknowledgement timeout) for the game connection pool.
    /// Derived values sum to at most 3/4 of `timeout_ms`, so a dead connection fails a call
    /// before its deadline; they stay off below a 1 s acknowledgement (`timeout_ms` < 4000)
    /// unless a key is set, which keeps 1.2.x tight-deadline configurations unchanged.
    pub(crate) fn http2_keepalive(&self) -> Option<(Duration, Duration)> {
        if self.http2_keepalive_interval_ms == Some(0) {
            return None;
        }
        let interval = self
            .http2_keepalive_interval_ms
            .unwrap_or((self.timeout_ms / 2).min(10_000));
        let ack = self
            .http2_keepalive_timeout_ms
            .unwrap_or((self.timeout_ms / 4).min(5_000));
        let explicit =
            self.http2_keepalive_interval_ms.is_some() || self.http2_keepalive_timeout_ms.is_some();
        if !explicit && ack < 1_000 {
            return None;
        }
        Some((Duration::from_millis(interval), Duration::from_millis(ack)))
    }
    /// Explicit keepalive values must detect a dead connection before the logical deadline.
    fn explicit_keepalive_misses_deadline(&self) -> bool {
        let explicit =
            self.http2_keepalive_interval_ms.is_some() || self.http2_keepalive_timeout_ms.is_some();
        explicit
            && self.http2_keepalive().is_some_and(|(interval, ack)| {
                (interval + ack).as_millis() >= u128::from(self.timeout_ms)
            })
    }
    /// Anonymous call slots used while `session_lock` is true.
    pub(crate) fn anonymous_slots(&self) -> usize {
        self.anonymous_max_inflight
            .unwrap_or(4)
            .min(self.max_inflight)
    }
}
