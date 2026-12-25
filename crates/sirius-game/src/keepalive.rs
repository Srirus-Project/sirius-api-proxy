//! Background SDK keepalive for Global identities (see `Worker::check`).
//!
//! The SDK `access_key` lapses 30 days after the identity's last `cache.login`, and a region
//! whose game session stays up never sends one. Every check interval this worker revalidates
//! the identities whose last successful `cache.login` is `global_login.sdk_keepalive_seconds`
//! old. The first check runs one interval after startup, so startup still sends nothing.
use crate::{accounts::Accounts, client::GameClient, login::Logins};
use std::{sync::Arc, time::Duration};

/// Time between two keepalive checks.
const CHECK_INTERVAL: Duration = Duration::from_secs(3_600);

pub struct Worker {
    logins: Arc<Logins>,
    accounts: Arc<Accounts>,
    interval: Duration,
}
impl Worker {
    /// A worker for a region with Global accounts, or None when the region has none.
    pub fn for_client(client: Arc<GameClient>) -> Option<Self> {
        let (logins, accounts) = client.logins()?;
        Some(Self {
            logins,
            accounts,
            interval: CHECK_INTERVAL,
        })
    }
    pub async fn run(self, mut shutdown: tokio::sync::watch::Receiver<bool>) {
        loop {
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                _ = tokio::time::sleep(self.interval) => {},
            }
            if *shutdown.borrow() {
                break;
            }
            tokio::select! {
                biased;
                _ = shutdown.changed() => break,
                _ = self.check() => {},
            }
        }
    }
    /// One `cache.login` of every Global identity of this region whose last successful
    /// `cache.login` is at least `global_login.sdk_keepalive_seconds` old. The game session is
    /// kept. Regions sharing the identity serialize on its revalidation lock and re-check after
    /// acquiring it, so one identity is revalidated once. Refused identities, identities never
    /// revalidated here, an open SDK path and the login interval or daily cap all skip it until a
    /// later check. Returns the identities revalidated.
    pub(crate) async fn check(&self) -> usize {
        let Ok(accounts) = self.accounts.all() else {
            return 0;
        };
        let mut revalidated = 0;
        for account in accounts {
            if self.logins.revalidate_when_due(&account).await {
                revalidated += 1;
                tracing::info!(
                    account = %account.name,
                    region = self.logins.region().name(),
                    "Global SDK keepalive cache.login succeeded"
                );
            }
        }
        revalidated
    }
}
