//! Sending a call and receiving its answer, with the repetitions that anonymous reads may have.
use super::classify::{self, application_code, UNDER_MAINTENANCE};
use crate::{
    accounts::Auth, client::GameClient, path::UpstreamAttempt, transport, version::Announcement,
};
use http_body_util::BodyExt;
use hyper::{body::Incoming, header::HeaderMap};
use serde_json::Value;
use sirius_core::{
    error::AppError,
    rpc::{version_signal, ANNOUNCEMENT, ANNOUNCEMENTS, SERVER_LIST, VERSION, WHOAMI},
};
use sirius_protocol::{normalize_servers, ProtocolBundle};
use std::time::Duration;

/// The end of one attempt.
pub(crate) struct Exchange {
    pub(crate) result: Result<Value, AppError>,
    /// The response's `x-sirius-error-code` (only `[A-Z0-9_]`).
    pub(crate) code: Option<String>,
    /// Only for a successful VERSION.
    pub(crate) announcement: Option<Announcement>,
}
impl GameClient {
    /// A call that may be repeated: anonymous reads up to `upstream.anonymous_attempts` times.
    pub(crate) async fn execute(
        &self,
        protocol: &ProtocolBundle,
        route: &str,
        input: Value,
        auth: Option<&Auth>,
        deadline: tokio::time::Instant,
    ) -> Exchange {
        let attempts = if matches!(route, VERSION | ANNOUNCEMENTS | ANNOUNCEMENT | SERVER_LIST) {
            self.settings.upstream.anonymous_attempts
        } else {
            1
        };
        let mut attempt = 0;
        loop {
            let answered = self
                .execute_once(protocol, route, input.clone(), auth, deadline)
                .await;
            attempt += 1;
            // A version signal would repeat with the same headers; the next call refreshes.
            if attempt >= attempts
                || !matches!(
                    answered.result,
                    Err(AppError::Transport | AppError::Grpc(14))
                )
                || version_signal(answered.code.as_deref())
                || self.state.lock().await.observation.maintenance
            {
                return answered;
            }
            // Keep retries inside the logical call's deadline, protocol generation and permit.
            let delay = self
                .settings
                .upstream
                .retry_delay_ms
                .saturating_mul(1 << (attempt - 1));
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
    }
    /// One unary call.
    pub(crate) async fn execute_once(
        &self,
        protocol: &ProtocolBundle,
        route: &str,
        input: Value,
        auth: Option<&Auth>,
        deadline: tokio::time::Instant,
    ) -> Exchange {
        let mut attempt = UpstreamAttempt {
            client: self,
            sdk: false,
            source: auth.map(|a| a.account.clone()),
            deadline,
            sent: false,
            outcome: None,
            code: None,
            announcement: None,
        };
        let result = self
            .execute_once_inner(protocol, route, input, auth, deadline, &mut attempt)
            .await;
        Exchange {
            result,
            code: attempt.code.take(),
            announcement: attempt.announcement.take(),
        }
    }
    async fn execute_once_inner(
        &self,
        protocol: &ProtocolBundle,
        route: &str,
        input: Value,
        auth: Option<&Auth>,
        deadline: tokio::time::Instant,
        attempt: &mut UpstreamAttempt<'_>,
    ) -> Result<Value, AppError> {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(AppError::Timeout);
        }
        let encoded = protocol.encode(route, input)?;
        let versions = self.version_headers(route).await;
        let request = self.request(route, &encoded, remaining, &versions, auth)?;
        attempt.sent = true;
        let response = match self.http.request(request).await {
            Ok(response) => response,
            Err(error) => {
                let error = transport::classify(error);
                attempt.fault(&error);
                return Err(error);
            }
        };
        let grpc = classify::is_grpc(&response);
        let mut metadata = response.headers().clone();
        let bytes = self
            .receive(response.into_body(), &mut metadata, attempt)
            .await?;
        let status = classify::grpc_status(&metadata);
        attempt.code = application_code(&metadata);
        let code = attempt.code.as_deref();
        attempt.outcome = Some(Some(classify::path_outcome(grpc, status, code)));
        let cdn = self
            .observe(&metadata, status, versions.master.as_deref())
            .await;
        let message = classify::message(grpc, status, code, &metadata, &bytes)?;
        let mut value = protocol.decode(route, message)?;
        if route == WHOAMI
            && value.get("playerId").and_then(Value::as_str) != auth.map(|a| a.player_id.as_str())
        {
            return Err(AppError::Protocol);
        }
        if route == SERVER_LIST {
            normalize_servers(&protocol.pool, &mut value);
        }
        if route == VERSION {
            let maintenance = code == Some(UNDER_MAINTENANCE);
            let announcement = self
                .adopt_version(&value, &metadata, cdn, maintenance)
                .await?;
            attempt.announcement = Some(announcement);
        }
        self.promote_snapshot(&metadata, &protocol.status.version)
            .await;
        Ok(value)
    }
    /// The body of an answer. Its trailers are added to `metadata`.
    async fn receive(
        &self,
        mut body: Incoming,
        metadata: &mut HeaderMap,
        attempt: &mut UpstreamAttempt<'_>,
    ) -> Result<Vec<u8>, AppError> {
        let mut bytes = Vec::new();
        while let Some(frame) = body.frame().await {
            let Ok(frame) = frame else {
                attempt.fault(&AppError::Transport);
                return Err(AppError::Transport);
            };
            if let Some(data) = frame.data_ref() {
                if bytes.len().saturating_add(data.len())
                    > self.settings.upstream.max_response_bytes
                {
                    // The route's own limit, not a path fault.
                    attempt.outcome = Some(None);
                    return Err(AppError::Protocol);
                }
                bytes.extend_from_slice(data);
            }
            if let Some(trailers) = frame.trailers_ref() {
                metadata.extend(trailers.clone());
            }
        }
        Ok(bytes)
    }
}
