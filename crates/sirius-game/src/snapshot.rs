//! The resource snapshot of the region: taken from a header of JP answers, or built from the version
//! and the catalog hash on Global.
use crate::{
    catalog::{fetch_catalog_hash, global_catalog_urls, select_platform},
    cdn::Cdn,
    codes::header,
    protocol::Protocol,
    settings::{GameSettings, ResourceSnapshotConfig},
    state::State,
};
use chrono::{DateTime, Utc};
use hyper::header::HeaderMap;
use serde_json::{json, Value};
use sirius_core::{error::AppError, secret::secret};
use sirius_internal::snapshot::ResourceSnapshot;
use sirius_net::authorization::CdnAuthorization;
use std::{sync::Arc, time::Duration};
use tokio::{sync::Mutex, time::Instant};

/// Seconds after which an observation is too old to be told as the current one.
const CURRENT: std::ops::RangeInclusive<i64> = 0..=300;

/// Keeps the snapshot in the state.
pub(crate) struct Snapshots {
    settings: Arc<GameSettings>,
    state: Arc<Mutex<State>>,
    protocol: Arc<Protocol>,
    /// Global only, see [`Catalog`].
    catalog: Option<Catalog>,
}
/// Where a Global region gets the hash of its catalog from (`resource_snapshot`).
struct Catalog {
    config: ResourceSnapshotConfig,
    /// Follows no redirects.
    http: reqwest::Client,
    /// The last request for a hash. Whoever builds a snapshot holds it, so that at most one request
    /// is in flight.
    last: Mutex<Option<Attempt>>,
}
impl Catalog {
    fn new(config: &ResourceSnapshotConfig, user_agent: &str) -> Result<Self, AppError> {
        let http = config
            .network
            .client(user_agent)
            .map_err(|_| AppError::Config("invalid resource snapshot network configuration"))?;
        Ok(Self {
            config: config.clone(),
            http,
            last: Mutex::new(None),
        })
    }
}
/// A failure is remembered too, so polling cannot multiply the requests to the CDN.
struct Attempt {
    root: String,
    version: String,
    hash: Option<String>,
    at: Instant,
}
/// What the next Global snapshot is built from.
struct Plan {
    root: String,
    version: String,
    /// User name and password of the CDN.
    basic: Option<(String, String)>,
}
impl Snapshots {
    pub(crate) fn new(
        settings: Arc<GameSettings>,
        state: Arc<Mutex<State>>,
        protocol: Arc<Protocol>,
    ) -> Result<Self, AppError> {
        let catalog = match &settings.resource_snapshot {
            None => None,
            Some(config) => Some(Catalog::new(config, settings.user_agent)?),
        };
        Ok(Self {
            catalog,
            settings,
            state,
            protocol,
        })
    }
    fn built_from_catalog(&self) -> bool {
        let family = self.settings.region.family();
        family.builds_snapshots_from_catalog()
    }
    /// The snapshot after a Version call that began at `started` and succeeded.
    pub(crate) async fn refreshed(
        &self,
        started: DateTime<Utc>,
    ) -> Result<ResourceSnapshot, AppError> {
        // The game can say so in a successful answer, too.
        if self.state.lock().await.maintenance() {
            return Err(AppError::Maintenance(0));
        }
        if self.built_from_catalog() {
            self.build().await?;
        }
        let state = self.state.lock().await;
        if state.snapshot_stale() || !state.succeeding() {
            return Err(AppError::SnapshotUnavailable);
        }
        let snapshot = state
            .snapshot()
            .cloned()
            .ok_or(AppError::SnapshotUnavailable)?;
        if snapshot.observed_at < started || !is_current(snapshot.observed_at) {
            return Err(AppError::SnapshotUnavailable);
        }
        Ok(snapshot)
    }
    /// The last snapshot and whether it is stale, without a call to the game.
    pub(crate) async fn current(&self) -> Result<Value, AppError> {
        if self.built_from_catalog() && self.catalog.is_some() {
            // Failures leave the previous snapshot (reported stale) or none; they are logged.
            let _ = self.build().await;
        }
        let s = self.state.lock().await;
        let snapshot = s.snapshot().ok_or(AppError::SnapshotUnavailable)?;
        let age = (Utc::now() - snapshot.observed_at).num_seconds();
        let stale = s.snapshot_stale() || age > *CURRENT.end();
        Ok(json!({"snapshot":snapshot,"stale":stale}))
    }

    /// Builds the Global (schema 3) snapshot for the latest VERSION observation. The catalog
    /// `.hash` is fetched from exactly the configured root, outside the state lock, at most once
    /// per root/version per `catalog_hash_ttl_seconds`; concurrent builds share one request.
    async fn build(&self) -> Result<(), AppError> {
        let catalog = self.catalog.as_ref();
        let catalog = catalog.ok_or(AppError::SnapshotUnavailable)?;
        let mut last = catalog.last.lock().await;
        let Some(plan) = self.plan(&catalog.config, &*self.state.lock().await)? else {
            return Ok(());
        };
        let hash = self.hash(catalog, &plan, &mut last).await?;
        self.publish(&catalog.config, plan, hash).await
    }
    /// Decides what to build from the state. None if the snapshot already says it.
    fn plan(
        &self,
        config: &ResourceSnapshotConfig,
        state: &State,
    ) -> Result<Option<Plan>, AppError> {
        if !state.succeeding() {
            return Err(AppError::SnapshotUnavailable);
        }
        let observation = state.global_version();
        let (version, observed_at) = observation.ok_or(AppError::SnapshotUnavailable)?;
        let root = &state.cdn().root;
        // Never follow a server-announced root; only the configured root is fetched.
        if *root != self.settings.default_cdn_root || !is_current(*observed_at) {
            return Err(AppError::SnapshotUnavailable);
        }
        if !state.snapshot_stale()
            && state.snapshot().is_some_and(|snapshot| {
                snapshot.observed_at == *observed_at && snapshot.resource_version == *version
            })
        {
            return Ok(None);
        }
        let basic = match config.cdn_authorization {
            CdnAuthorization::None => {
                if self.settings.cdn_credential_env.contains_key(root) {
                    return Err(AppError::SnapshotUnavailable);
                }
                None
            }
            CdnAuthorization::Basic => {
                let name = config.username_env.as_ref();
                let name = name.ok_or(AppError::SnapshotUnavailable)?;
                let username = secret(name).map_err(|_| AppError::SnapshotUnavailable)?;
                let password = state.cdn_password().filter(|_| !username.contains(':'));
                let password = password.ok_or(AppError::SnapshotUnavailable)?;
                Some((username, password.to_owned()))
            }
        };
        Ok(Some(Plan {
            root: root.clone(),
            version: version.clone(),
            basic,
        }))
    }
    /// The catalog hash for `plan`: that of the last request if it is recent enough, or a new one.
    async fn hash(
        &self,
        catalog: &Catalog,
        plan: &Plan,
        last: &mut Option<Attempt>,
    ) -> Result<String, AppError> {
        let ttl = Duration::from_secs(catalog.config.catalog_hash_ttl_seconds);
        let known = last.as_ref().filter(|attempt| {
            attempt.root == plan.root
                && attempt.version == plan.version
                && attempt.at.elapsed() < ttl
        });
        let hash = match known {
            Some(attempt) => attempt.hash.clone(),
            None => {
                let platform = self.settings.platform.name();
                let (_, url, _) = global_catalog_urls(&plan.root, platform, &plan.version);
                let basic = plan.basic.as_ref();
                let basic = basic.map(|(user, password)| (user.as_str(), password.as_str()));
                let network = &catalog.config.network;
                let fetched = fetch_catalog_hash(&catalog.http, network, &url, basic).await;
                let hash = fetched.ok();
                *last = Some(Attempt {
                    root: plan.root.clone(),
                    version: plan.version.clone(),
                    hash: hash.clone(),
                    at: Instant::now(),
                });
                hash
            }
        };
        hash.ok_or(AppError::SnapshotUnavailable)
    }
    /// The observation may have moved on while the hash was fetched: publishes only if the latest
    /// successful VERSION still reports this resource version on this root.
    async fn publish(
        &self,
        config: &ResourceSnapshotConfig,
        plan: Plan,
        hash: String,
    ) -> Result<(), AppError> {
        let Plan {
            root,
            version,
            basic,
        } = plan;
        let protocol_version = self.protocol.status()?.version;
        let mut s = self.state.lock().await;
        let observed_at = match s.global_version() {
            Some((current, at)) if *current == version => *at,
            _ => return Err(AppError::SnapshotUnavailable),
        };
        if s.cdn().root != root || !s.succeeding() || (basic.is_some() && !s.cdn().credential_valid)
        {
            return Err(AppError::SnapshotUnavailable);
        }
        let (credential_ref, authorization) = match config.cdn_authorization {
            CdnAuthorization::None => (String::new(), "none"),
            CdnAuthorization::Basic => {
                let reference = self.settings.cdn_credential_env.get(&root);
                let reference = reference.ok_or(AppError::SnapshotUnavailable)?;
                (reference.clone(), "basic")
            }
        };
        let platform = self.settings.platform.name();
        let (catalog_url, _, bundle_base_url) = global_catalog_urls(&root, platform, &version);
        let master_version = s.version().master().map(str::to_owned);
        s.snapshot_taken(ResourceSnapshot {
            schema_version: 3,
            region: self.settings.region,
            environment: self.settings.environment.clone(),
            platform,
            client_version: self.settings.client_version.clone(),
            protocol_version,
            master_version,
            resource_version: version,
            platform_hash: hash,
            effective_cdn_root: root,
            credential_ref,
            observed_at,
            source: "remote",
            catalog_layout: Some("global"),
            catalog_url: Some(catalog_url),
            bundle_base_url: Some(bundle_base_url),
            cdn_authorization: Some(authorization),
        });
        Ok(())
    }

    /// Takes the JP (schema 2) snapshot from the headers of an answer, if they announce one.
    pub(crate) async fn announced(&self, metadata: &HeaderMap, protocol_version: &str) {
        // Global snapshots come from the VERSION body and the catalog `.hash`, never from the
        // `x-asset-version` header (always `unknown` on Global).
        let family = self.settings.region.family();
        if !family.announces_snapshots_in_header() {
            return;
        }
        let Some(raw) = header(metadata, "x-asset-version") else {
            return;
        };
        let mut s = self.state.lock().await;
        s.snapshot_outdated();
        let Ok((version, hash)) =
            select_platform(raw, &self.settings.client_version, self.settings.platform)
        else {
            return;
        };
        let Cdn {
            root,
            credential_valid,
        } = s.cdn().clone();
        let Some(reference) = self.settings.cdn_credential_env.get(&root) else {
            return;
        };
        if !credential_valid {
            return;
        }
        let master_version = s.version().master().map(str::to_owned);
        s.snapshot_taken(ResourceSnapshot {
            schema_version: 2,
            region: self.settings.region,
            environment: self.settings.environment.clone(),
            platform: self.settings.platform.name(),
            client_version: self.settings.client_version.clone(),
            protocol_version: protocol_version.into(),
            master_version,
            resource_version: version,
            platform_hash: hash,
            effective_cdn_root: root,
            credential_ref: reference.clone(),
            observed_at: Utc::now(),
            source: "remote",
            catalog_layout: None,
            catalog_url: None,
            bundle_base_url: None,
            cdn_authorization: None,
        });
    }
}
fn is_current(observed_at: DateTime<Utc>) -> bool {
    CURRENT.contains(&(Utc::now() - observed_at).num_seconds())
}
