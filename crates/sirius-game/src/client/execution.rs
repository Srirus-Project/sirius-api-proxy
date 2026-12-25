//! One logical call from its admission to its answer: the version, the stored response, the session
//! and the RPC, all within one deadline.
use super::{calls::Call, GameClient};
use crate::{
    accounts::{Account, Lease, SessionGuard},
    kind::RpcKind,
    metrics::{waiting, Lock},
    path::Paths,
    player::Auth,
    responses::{Lookup, Refresh},
    rpc::{Answer, Caller},
};
use chrono::Utc;
use serde_json::{json, Value};
use sirius_core::{
    error::AppError,
    rpc::{strip_account_fields, PLAYER_DATA, WHOAMI},
};
use sirius_protocol::ProtocolBundle;
use std::sync::Arc;
use tokio::{
    sync::SemaphorePermit,
    time::{timeout_at, Instant},
};

/// A call on its way. [`Self::answer`] has the order of the steps.
pub(super) struct Execution<'a> {
    pub(super) client: &'a Arc<GameClient>,
    pub(super) call: Call<'a>,
    pub(super) kind: RpcKind,
    /// The call only asks who the account is, and the login has the answer.
    pub(super) identity_only: bool,
    pub(super) deadline: Instant,
    /// The key under which nothing was found before the admission.
    pub(super) missed: Option<String>,
}
/// What keeps the other calls of the account, or all but some anonymous calls, out.
struct Turn<'a> {
    session: Option<SessionGuard<'a>>,
    _slot: Option<SemaphorePermit<'a>>,
}
/// Reports to the account how its call ended: once, and only if something was sent for it.
struct Charge<'a> {
    paths: &'a Paths,
    account: Option<&'a Account>,
    due: bool,
}
impl Charge<'_> {
    fn begin(&mut self) {
        self.due = self.account.is_some();
    }
    fn settle(&mut self, error: Option<&AppError>, code: Option<&str>) {
        if let Some(account) = self.account.filter(|_| std::mem::take(&mut self.due)) {
            self.paths.report(account, error, code);
        }
    }
}
impl<'a> Execution<'a> {
    /// The stored response that answers the call before its admission.
    pub(super) async fn look_up(&mut self) -> Option<Value> {
        if self.identity_only {
            return None;
        }
        let Call { route, input, .. } = &self.call;
        let protocol = self.client.protocol.active().ok()?;
        let expected = self.call.expected_protocol;
        let responses = &self.client.responses;
        let looking = responses.before_admission(&protocol, route, input, expected, self.deadline);
        match looking.await {
            Lookup::Hit { value, refresh } => {
                if let Some(stale) = refresh {
                    self.client.spawn_refresh(stale, route, input);
                }
                Some(value)
            }
            Lookup::Miss(key) => {
                self.missed = Some(key);
                None
            }
            Lookup::Skipped => None,
        }
    }
    /// Identical public reads share one execution, before admission, the protocol barrier and
    /// account selection, so a joined caller holds none of them. Named-account and cache-refresh
    /// calls always run on their own.
    pub(super) async fn join(self) -> Result<Answer, AppError> {
        let client = self.client;
        let Call { route, input, .. } = &self.call;
        let protocol = client.protocol.status()?;
        let expected = self.call.expected_protocol;
        let key = client.flights.key(&protocol, route, input, expected)?;
        let (route, deadline) = (*route, self.deadline);
        let shared = || async move {
            let mut answer = self.run().await?;
            // A shared outcome never carries account-relative ranking fields.
            strip_account_fields(route, &mut answer.value);
            Ok(answer)
        };
        client.flights.run(key, deadline, shared).await
    }
    pub(super) async fn run(self) -> Result<Answer, AppError> {
        let result = self.admitted().await;
        if let Err(AppError::Timeout | AppError::Transport | AppError::Protocol) = result {
            self.client.state.lock().await.unanswered(Utc::now());
        }
        match result {
            // An open path refuses before dispatch: peer callers may fail over safely.
            Err(AppError::UpstreamUnavailable) if self.call.expected_protocol.is_some() => {
                Err(AppError::PeerAccountUnavailable)
            }
            result => result,
        }
    }
    /// With a permit, the bundle that the caller requires and an account, if the call needs one.
    async fn admitted(&self) -> Result<Answer, AppError> {
        let client = self.client;
        let _admitted = client.admission.admit(self.deadline).await?;
        if let Some(expected) = self.call.expected_protocol {
            if client
                .protocol
                .status()
                .map_or(true, |s| s.sha256 != expected)
            {
                return Err(AppError::PeerIdentityMismatch);
            }
        }
        let lease = self.lease()?;
        let account = lease.as_ref().map(|lease| &*lease.account);
        let mut charge = Charge {
            paths: &client.paths,
            account,
            due: false,
        };
        let answering = self.answer(account, &mut charge);
        let result = timeout_at(self.deadline, answering).await;
        let result = result.unwrap_or(Err(AppError::Timeout));
        // Only the deadline leaves an attempt unreported.
        if let Err(error) = &result {
            charge.settle(Some(error), None);
        }
        result
    }
    fn lease(&self) -> Result<Option<Lease>, AppError> {
        if self.kind != RpcKind::Authenticated {
            return Ok(None);
        }
        let private = matches!(self.call.route, WHOAMI | PLAYER_DATA);
        let lease = self.client.accounts.select(self.call.account, private);
        lease.map(Some).map_err(|error| {
            if self.call.expected_protocol.is_some() {
                AppError::PeerAccountUnavailable
            } else {
                error
            }
        })
    }
    /// The steps of an admitted call. Dropped at the deadline.
    async fn answer(
        &self,
        account: Option<&Account>,
        charge: &mut Charge<'_>,
    ) -> Result<Answer, AppError> {
        let client = self.client;
        // Taken right before the first upstream contact; cache hits never need it.
        let mut path = client.paths.admission();
        let protocol = client.protocol.active()?;
        if !self.identity_only {
            let ask = |until| client.rpc.version(&protocol, until);
            client
                .versions
                .ensure(self.kind, &mut path, self.deadline, ask)
                .await?;
        }
        let key = self.key(&protocol, account).await?;
        if let Some(value) = self.stored(key.as_deref(), account).await {
            return Ok(value.into());
        }
        let _filling = match &key {
            None => None,
            Some(key) => {
                let guard = client.responses.filling(key).await;
                let fresh = client.responses.fresh(key, self.call.route, self.deadline);
                if let Some(value) = fresh.await {
                    return Ok(value.into());
                }
                Some(guard)
            }
        };
        let turn = self.turn(account).await?;
        if account.is_some_and(|a| !a.available()) {
            return Err(AppError::AccountUnavailable);
        }
        if self.call.refreshes.is_some() {
            self.key(&protocol, account).await?;
        }
        // Global identity with a session is answered without an upstream call.
        if !(self.identity_only && account.is_some_and(|a| a.auth().is_some())) {
            path.require()?;
        }
        let auth = self.auth(&protocol, account, &turn).await?;
        if self.identity_only {
            let auth = auth.ok_or(AppError::AccountUnavailable)?;
            return Ok(json!({ "playerId": auth.player_id }).into());
        }
        let mut answer = self.send(&protocol, auth.as_ref(), charge).await?;
        if let Some(key) = key {
            // Account-relative ranking fields must never enter shared response storage.
            strip_account_fields(self.call.route, &mut answer.value);
            let storing =
                client
                    .responses
                    .store(key, self.call.route, &answer.value, self.deadline);
            storing.await;
        }
        Ok(answer)
    }
    /// Where the response is stored. A refresh fails when that has changed since the stale entry was
    /// found.
    async fn key(
        &self,
        protocol: &ProtocolBundle,
        account: Option<&Account>,
    ) -> Result<Option<String>, AppError> {
        let Call { route, input, .. } = &self.call;
        let key = self.client.responses.key(protocol, route, input, account);
        let key = key.await?;
        if self.call.refreshes.is_some() && self.call.refreshes != key {
            return Err(AppError::ProtocolDefinition);
        }
        Ok(key)
    }
    async fn stored(&self, key: Option<&str>, account: Option<&Account>) -> Option<Value> {
        // A key the pre-admission lookup found empty is not read again: a concurrent fill is
        // caught by the fill-guard recheck (one already stale is fetched anew).
        let key = key.filter(|key| self.missed.as_deref() != Some(key))?;
        let Call { route, input, .. } = &self.call;
        let responses = &self.client.responses;
        if self.call.refreshes.is_some() {
            return responses.fresh(key, route, self.deadline).await;
        }
        let cached = responses.retained(key, route, self.deadline).await?;
        if cached.stale {
            let stale = Refresh {
                key: key.to_owned(),
                account: account.map(|account| account.name.clone()),
            };
            self.client.spawn_refresh(stale, route, input);
        }
        Some(cached.value)
    }
    /// With session_lock an account call holds the account's lock and an anonymous call one of
    /// `upstream.anonymous_max_inflight` slots.
    async fn turn<'s>(&'s self, account: Option<&'s Account>) -> Result<Turn<'s>, AppError> {
        let settings = &self.client.settings;
        if !settings.session_lock {
            return Ok(Turn {
                session: None,
                _slot: None,
            });
        }
        let turn = async {
            Ok(match account {
                Some(account) => {
                    let session = waiting(settings.region, Lock::Account, account.lock_session());
                    Turn {
                        session: Some(session.await),
                        _slot: None,
                    }
                }
                None => Turn {
                    session: None,
                    _slot: Some(self.client.admission.anonymous_slot().await?),
                },
            })
        };
        let turn = timeout_at(self.deadline, turn).await;
        turn.map_err(|_| AppError::Timeout)?
    }
    /// The player to call as. Without the session lock only an account that needs no login can be
    /// used; the configuration does not allow any other then.
    async fn auth(
        &self,
        protocol: &ProtocolBundle,
        account: Option<&Account>,
        turn: &Turn<'_>,
    ) -> Result<Option<Auth>, AppError> {
        let Some(account) = account else {
            return Ok(None);
        };
        if let Some(auth) = account.auth() {
            return Ok(Some(auth));
        }
        let (Some(logins), Some(session)) = (&self.client.logins, &turn.session) else {
            return Err(AppError::AccountUnavailable);
        };
        let auth = logins.log_in(protocol, session, self.deadline).await?;
        Ok(Some(auth))
    }
    async fn send(
        &self,
        protocol: &ProtocolBundle,
        auth: Option<&Auth>,
        charge: &mut Charge<'_>,
    ) -> Result<Answer, AppError> {
        let rpc = &self.client.rpc;
        let Call { route, input, .. } = &self.call;
        let Some(auth) = auth else {
            let answered = rpc.execute(protocol, route, input.clone(), self.deadline);
            return answered.await.result;
        };
        let caller = Caller::Player(auth);
        charge.begin();
        let family = self.client.settings.region.family();
        if *route == PLAYER_DATA && family.answers_whoami() {
            // The identity check reports its own application code, so a version signal on it does
            // not count against the account.
            let identity = rpc.execute_once(protocol, WHOAMI, json!({}), caller, self.deadline);
            let identity = identity.await;
            if let Err(error) = identity.result {
                charge.settle(Some(&error), identity.code.as_deref());
                return Err(error);
            }
        }
        // Authenticated reads are never replayed.
        let answered = rpc.execute_once(protocol, route, input.clone(), caller, self.deadline);
        let answered = answered.await;
        let error = answered.result.as_ref().err();
        charge.settle(error, answered.code.as_deref());
        answered.result
    }
}
