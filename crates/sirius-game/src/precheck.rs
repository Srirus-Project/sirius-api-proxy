//! The response cache in front of admission, and what a call reads from it later.
use crate::{accounts::Account, client::GameClient, kind::RpcKind, version::VersionNeed};
use serde_json::Value;
use sirius_cache::Cached;
use sirius_core::rpc::strip_account_fields;
use sirius_protocol::ProtocolBundle;
use std::sync::Arc;
use tracing::Instrument;

/// Outcome of the response-cache lookup that runs before admission.
pub(crate) enum Precheck {
    /// A fresh or in-window stale entry answers the call.
    Hit(Value),
    /// Nothing is retained under this key; the admitted call need not look it up again.
    Miss(String),
    /// The lookup did not apply or did not finish; the admitted call looks itself.
    Skipped,
}
impl GameClient {
    /// Response-cache lookup before admission, the protocol barrier and account leasing. The key
    /// is the one the admitted call would use with the account `select` would lease now, so a
    /// hit never counts as an active call or reports account health. Calls that need a version
    /// first, during known maintenance or with a mismatched peer schema skip it and take the
    /// admitted path, which answers them as before. With every account cooling or disabled, an
    /// entry retained for any pool account may answer inside the stale window, never refreshed.
    pub(crate) async fn cached_before_admission(
        self: &Arc<Self>,
        route: &str,
        input: &Value,
        expected_protocol: Option<&str>,
        deadline: tokio::time::Instant,
    ) -> Precheck {
        if self.response_cache.ttl(route).is_none() {
            return Precheck::Skipped;
        }
        let lookup = async {
            // No protocol barrier: keys embed the protocol and account generations, so a snapshot
            // taken during a reload only yields a key no writer produced.
            let Ok(protocol) = self.protocol.read().map(|p| p.clone()) else {
                return Precheck::Skipped;
            };
            if expected_protocol.is_some_and(|expected| protocol.status.sha256 != expected) {
                return Precheck::Skipped;
            }
            let kind = RpcKind::of(route);
            // An age-only refresh keeps the current key, as for callers that do not wait for it.
            if !matches!(
                self.version_need(kind).await,
                VersionNeed::Fresh | VersionNeed::Refresh { wait: false }
            ) {
                return Precheck::Skipped;
            }
            let (account, quarantined) = if kind == RpcKind::Authenticated {
                let Ok(pool) = self.accounts.lock() else {
                    return Precheck::Skipped;
                };
                match pool.peek_public() {
                    Some(account) => (Some(account), None),
                    None => (None, Some(pool.rotation())),
                }
            } else {
                (None, None)
            };
            if let Some(rotation) = quarantined {
                return self
                    .retained_while_quarantined(&protocol, route, input, &rotation, deadline)
                    .await;
            }
            let Ok(Some(key)) = self
                .response_cache_key(&protocol, route, input, account.as_deref())
                .await
            else {
                return Precheck::Skipped;
            };
            let budget = deadline.saturating_duration_since(tokio::time::Instant::now()) / 4;
            match tokio::time::timeout(budget, self.response_cache.get_with_state(route, &key))
                .await
            {
                Err(_) => Precheck::Skipped,
                Ok(None) => Precheck::Miss(key),
                Ok(Some(mut cached)) => {
                    if cached.stale {
                        self.spawn_refresh(&key, route, input, account.map(|a| a.name.clone()));
                    }
                    strip_account_fields(route, &mut cached.value);
                    Precheck::Hit(cached.value)
                }
            }
        };
        tokio::time::timeout_at(deadline, lookup)
            .await
            .unwrap_or(Precheck::Skipped)
    }
    /// With no account available, the first entry still retained for the same public query
    /// under any pool account's scope, in rotation order; only inside a configured stale window.
    /// Such a hit neither refreshes nor re-enables an account.
    async fn retained_while_quarantined(
        &self,
        protocol: &ProtocolBundle,
        route: &str,
        input: &Value,
        rotation: &[Arc<Account>],
        deadline: tokio::time::Instant,
    ) -> Precheck {
        if self.response_cache.stale_window() == 0 {
            return Precheck::Skipped;
        }
        let mut keys = Vec::with_capacity(rotation.len());
        for account in rotation {
            let Ok(Some(key)) = self
                .response_cache_key(protocol, route, input, Some(account))
                .await
            else {
                return Precheck::Skipped;
            };
            keys.push(key);
        }
        let budget = deadline.saturating_duration_since(tokio::time::Instant::now()) / 4;
        match tokio::time::timeout(budget, self.response_cache.get_any_with_state(route, &keys))
            .await
        {
            Ok(Some(mut cached)) => {
                strip_account_fields(route, &mut cached.value);
                Precheck::Hit(cached.value)
            }
            _ => Precheck::Skipped,
        }
    }
    /// Refreshes a stale entry in the background, at most once per key at a time, pinned to the
    /// account whose scope keyed it. The refresh is an ordinary admitted call.
    pub(crate) fn spawn_refresh(
        self: &Arc<Self>,
        key: &str,
        route: &str,
        input: &Value,
        account_name: Option<String>,
    ) {
        let Some(guard) = self.response_cache.try_refresh_guard(key) else {
            return;
        };
        let client = self.clone();
        let key = key.to_owned();
        let route = route.to_owned();
        let input = input.clone();
        let refresh = async move {
            let _guard = guard;
            let _ = client
                .call_selected(&route, input, account_name.as_deref(), Some(key), None)
                .await;
        };
        // The log names the request that found the stale entry.
        tokio::spawn(refresh.in_current_span());
    }
    pub(crate) async fn read_cached(
        &self,
        key: &str,
        route: &str,
        deadline: tokio::time::Instant,
    ) -> Option<Value> {
        let budget = deadline.saturating_duration_since(tokio::time::Instant::now()) / 4;
        let mut value = tokio::time::timeout(budget, self.response_cache.get(route, key))
            .await
            .ok()??;
        strip_account_fields(route, &mut value);
        Some(value)
    }
    pub(crate) async fn read_cached_state(
        &self,
        key: &str,
        route: &str,
        deadline: tokio::time::Instant,
    ) -> Option<Cached> {
        let budget = deadline.saturating_duration_since(tokio::time::Instant::now()) / 4;
        let mut cached =
            tokio::time::timeout(budget, self.response_cache.get_with_state(route, key))
                .await
                .ok()??;
        strip_account_fields(route, &mut cached.value);
        Some(cached)
    }
}
