//! The stored responses of public reads: under which key they are, what a call reads from them
//! before and after its admission, and what it stores.
use crate::{
    accounts::{Account, Accounts, Public},
    kind::RpcKind,
    metrics::{waiting, Lock},
    settings::GameSettings,
    state::{State, VersionNeed},
};
use serde_json::{json, Value};
use sirius_cache::{Cache, Cached};
use sirius_core::{digest::digest, error::AppError, rpc::strip_account_fields};
use sirius_protocol::ProtocolBundle;
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{Mutex, OwnedMutexGuard},
    time::{timeout, timeout_at, Instant},
};

pub(crate) struct Responses {
    settings: Arc<GameSettings>,
    state: Arc<Mutex<State>>,
    accounts: Arc<Accounts>,
    cache: Cache,
}
/// Outcome of the lookup that runs before admission.
pub(crate) enum Lookup {
    /// A fresh or in-window stale entry answers the call.
    Hit {
        value: Value,
        /// For a stale entry that the caller has to refresh.
        refresh: Option<Refresh>,
    },
    /// Nothing is retained under this key; the admitted call need not look it up again.
    Miss(String),
    /// The lookup did not apply or did not finish; the admitted call looks itself.
    Skipped,
}
/// A stale entry, and the name of the account whose scope keyed it.
pub(crate) struct Refresh {
    pub(crate) key: String,
    pub(crate) account: Option<String>,
}
/// The cache may take a quarter of the time that is left, so that a slow one costs no call.
fn share(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now()) / 4
}
impl Responses {
    pub(crate) fn new(
        settings: Arc<GameSettings>,
        state: Arc<Mutex<State>>,
        accounts: Arc<Accounts>,
    ) -> Result<Self, AppError> {
        Ok(Self {
            cache: Cache::new(settings.response_cache.clone(), settings.region)?,
            settings,
            state,
            accounts,
        })
    }
    /// Where the response of a call is stored, if it is at all. Credentials never enter a key as
    /// they are.
    pub(crate) async fn key(
        &self,
        protocol: &ProtocolBundle,
        route: &str,
        input: &Value,
        account: Option<&Account>,
    ) -> Result<Option<String>, AppError> {
        let Some(ttl) = self.cache.ttl(route) else {
            return Ok(None);
        };
        let state = self.state.lock().await;
        if state.maintenance() {
            return Ok(None);
        }
        let master = state.version().master().map(str::to_owned);
        drop(state);
        let generation = self.accounts.generation()?;
        // Global scopes never include the rotating game credential (see Account::cache_scope).
        let account_scope = account.map(Account::cache_scope).transpose()?;
        let account_scope = account_scope.map(|scope| digest(&scope));
        let scope = json!({"schema":2,"stale_ms":self.cache.stale_window(),"region":self.settings.region,"environment":self.settings.environment,
            "endpoint":self.settings.endpoint,"platform":self.settings.platform,"client":self.settings.client_version,
            "protocol":protocol.status.sha256,"protocol_generation":protocol.status.generation,
            "account":account_scope,"account_generation":generation,"master":master,"route":route,"input":input,"ttl_ms":ttl});
        let bytes = serde_json::to_vec(&scope).map_err(|_| AppError::Protocol)?;
        Ok(Some(digest(&bytes)))
    }

    /// Lookup before admission, the protocol barrier and account leasing. The key is the one the
    /// admitted call would use with the account it would lease now, so a hit never counts as an
    /// active call or reports account health. Calls that need a version first, during known
    /// maintenance or with a mismatched peer schema skip it and take the admitted path, which
    /// answers them as before. With every account cooling or disabled, an entry retained for any
    /// pool account may answer inside the stale window, never refreshed.
    ///
    /// Keys embed the protocol and account generations, so a bundle taken during a reload only
    /// yields a key no writer produced.
    pub(crate) async fn before_admission(
        &self,
        protocol: &ProtocolBundle,
        route: &str,
        input: &Value,
        expected_protocol: Option<&str>,
        deadline: Instant,
    ) -> Lookup {
        let mismatched = expected_protocol.is_some_and(|sha256| protocol.status.sha256 != sha256);
        if self.cache.ttl(route).is_none() || mismatched {
            return Lookup::Skipped;
        }
        let lookup = async {
            let kind = RpcKind::of(route);
            let need = self.state.lock().await.version().need(kind, Instant::now());
            // An age-only refresh keeps the current key, as for callers that do not wait for it.
            if !matches!(
                need,
                VersionNeed::Fresh | VersionNeed::Refresh { wait: false }
            ) {
                return None;
            }
            let account = match kind {
                RpcKind::Authenticated => match self.accounts.public().ok()? {
                    Public::Account(account) => Some(account),
                    Public::Suspended(all) => {
                        let all = all.iter().map(|account| &**account);
                        return self.of_any(protocol, route, input, all, deadline).await;
                    }
                },
                _ => None,
            };
            let key = self.key(protocol, route, input, account.as_deref());
            let key = key.await.ok()??;
            let read = self.cache.get_with_state(route, &key);
            let Some(mut cached) = timeout(share(deadline), read).await.ok()? else {
                return Some(Lookup::Miss(key));
            };
            strip_account_fields(route, &mut cached.value);
            let account = account.map(|account| account.name.clone());
            Some(Lookup::Hit {
                value: cached.value,
                refresh: cached.stale.then_some(Refresh { key, account }),
            })
        };
        let lookup = timeout_at(deadline, lookup).await;
        lookup.ok().flatten().unwrap_or(Lookup::Skipped)
    }
    /// The first entry still retained for the same public query under the scope of any of
    /// `accounts`, which all cannot be used now; only inside a configured stale window. Such a hit
    /// neither refreshes nor re-enables an account.
    async fn of_any(
        &self,
        protocol: &ProtocolBundle,
        route: &str,
        input: &Value,
        accounts: impl Iterator<Item = &Account>,
        deadline: Instant,
    ) -> Option<Lookup> {
        if self.cache.stale_window() == 0 {
            return None;
        }
        let mut keys = Vec::new();
        for account in accounts {
            let key = self.key(protocol, route, input, Some(account));
            keys.push(key.await.ok()??);
        }
        let read = self.cache.get_any_with_state(route, &keys);
        let mut cached = timeout(share(deadline), read).await.ok()??;
        strip_account_fields(route, &mut cached.value);
        Some(Lookup::Hit {
            value: cached.value,
            refresh: None,
        })
    }

    /// An entry that is not stale.
    pub(crate) async fn fresh(&self, key: &str, route: &str, deadline: Instant) -> Option<Value> {
        let read = self.cache.get(route, key);
        let mut value = timeout(share(deadline), read).await.ok()??;
        strip_account_fields(route, &mut value);
        Some(value)
    }
    /// An entry that may be stale.
    pub(crate) async fn retained(
        &self,
        key: &str,
        route: &str,
        deadline: Instant,
    ) -> Option<Cached> {
        let read = self.cache.get_with_state(route, key);
        let mut cached = timeout(share(deadline), read).await.ok()??;
        strip_account_fields(route, &mut cached.value);
        Some(cached)
    }
    /// Held by the one call that fetches the response of `key`.
    pub(crate) async fn filling(&self, key: &str) -> OwnedMutexGuard<()> {
        let filling = self.cache.fill_guard(key);
        waiting(self.settings.region, Lock::CacheFill, filling).await
    }
    /// Held by the one background refresh of `key`. None while there is one.
    pub(crate) fn refreshing(&self, key: &str) -> Option<OwnedMutexGuard<()>> {
        self.cache.try_refresh_guard(key)
    }
    /// The value must not have account-relative ranking fields any more.
    pub(crate) async fn store(&self, key: String, route: &str, value: &Value, deadline: Instant) {
        let write = self.cache.put_route(route, key, value);
        let _ = timeout(share(deadline), write).await;
    }
}
