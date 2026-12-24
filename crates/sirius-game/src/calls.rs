//! One logical call from its entry to its answer: the shared execution, admission, the version, the
//! cache, the session and the RPC, all within one deadline.
use crate::{
    client::GameClient,
    precheck::Precheck,
    rpc::{Caller, Exchange, RpcKind},
    version::Announcement,
};
use chrono::Utc;
use serde_json::{json, Value};
use sirius_core::{
    error::AppError,
    future::BoxFuture,
    rpc::{
        strip_account_fields, target_not_found, ANNOUNCEMENT, ANNOUNCEMENTS, CHALLENGE_RANKING,
        EVENT_RANKING, MUSIC_RANKING, PLAYER_DATA, ROUTES, SERVER_LIST, VERSION, WHOAMI,
    },
};
use std::sync::Arc;

/// The outcome of a call. Identical calls at the same time share it.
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
impl GameClient {
    pub async fn call(self: &Arc<Self>, route: &str, input: Value) -> Result<Value, AppError> {
        let answer = self.call_selected(route, input, None, None, None).await?;
        Ok(answer.value)
    }
    pub async fn call_account(
        self: &Arc<Self>,
        name: &str,
        route: &str,
    ) -> Result<Value, AppError> {
        if !matches!(route, WHOAMI | PLAYER_DATA) {
            return Err(AppError::InvalidRequest);
        }
        let answer = self
            .call_selected(route, json!({}), Some(name), None, None)
            .await?;
        Ok(answer.value)
    }
    /// `name` picks an account. `refresh_key` is the stored response that the call renews, and
    /// `expected_protocol` the bundle that a peer requires.
    pub(crate) fn call_selected<'a>(
        self: &'a Arc<Self>,
        route: &'a str,
        input: Value,
        name: Option<&'a str>,
        refresh_key: Option<String>,
        expected_protocol: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Answer, AppError>> {
        Box::pin(async move {
            if !ROUTES.contains(&route) && route != SERVER_LIST {
                return Err(AppError::InvalidRequest);
            }
            // Global never sends Whoami (disabled in production): the account identity is the
            // PlayerLogin result, served without an upstream identity RPC.
            let identity_only =
                self.settings.region.family().logs_in_through_sdk() && route == WHOAMI;
            if !identity_only && !self.supported_routes().contains(&route) {
                return Err(AppError::UnsupportedRegionOperation);
            }
            let deadline = tokio::time::Instant::now() + self.timeout;
            // Response-cache hits are answered first, so they never wait for or hold a shared
            // execution, admission, the protocol barrier or an account lease.
            let mut checked = None;
            if name.is_none() && refresh_key.is_none() && !identity_only {
                match self
                    .cached_before_admission(route, &input, expected_protocol, deadline)
                    .await
                {
                    Precheck::Hit(value) => return Ok(value.into()),
                    Precheck::Miss(key) => checked = Some(key),
                    Precheck::Skipped => {}
                }
            }
            // Identical public reads share one execution, before admission, the protocol barrier
            // and account selection, so a joined caller holds none of them. Named-account and
            // cache-refresh calls always run on their own.
            if name.is_none() && refresh_key.is_none() && self.shares_execution(route) {
                let key = self.flight_key(route, &input, expected_protocol)?;
                return self
                    .flights
                    .run(key, deadline, Err(AppError::Timeout), || async move {
                        let mut result = self
                            .call_admitted(
                                route,
                                input,
                                None,
                                None,
                                expected_protocol,
                                checked,
                                deadline,
                            )
                            .await;
                        // A shared outcome never carries account-relative ranking fields.
                        if let Ok(answer) = &mut result {
                            strip_account_fields(route, &mut answer.value);
                        }
                        result.map(Arc::new)
                    })
                    .await
                    .map(|answer| Answer::clone(&answer));
            }
            self.call_admitted(
                route,
                input,
                name,
                refresh_key,
                expected_protocol,
                checked,
                deadline,
            )
            .await
        })
    }
    /// Public reads that share one execution among identical concurrent callers. Rankings spend
    /// a game account, so they join only with `upstream.coalesce_public_reads`.
    pub(crate) fn shares_execution(&self, route: &str) -> bool {
        match route {
            VERSION | SERVER_LIST | ANNOUNCEMENTS | ANNOUNCEMENT => true,
            EVENT_RANKING | MUSIC_RANKING | CHALLENGE_RANKING => {
                self.settings.upstream.coalesce_public_reads
            }
            _ => false,
        }
    }
    /// One admitted logical call: inflight permit, protocol barrier, account or anonymous slot,
    /// response cache, the upstream RPC and the resulting state. `checked` is a key the
    /// pre-admission lookup already found empty.
    #[allow(clippy::too_many_arguments)]
    async fn call_admitted(
        self: &Arc<Self>,
        route: &str,
        input: Value,
        name: Option<&str>,
        refresh_key: Option<String>,
        expected_protocol: Option<&str>,
        checked: Option<String>,
        deadline: tokio::time::Instant,
    ) -> Result<Answer, AppError> {
        let family = self.settings.region.family();
        let kind = RpcKind::of(route);
        let identity_only = family.logs_in_through_sdk() && route == WHOAMI;
        let result = async {
            let _permit = tokio::time::timeout_at(deadline, self.inflight.acquire())
                .await
                .map_err(|_| AppError::Timeout)?
                .map_err(|_| AppError::Transport)?;
            let _protocol_call = tokio::time::timeout_at(deadline, self.protocol_calls.read())
                .await
                .map_err(|_| AppError::Timeout)?;
            if expected_protocol.is_some_and(|expected| {
                self.protocol_status()
                    .map_or(true, |status| status.sha256 != expected)
            }) {
                return Err(AppError::PeerIdentityMismatch);
            }
            let lease = if kind == RpcKind::Authenticated {
                Some(
                    self.accounts
                        .lock()
                        .map_err(|_| AppError::AccountUnavailable)?
                        .select(name, matches!(route, WHOAMI | PLAYER_DATA))
                        .map_err(|e| {
                            if expected_protocol.is_some() {
                                AppError::PeerAccountUnavailable
                            } else {
                                e
                            }
                        })?,
                )
            } else {
                None
            };
            let account = lease.as_ref().map(|l| l.account.as_ref());

            let mut account_attempted = false;
            let result = tokio::time::timeout_at(deadline, async {
                // Game path admission, taken right before the first upstream contact of this
                // call; cache hits never need it.
                let mut path_ticket = None;
                let protocol = self
                    .protocol
                    .read()
                    .map_err(|_| AppError::ProtocolDefinition)?
                    .clone();
                if !identity_only {
                    self.ensure_version(&protocol, kind, &mut path_ticket, deadline)
                        .await?;
                }
                let cache_key = self
                    .response_cache_key(&protocol, route, &input, account)
                    .await?;
                if refresh_key
                    .as_ref()
                    .is_some_and(|key| cache_key.as_ref() != Some(key))
                {
                    return Err(AppError::ProtocolDefinition);
                }
                // A key the pre-admission lookup found empty is not read again: a concurrent
                // fill is caught by the fill-guard recheck (one already stale is fetched anew).
                if let Some(key) = cache_key
                    .as_ref()
                    .filter(|key| checked.as_ref() != Some(*key))
                {
                    if refresh_key.is_none() {
                        if let Some(cached) = self.read_cached_state(key, route, deadline).await {
                            if cached.stale {
                                self.spawn_refresh(
                                    key,
                                    route,
                                    &input,
                                    account.map(|a| a.name.clone()),
                                );
                            }
                            return Ok(cached.value.into());
                        }
                    } else if let Some(value) = self.read_cached(key, route, deadline).await {
                        return Ok(value.into());
                    }
                }
                let _fill = if let Some(key) = &cache_key {
                    let guard = self.response_cache.fill_guard(key).await;
                    if let Some(value) = self.read_cached(key, route, deadline).await {
                        return Ok(value.into());
                    }
                    Some(guard)
                } else {
                    None
                };
                // With session_lock an account call holds the account's lock and an anonymous
                // call one of `upstream.anonymous_max_inflight` slots.
                let (session, _slot) = tokio::time::timeout_at(deadline, async {
                    Ok::<_, AppError>(match account {
                        _ if !self.settings.session_lock => (None, None),
                        Some(a) => (Some(a.lock_session().await), None),
                        None => (
                            None,
                            Some(
                                self.anonymous_calls
                                    .acquire()
                                    .await
                                    .map_err(|_| AppError::Transport)?,
                            ),
                        ),
                    })
                })
                .await
                .map_err(|_| AppError::Timeout)??;
                if account.is_some_and(|a| !a.available()) {
                    return Err(AppError::AccountUnavailable);
                }

                if let Some(expected) = &refresh_key {
                    if self
                        .response_cache_key(&protocol, route, &input, account)
                        .await?
                        .as_ref()
                        != Some(expected)
                    {
                        return Err(AppError::ProtocolDefinition);
                    }
                }
                // Global identity with a session is answered without an upstream call.
                if !(identity_only && account.is_some_and(|a| a.auth().is_some())) {
                    self.admit_path(&mut path_ticket)?;
                }
                let auth = match (&session, account) {
                    (Some(session), _) => {
                        Some(self.session_auth(&protocol, session, deadline).await?)
                    }
                    // Without the lock only an account that needs no login can be used. The
                    // configuration does not allow any other then.
                    (None, Some(a)) => Some(a.auth().ok_or(AppError::AccountUnavailable)?),
                    (None, None) => None,
                };
                if identity_only {
                    let auth = auth.ok_or(AppError::AccountUnavailable)?;
                    return Ok(json!({ "playerId": auth.player_id }).into());
                }
                let caller = auth.as_ref().map_or(Caller::Anyone, Caller::Player);
                account_attempted = lease.is_some();
                if route == PLAYER_DATA && family.answers_whoami() {
                    // The identity check reports its own application code, so a version signal
                    // on it does not count against the account.
                    let Exchange { result, code, .. } = self
                        .execute_once(&protocol, WHOAMI, json!({}), caller, deadline)
                        .await;
                    if let Err(error) = result {
                        if let Some(lease) = &lease {
                            self.report(&lease.account, Some(&error), code.as_deref());
                        }
                        account_attempted = false;
                        return Err(error);
                    }
                }
                let answered = if kind == RpcKind::Authenticated {
                    // Authenticated reads are never replayed.
                    let mut answered = self
                        .execute_once(&protocol, route, input, caller, deadline)
                        .await;
                    let code = answered.code.as_deref();
                    if target_not_found(family, route, &answered.result, code) {
                        // The session worked; the looked-up player does not exist on this
                        // server (on Global including players of another region).
                        answered.result = Err(AppError::NotFound);
                        answered.code = None;
                    }
                    answered
                } else {
                    self.execute(&protocol, route, input, deadline).await
                };
                if account_attempted {
                    if let Some(lease) = &lease {
                        let error = answered.result.as_ref().err();
                        self.report(&lease.account, error, answered.code.as_deref());
                    }
                    account_attempted = false;
                }
                let mut value = answered.result?;
                if let Some(key) = cache_key {
                    // Account-relative ranking fields must never enter shared response storage.
                    strip_account_fields(route, &mut value);
                    let budget =
                        deadline.saturating_duration_since(tokio::time::Instant::now()) / 4;
                    let _ = tokio::time::timeout(
                        budget,
                        self.response_cache.put_route(route, key, &value),
                    )
                    .await;
                }
                Ok(Answer {
                    value,
                    announcement: answered.announcement,
                })
            })
            .await
            .unwrap_or(Err(AppError::Timeout));
            // Only the deadline leaves an attempt unreported.
            if account_attempted {
                if let (Some(lease), Err(error)) = (&lease, &result) {
                    self.report(&lease.account, Some(error), None);
                }
            }
            result
        }
        .await;
        // An open path refuses before dispatch: peer callers may fail over safely.
        if expected_protocol.is_some() && matches!(result, Err(AppError::UpstreamUnavailable)) {
            return Err(AppError::PeerAccountUnavailable);
        }
        if matches!(
            result,
            Err(AppError::Timeout | AppError::Transport | AppError::Protocol)
        ) {
            self.state.lock().await.unanswered(Utc::now());
        }
        result
    }
}
