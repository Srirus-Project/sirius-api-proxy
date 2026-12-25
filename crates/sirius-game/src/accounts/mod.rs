//! Region-local account scheduling. Credentials never implement Debug or Serialize.
//!
//! JP accounts hold a static player ID and credential. Global (HK/EN/KR) accounts hold an SDK
//! identity file and obtain their game credential lazily with `PlayerLogin`, under the account's
//! session lock (see [`crate::login`]). Identity values and sessions are never logged and never
//! appear in status, errors or cache keys.
mod account;
mod credentials;
mod global;
mod health;
mod logins;
mod pool;

pub(crate) use account::{Account, Lease, SessionGuard};
pub(crate) use global::GlobalAccount;
pub(crate) use logins::Session;
pub(crate) use pool::Pool;

use crate::{
    settings::{GameSettings, PoolPolicy},
    verdict::AccountState,
};
use serde_json::{json, Value};
use sirius_core::error::AppError;
use sirius_global_sdk::{OriginPolicy, SdkSessions};
use std::sync::{Arc, Mutex, MutexGuard};

/// What the accounts are loaded from, at the start and with every reload.
#[derive(Clone)]
struct Source {
    settings: Arc<GameSettings>,
    /// Global SDK sessions, shared by every region of the deployment.
    sdk_sessions: Arc<SdkSessions>,
    /// SDK origins that are accepted.
    origins: OriginPolicy,
}
impl Source {
    fn load(&self, generation: u64) -> Result<Pool, AppError> {
        Pool::load_with(&self.settings, generation, &self.sdk_sessions, self.origins)
    }
}
/// The accounts of a region. A reload replaces all of them at once. Nobody can use them when their
/// lock is broken.
pub(crate) struct Accounts {
    source: Source,
    pool: Mutex<Pool>,
}
/// Whose answer a public call may share.
pub(crate) enum Public {
    /// The account that the call would lease now.
    Account(Arc<Account>),
    /// None can be used now. All of them, in the order of their turns.
    Suspended(Vec<Arc<Account>>),
}
impl Accounts {
    pub(crate) fn load(
        settings: Arc<GameSettings>,
        sdk_sessions: Arc<SdkSessions>,
        origins: OriginPolicy,
    ) -> Result<Self, AppError> {
        let source = Source {
            settings,
            sdk_sessions,
            origins,
        };
        Ok(Self {
            pool: Mutex::new(source.load(1)?),
            source,
        })
    }
    fn pool(&self) -> Result<MutexGuard<'_, Pool>, AppError> {
        self.pool.lock().map_err(|_| AppError::AccountUnavailable)
    }
    /// Takes the named account, the one of private reads or the next one for a public read.
    pub(crate) fn select(&self, name: Option<&str>, private: bool) -> Result<Lease, AppError> {
        self.pool()?.select(name, private)
    }
    pub(crate) fn public(&self) -> Result<Public, AppError> {
        let pool = self.pool()?;
        let next = pool.peek_public().map(Public::Account);
        Ok(next.unwrap_or_else(|| Public::Suspended(pool.rotation())))
    }
    pub(crate) fn find(&self, name: &str) -> Result<Option<Arc<Account>>, AppError> {
        Ok(self.pool()?.find(name))
    }
    pub(crate) fn all(&self) -> Result<Vec<Arc<Account>>, AppError> {
        Ok(self.pool()?.all())
    }
    pub(crate) fn generation(&self) -> Result<u64, AppError> {
        Ok(self.pool()?.generation())
    }
    /// What each account can do now.
    pub(crate) fn states(&self) -> Result<Vec<AccountState>, AppError> {
        Ok(self.pool()?.states())
    }
    pub(crate) fn status(&self) -> Result<Value, AppError> {
        let pool = self.pool()?;
        Ok(json!({"generation": pool.generation(), "accounts": pool.status()}))
    }
    /// See [`Account::revoke_path_failures`].
    pub(crate) fn revoke_path_failures(&self, streak: u64, policy: &PoolPolicy) {
        if let Ok(pool) = self.pool() {
            pool.revoke_path_failures(streak, policy);
        }
    }
    /// What the configuration and the credentials give now.
    pub(crate) async fn load_again(&self) -> Result<Pool, AppError> {
        let next = self.generation()?.checked_add(1);
        let next = next.ok_or(AppError::AccountUnavailable)?;
        let source = self.source.clone();
        // The log of the other thread names the request as well.
        let context = tracing::Span::current();
        let load = move || context.in_scope(|| source.load(next));
        let loading = tokio::task::spawn_blocking(load).await;
        loading.map_err(|_| AppError::AccountUnavailable)?
    }
    /// See [`Pool::inherit`].
    pub(crate) fn replace(&self, next: Pool) -> Result<(), AppError> {
        let mut pool = self.pool()?;
        next.inherit(&pool);
        *pool = next;
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn cool_down_for_test(&self, duration: std::time::Duration) {
        self.pool().unwrap().cool_down_all_for_test(duration);
    }
}
