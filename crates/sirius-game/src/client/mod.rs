//! The client of one region, for the other crates. It puts the parts of a region together and runs
//! the calls; nothing beneath it knows this module.
//!
//! Locks that are held while something is awaited are taken in this order, and a caller skips those
//! it does not need:
//!
//! 1. The turn of a reload (`Reloads`).
//! 2. A permit and then the barrier of `Admission`, which calls share. The activation of a reload has
//!    the barrier for itself and needs no permit.
//! 3. The turn of the Version call that a call needs first (`Versions`). It is released before the
//!    next.
//! 4. The fill guard of the stored response (`Responses`).
//! 5. The session lock of the account (`SessionGuard`), or an anonymous slot of `Admission`.
//! 6. The revalidation lock of the SDK session and then the lock file of its state directory
//!    (`RevalidationGuard`). The SDK keepalive takes only these.
//!
//! The build of a Global snapshot stands alone, no call takes its lock. The state, the active bundle
//! and the locks inside of accounts and paths are held for a moment only, never while a request is
//! awaited.
mod announced;
mod calls;
mod execution;
mod queries;
mod status;
#[cfg(any(test, feature = "test-support"))]
mod test_hooks;
mod verify;

pub use announced::AnnouncedMaster;
pub use status::Health;

use crate::{
    accounts::Accounts,
    admission::Admission,
    cdn::CdnCredentials,
    flights::Flights,
    login::{sdk_client, Logins},
    path::Paths,
    protocol::Protocol,
    reload::Reloads,
    responses::Responses,
    rpc::Rpc,
    settings::GameSettings,
    snapshot::Snapshots,
    state::State,
    transport::http_client,
    version::Versions,
};
use chrono::Utc;
use serde_json::{json, Value};
use sirius_core::{error::AppError, rpc::VERSION};
use sirius_global_sdk::{OriginPolicy, SdkSessions};
use sirius_internal::snapshot::ResourceSnapshot;
use sirius_protocol::ProtocolStatus;
use std::{sync::Arc, time::Duration};
use tokio::sync::Mutex;

pub struct GameClient {
    settings: Arc<GameSettings>,
    /// From the entry of a call to its answer.
    timeout: Duration,
    protocol: Arc<Protocol>,
    state: Arc<Mutex<State>>,
    cdn_credentials: CdnCredentials,
    accounts: Arc<Accounts>,
    paths: Arc<Paths>,
    versions: Arc<Versions>,
    snapshots: Arc<Snapshots>,
    rpc: Arc<Rpc>,
    /// Present when an account uses `global_identity_file`.
    logins: Option<Arc<Logins>>,
    admission: Arc<Admission>,
    flights: Flights,
    responses: Responses,
    reloads: Reloads,
}
impl GameClient {
    pub fn new(settings: GameSettings) -> Result<Arc<Self>, AppError> {
        settings.validate(OriginPolicy::Official)?;
        Self::build(settings, false, OriginPolicy::Official, None)
    }
    /// A region of a deployment whose regions share `sdk_sessions`.
    pub fn with_sdk_sessions(
        settings: GameSettings,
        sdk_sessions: Arc<SdkSessions>,
    ) -> Result<Arc<Self>, AppError> {
        settings.validate(OriginPolicy::Official)?;
        Self::build(settings, false, OriginPolicy::Official, Some(sdk_sessions))
    }
    /// Only the constructors of tests pass `plain_http` and other `origins` than the official ones.
    fn build(
        settings: GameSettings,
        plain_http: bool,
        origins: OriginPolicy,
        sdk_sessions: Option<Arc<SdkSessions>>,
    ) -> Result<Arc<Self>, AppError> {
        let settings = Arc::new(settings);
        let region = settings.region;
        let protocol = Arc::new(Protocol::load(&settings)?);
        let http = http_client(&settings.upstream, plain_http)?;
        let sdk_sessions = match sdk_sessions {
            Some(sessions) => sessions,
            None => {
                let login = settings.global_login.as_ref();
                SdkSessions::open(login.and_then(|login| login.state_directory.as_deref()))?
            }
        };
        let accounts = Accounts::load(settings.clone(), sdk_sessions, origins)?;
        let accounts = Arc::new(accounts);
        let sdk = sdk_client(&settings, origins)?;
        let policy = settings.account_pool.clone();
        let paths = Paths::new(region, policy, accounts.clone(), sdk.is_some());
        let paths = Arc::new(paths);
        let cdn_credentials = CdnCredentials::load(&settings);
        let state = Arc::new(Mutex::new(State::new(
            region.family(),
            Duration::from_secs(settings.upstream.version_max_age_seconds),
            cdn_credentials.clone(),
            &settings.default_cdn_root,
        )));
        let versions = Arc::new(Versions::new(settings.clone(), state.clone()));
        let snapshots = Snapshots::new(settings.clone(), state.clone(), protocol.clone())?;
        let snapshots = Arc::new(snapshots);
        let rpc = Arc::new(Rpc::new(
            settings.clone(),
            http,
            state.clone(),
            paths.clone(),
            versions.clone(),
            snapshots.clone(),
        ));
        let logins = sdk.map(|sdk| {
            let (settings, state) = (settings.clone(), state.clone());
            Arc::new(Logins::new(
                settings,
                sdk,
                state,
                paths.clone(),
                rpc.clone(),
            ))
        });
        let responses = Responses::new(settings.clone(), state.clone(), accounts.clone())?;
        let admission = Arc::new(Admission::new(region, &settings.upstream));
        let reloads = Reloads::new(
            admission.clone(),
            protocol.clone(),
            state.clone(),
            accounts.clone(),
            paths.clone(),
        );
        paths.begin_metrics();
        Ok(Arc::new(Self {
            timeout: Duration::from_millis(settings.upstream.timeout_ms),
            flights: Flights::new(settings.clone()),
            settings,
            protocol,
            state,
            cdn_credentials,
            accounts,
            paths,
            versions,
            snapshots,
            rpc,
            logins,
            admission,
            responses,
            reloads,
        }))
    }
    /// For the keepalive of the SDK sessions. None without a Global account.
    pub(crate) fn logins(&self) -> Option<(Arc<Logins>, Arc<Accounts>)> {
        let logins = self.logins.as_ref()?;
        Some((logins.clone(), self.accounts.clone()))
    }

    pub async fn reload_protocol(&self) -> Result<ProtocolStatus, AppError> {
        self.reloads.protocol().await
    }
    pub async fn reload_accounts(&self) -> Result<Value, AppError> {
        self.reloads.accounts().await
    }
    /// Asks the game for its version and returns the resource snapshot that belongs to it.
    pub async fn refresh_resource_snapshot(self: &Arc<Self>) -> Result<ResourceSnapshot, AppError> {
        let started = Utc::now();
        self.call(VERSION, json!({})).await?;
        self.snapshots.refreshed(started).await
    }
    /// The last resource snapshot and whether it is stale.
    pub async fn snapshot(&self) -> Result<Value, AppError> {
        self.snapshots.current().await
    }
}
