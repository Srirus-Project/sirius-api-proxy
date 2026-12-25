//! Sending a call and receiving its answer, with the repetitions that anonymous reads may have.
use super::{
    classify::{classify, RawAnswer},
    request::Caller,
    Rpc,
};
use crate::{
    codes::{target_not_found, version_signal},
    kind::RpcKind,
    metrics,
    path::UpstreamAttempt,
    state::{Observed, Report},
    transport, unknown,
    version::Announcement,
};
use chrono::Utc;
use http_body_util::BodyExt;
use hyper::{body::Incoming, header::HeaderMap, Response};
use serde_json::{json, Value};
use sirius_core::{
    error::AppError,
    rpc::{SERVER_LIST, VERSION, WHOAMI},
};
use sirius_protocol::{normalize_servers, Decoded, ProtocolBundle};
use std::time::Duration;

/// What a call got from the game.
#[derive(Clone)]
pub(crate) struct Answer {
    pub(crate) value: Value,
    /// Only for VERSION.
    pub(crate) announcement: Option<Announcement>,
}
impl From<Value> for Answer {
    fn from(value: Value) -> Self {
        Self {
            value,
            announcement: None,
        }
    }
}
/// The end of one attempt.
pub(crate) struct Exchange {
    pub(crate) result: Result<Answer, AppError>,
    /// The response's `x-sirius-error-code` (only `[A-Z0-9_]`), unless it is about a player that was
    /// looked up.
    pub(crate) code: Option<String>,
}
impl Rpc {
    /// Asks the game for its versions, which are then what the other calls state.
    pub(crate) async fn version(
        &self,
        protocol: &ProtocolBundle,
        deadline: tokio::time::Instant,
    ) -> Result<(), AppError> {
        let answered = self.execute(protocol, VERSION, json!({}), deadline).await;
        answered.result.map(drop)
    }
    /// A call without an account. It may be repeated, up to `upstream.anonymous_attempts` times.
    pub(crate) async fn execute(
        &self,
        protocol: &ProtocolBundle,
        route: &str,
        input: Value,
        deadline: tokio::time::Instant,
    ) -> Exchange {
        let mut attempt = 0;
        loop {
            let answered = self
                .execute_once(protocol, route, input.clone(), Caller::Anyone, deadline)
                .await;
            attempt += 1;
            // A version signal would repeat with the same headers; the next call refreshes.
            if attempt >= self.settings.upstream.anonymous_attempts
                || !matches!(
                    answered.result,
                    Err(AppError::Transport | AppError::Grpc(14))
                )
                || version_signal(answered.code.as_deref())
                || self.state.lock().await.maintenance()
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
    /// One unary call: sent, classified, observed and, when it succeeded, decoded.
    pub(crate) async fn execute_once(
        &self,
        protocol: &ProtocolBundle,
        route: &str,
        input: Value,
        caller: Caller<'_>,
        deadline: tokio::time::Instant,
    ) -> Exchange {
        // Counts for the path and the metrics when it is dropped, so also when this call is
        // abandoned.
        let kind = RpcKind::of(route);
        let mut attempt = UpstreamAttempt::game(&self.paths, kind, caller.account(), deadline);
        let exchange = self
            .exchange(protocol, route, input, caller, deadline, &mut attempt)
            .await;
        attempt.ended(exchange.result.as_ref().map(|_| ()).map_err(AppError::code));
        exchange
    }
    async fn exchange(
        &self,
        protocol: &ProtocolBundle,
        route: &str,
        input: Value,
        caller: Caller<'_>,
        deadline: tokio::time::Instant,
        attempt: &mut UpstreamAttempt<'_>,
    ) -> Exchange {
        let sent = self
            .send(protocol, route, input, caller, deadline, attempt)
            .await;
        let (answer, sent_version) = match sent {
            Ok(sent) => sent,
            Err(error) => {
                return Exchange {
                    result: Err(error),
                    code: None,
                }
            }
        };
        let class = classify(&answer);
        attempt.over(Some(class.path));
        if let Some(code) = &class.code {
            metrics::answered_with(self.settings.region, RpcKind::of(route), code);
        }
        let observed = self
            .versions
            .observe(&Report {
                metadata: &answer.metadata,
                grpc_status: class.grpc_status,
                code: class.code.as_deref(),
                sent_version: sent_version.as_deref(),
            })
            .await;
        let maintenance = observed.maintenance;
        let result = match class.message {
            Ok(message) => {
                self.accept(protocol, route, caller, message, &answer.metadata, observed)
                    .await
            }
            Err(error) => Err(error),
        };
        if result.is_ok() && !maintenance {
            self.state.lock().await.succeeded(Utc::now());
        }
        if target_not_found(
            self.settings.region.family(),
            route,
            &result,
            class.code.as_deref(),
        ) {
            // The session worked; the looked-up player does not exist on this server (on Global
            // including players of another region).
            return Exchange {
                result: Err(AppError::NotFound),
                code: None,
            };
        }
        Exchange {
            result,
            code: class.code,
        }
    }
    /// Sends the request and waits for the answer. Beside it, the Master version that the request
    /// stated.
    async fn send(
        &self,
        protocol: &ProtocolBundle,
        route: &str,
        input: Value,
        caller: Caller<'_>,
        deadline: tokio::time::Instant,
        attempt: &mut UpstreamAttempt<'_>,
    ) -> Result<(RawAnswer, Option<String>), AppError> {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(AppError::Timeout);
        }
        let encoded = protocol.encode(route, input)?;
        let kind = RpcKind::of(route);
        let versions = self.state.lock().await.version().headers(kind);
        let request = self.request(route, &encoded, remaining, &versions, caller)?;
        attempt.sent();
        let response = self.http.request(request).await.map_err(|error| {
            let error = transport::classify(error);
            attempt.fault(&error);
            error
        })?;
        let answer = self.receive(response, attempt).await?;
        Ok((answer, versions.master))
    }
    /// Reads the whole answer of the game. Any other server is known by its headers, and what it sends
    /// after them is dropped: an error page may be larger than an answer or never end.
    async fn receive(
        &self,
        response: Response<Incoming>,
        attempt: &mut UpstreamAttempt<'_>,
    ) -> Result<RawAnswer, AppError> {
        let (head, mut body) = response.into_parts();
        let mut answer = RawAnswer {
            http_status: head.status,
            content_type: head.headers.get("content-type").cloned(),
            metadata: head.headers,
            body: Vec::new(),
        };
        if !answer.is_grpc() {
            return Ok(answer);
        }
        while let Some(frame) = body.frame().await {
            let Ok(frame) = frame else {
                attempt.fault(&AppError::Transport);
                return Err(AppError::Transport);
            };
            if let Some(data) = frame.data_ref() {
                if answer.body.len().saturating_add(data.len())
                    > self.settings.upstream.max_response_bytes
                {
                    // The route's own limit, not a path fault.
                    attempt.over(None);
                    return Err(AppError::Protocol);
                }
                answer.body.extend_from_slice(data);
            }
            if let Some(trailers) = frame.trailers_ref() {
                answer.metadata.extend(trailers.clone());
            }
        }
        Ok(answer)
    }
    /// Decodes a successful answer, checks it and takes over the versions and the snapshot that it
    /// announces.
    async fn accept(
        &self,
        protocol: &ProtocolBundle,
        route: &str,
        caller: Caller<'_>,
        message: &[u8],
        metadata: &HeaderMap,
        observed: Observed,
    ) -> Result<Answer, AppError> {
        let Decoded { mut value, unknown } = protocol.decode_answer(route, message)?;
        let region = self.settings.region;
        unknown::note(&self.state, region, protocol, route, message, unknown).await;
        if route == WHOAMI
            && value.get("playerId").and_then(Value::as_str)
                != caller.player().map(|auth| auth.player_id.as_str())
        {
            return Err(AppError::Protocol);
        }
        if route == SERVER_LIST {
            normalize_servers(&protocol.pool, &mut value);
        }
        let announcement = if route == VERSION {
            Some(self.versions.adopt(&value, metadata, observed).await?)
        } else {
            None
        };
        self.snapshots
            .announced(metadata, &protocol.status.version)
            .await;
        Ok(Answer {
            value,
            announcement,
        })
    }
}
