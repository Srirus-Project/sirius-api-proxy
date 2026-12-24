//! The client of one region: what it holds and how it is built. The other modules add what it does.
//!
//! They share the fields below. Locks that are held while something is awaited are taken in this
//! order, and a caller skips those it does not need:
//!
//! 1. `reload_lock`, only by reloads.
//! 2. A permit of `inflight` and then `protocol_calls`, which calls share. The activation of a
//!    reload has `protocol_calls` for itself and needs no permit.
//! 3. `bootstrap_lock` for the Version call that a call needs first. It is released before the
//!    next.
//! 4. The fill guard of the response cache.
//! 5. The session lock of the account (`SessionGuard`), or a permit of `anonymous_calls`.
//! 6. The revalidation lock of the SDK session and then the lock file of its state directory
//!    (`RevalidationGuard`). The SDK keepalive takes only these.
//!
//! `snapshot_build` stands alone, no call takes it. `state`, `accounts`, `protocol` and the locks
//! inside of accounts and paths are held for a moment only, never while a request is awaited.
use crate::{
    accounts::Pool,
    calls::Answer,
    login::sdk_client,
    metrics,
    path_health::PathHealth,
    settings::GameSettings,
    state::{Cdn, State},
    transport::{http_client, HttpClient},
    upstream::Upstream,
};
use sirius_cache::Cache;
use sirius_core::{error::AppError, secret::secret, single_flight::SingleFlight};
use sirius_global_sdk::{OriginPolicy, SdkClient, SdkSessions};
use sirius_protocol::ProtocolBundle;
use std::{
    collections::BTreeMap,
    sync::{Arc, RwLock},
    time::Duration,
};
use tokio::sync::{Mutex, RwLock as AsyncRwLock, Semaphore};

pub struct GameClient {
    pub(crate) settings: GameSettings,
    pub(crate) http: HttpClient,
    pub(crate) protocol: RwLock<Arc<ProtocolBundle>>,
    pub(crate) reload_lock: Mutex<()>,
    pub(crate) accounts: std::sync::Mutex<Pool>,
    pub(crate) cdn_secrets: BTreeMap<String, String>,
    pub(crate) state: Mutex<State>,
    /// Anonymous call slots while `session_lock` is true (accounts use their own lock).
    pub(crate) anonymous_calls: Semaphore,
    /// Shared executions of identical in-flight public reads (see `shares_execution`).
    pub(crate) flights: SingleFlight<Result<Arc<Answer>, AppError>>,
    pub(crate) protocol_calls: AsyncRwLock<()>,
    pub(crate) bootstrap_lock: Mutex<()>,
    pub(crate) timeout: Duration,
    pub(crate) inflight: Semaphore,
    pub(crate) response_cache: Cache,
    /// Global resource snapshot CDN client (`resource_snapshot`); no redirects.
    pub(crate) snapshot_http: Option<reqwest::Client>,
    /// Serializes Global snapshot builds so at most one `.hash` request is in flight.
    pub(crate) snapshot_build: Mutex<()>,
    /// Global SDK client, present when an account uses `global_identity_file`.
    pub(crate) sdk: Option<SdkClient>,
    /// Health of this region's game path, shared by every account and anonymous call.
    pub(crate) path: PathHealth,
    /// Global: health of the SDK login path (present with `sdk`).
    pub(crate) sdk_path: Option<PathHealth>,
    /// Global SDK sessions, shared by every region of the deployment.
    pub(crate) sdk_sessions: Arc<SdkSessions>,
    /// SDK origins that were accepted at the start; account reloads check against the same.
    pub(crate) origins: OriginPolicy,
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
    pub(crate) fn build(
        settings: GameSettings,
        plain_http: bool,
        origins: OriginPolicy,
        sdk_sessions: Option<Arc<SdkSessions>>,
    ) -> Result<Arc<Self>, AppError> {
        let protocol = ProtocolBundle::load(&settings.protocol_directory)?;
        protocol.expect_family(settings.region.family())?;
        let http = http_client(&settings.upstream, plain_http)?;
        let sdk_sessions = match sdk_sessions {
            Some(sessions) => sessions,
            None => SdkSessions::open(
                settings
                    .global_login
                    .as_ref()
                    .and_then(|l| l.state_directory.as_deref()),
            )?,
        };
        let accounts = Pool::load_with(&settings, 1, &sdk_sessions, origins)?;
        let sdk = sdk_client(&settings, origins)?;
        // Path health outlives account and protocol reloads.
        let path = PathHealth::new(&settings.account_pool, true);
        let sdk_path = sdk
            .as_ref()
            .map(|_| PathHealth::new(&settings.account_pool, false));
        let cdn_secrets = settings
            .cdn_credential_env
            .iter()
            .filter_map(|(root, name)| secret(name).ok().map(|s| (root.clone(), s)))
            .collect::<BTreeMap<_, _>>();
        let cdn = Cdn {
            root: settings.default_cdn_root.clone(),
            credential_valid: cdn_secrets.contains_key(&settings.default_cdn_root),
        };
        let max_age = Duration::from_secs(settings.upstream.version_max_age_seconds);
        let state = State::new(settings.region.family(), max_age, cdn);
        let snapshot_http = settings
            .resource_snapshot
            .as_ref()
            .map(|c| c.network.client(settings.user_agent))
            .transpose()
            .map_err(|_| AppError::Config("invalid resource snapshot network configuration"))?;
        let timeout = Duration::from_millis(settings.upstream.timeout_ms);
        let inflight = Semaphore::new(settings.upstream.max_inflight);
        let anonymous_calls = Semaphore::new(settings.upstream.anonymous_slots());
        let response_cache = Cache::new(settings.response_cache.clone(), settings.region)?;
        let sdk_upstream = sdk.as_ref().map(|_| Upstream::Sdk);
        metrics::begin(
            settings.region,
            [Upstream::Game].into_iter().chain(sdk_upstream),
        );
        Ok(Arc::new(Self {
            settings,
            http,
            accounts: std::sync::Mutex::new(accounts),
            cdn_secrets,
            state: Mutex::new(state),
            anonymous_calls,
            flights: SingleFlight::new(),
            protocol_calls: AsyncRwLock::new(()),
            bootstrap_lock: Mutex::new(()),
            timeout,
            inflight,
            response_cache,
            protocol: RwLock::new(Arc::new(protocol)),
            reload_lock: Mutex::new(()),
            snapshot_http,
            snapshot_build: Mutex::new(()),
            sdk,
            path,
            sdk_path,
            sdk_sessions,
            origins,
        }))
    }
}
