//! The resource snapshot of the region: taken from a header of JP answers, or built from the version
//! and the catalog hash on Global.
use crate::{
    catalog::{fetch_catalog_hash, global_catalog_urls, select_platform},
    client::GameClient,
    rpc::header,
};
use chrono::Utc;
use hyper::header::HeaderMap;
use serde_json::{json, Value};
use sirius_core::{error::AppError, rpc::VERSION, secret::secret};
use sirius_internal::snapshot::ResourceSnapshot;
use sirius_net::authorization::CdnAuthorization;
use std::{sync::Arc, time::Duration};

impl GameClient {
    pub async fn refresh_resource_snapshot(self: &Arc<Self>) -> Result<ResourceSnapshot, AppError> {
        let started = Utc::now();
        self.call(VERSION, json!({})).await?;
        if self
            .settings
            .region
            .family()
            .builds_snapshots_from_catalog()
        {
            self.ensure_global_snapshot().await?;
        }
        let state = self.state.lock().await;
        if state.snapshot_stale
            || state.observation.maintenance
            || state.observation.grpc_status != Some(0)
        {
            return Err(AppError::SnapshotUnavailable);
        }
        let snapshot = state
            .snapshot
            .clone()
            .ok_or(AppError::SnapshotUnavailable)?;
        if snapshot.observed_at < started
            || !(0..=300).contains(&(Utc::now() - snapshot.observed_at).num_seconds())
        {
            return Err(AppError::SnapshotUnavailable);
        }
        Ok(snapshot)
    }
    pub async fn snapshot(&self) -> Result<Value, AppError> {
        if self
            .settings
            .region
            .family()
            .builds_snapshots_from_catalog()
            && self.settings.resource_snapshot.is_some()
        {
            // Failures leave the previous snapshot (reported stale) or none; they are logged.
            let _ = self.ensure_global_snapshot().await;
        }
        let s = self.state.lock().await;
        let snapshot = s.snapshot.as_ref().ok_or(AppError::SnapshotUnavailable)?;
        let stale = s.snapshot_stale || (Utc::now() - snapshot.observed_at).num_seconds() > 300;
        Ok(json!({"snapshot":snapshot,"stale":stale}))
    }
    /// Builds the Global (schema 3) snapshot for the latest VERSION observation. The catalog
    /// `.hash` is fetched from exactly the configured root, outside the state lock, at most once
    /// per root/version per `catalog_hash_ttl_seconds`; concurrent builds share one request.
    async fn ensure_global_snapshot(&self) -> Result<(), AppError> {
        let (Some(config), Some(http)) = (&self.settings.resource_snapshot, &self.snapshot_http)
        else {
            return Err(AppError::SnapshotUnavailable);
        };
        let _build = self.snapshot_build.lock().await;
        let platform = self.settings.platform.name();
        let ttl = Duration::from_secs(config.catalog_hash_ttl_seconds);
        let (version, root, cached, basic) = {
            let s = self.state.lock().await;
            if s.observation.maintenance || s.observation.grpc_status != Some(0) {
                return Err(AppError::SnapshotUnavailable);
            }
            let (version, observed_at) = s
                .global_version
                .clone()
                .ok_or(AppError::SnapshotUnavailable)?;
            // Never follow a server-announced root; only the configured root is fetched.
            if s.cdn_root != self.settings.default_cdn_root
                || !(0..=300).contains(&(Utc::now() - observed_at).num_seconds())
            {
                return Err(AppError::SnapshotUnavailable);
            }
            if !s.snapshot_stale
                && s.snapshot.as_ref().is_some_and(|snapshot| {
                    snapshot.observed_at == observed_at && snapshot.resource_version == version
                })
            {
                return Ok(());
            }
            let basic = match config.cdn_authorization {
                CdnAuthorization::None => {
                    if self.settings.cdn_credential_env.contains_key(&s.cdn_root) {
                        return Err(AppError::SnapshotUnavailable);
                    }
                    None
                }
                CdnAuthorization::Basic => {
                    let name = config
                        .username_env
                        .as_ref()
                        .ok_or(AppError::SnapshotUnavailable)?;
                    let username = secret(name).map_err(|_| AppError::SnapshotUnavailable)?;
                    let password = self
                        .cdn_secrets
                        .get(&s.cdn_root)
                        .filter(|_| s.credential_valid && !username.contains(':'))
                        .ok_or(AppError::SnapshotUnavailable)?;
                    Some((username, password.clone()))
                }
            };
            let cached = s
                .catalog_hash
                .as_ref()
                .filter(|(r, v, _, at)| r == &s.cdn_root && v == &version && at.elapsed() < ttl)
                .map(|(_, _, hash, _)| hash.clone());
            (version, s.cdn_root.clone(), cached, basic)
        };
        let (catalog_url, hash_url, bundle_base_url) =
            global_catalog_urls(&root, platform, &version);
        let hash = match cached {
            Some(hash) => hash.ok_or(AppError::SnapshotUnavailable)?,
            None => {
                let hash = fetch_catalog_hash(
                    http,
                    &config.network,
                    &hash_url,
                    basic.as_ref().map(|(u, p)| (u.as_str(), p.as_str())),
                )
                .await
                .ok();
                self.state.lock().await.catalog_hash = Some((
                    root.clone(),
                    version.clone(),
                    hash.clone(),
                    tokio::time::Instant::now(),
                ));
                hash.ok_or(AppError::SnapshotUnavailable)?
            }
        };
        let protocol_version = self.protocol_status()?.version;
        let mut s = self.state.lock().await;
        // The observation may have moved on while the hash was fetched: publish only if the
        // latest successful VERSION still reports this resource version on this root.
        let observed_at = match &s.global_version {
            Some((current, at)) if current == &version => *at,
            _ => return Err(AppError::SnapshotUnavailable),
        };
        if s.cdn_root != root
            || s.observation.maintenance
            || s.observation.grpc_status != Some(0)
            || (basic.is_some() && !s.credential_valid)
        {
            return Err(AppError::SnapshotUnavailable);
        }
        let (credential_ref, authorization) = match config.cdn_authorization {
            CdnAuthorization::None => (String::new(), "none"),
            CdnAuthorization::Basic => (
                self.settings
                    .cdn_credential_env
                    .get(&root)
                    .ok_or(AppError::SnapshotUnavailable)?
                    .clone(),
                "basic",
            ),
        };
        s.snapshot = Some(ResourceSnapshot {
            schema_version: 3,
            region: self.settings.region,
            environment: self.settings.environment.clone(),
            platform,
            client_version: self.settings.client_version.clone(),
            protocol_version,
            master_version: s.observation.master_version.clone(),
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
        s.snapshot_stale = false;
        Ok(())
    }
    pub(crate) async fn promote_snapshot(&self, md: &HeaderMap, protocol_version: &str) {
        // Global snapshots come from the VERSION body and the catalog `.hash`, never from the
        // `x-asset-version` header (always `unknown` on Global).
        if !self
            .settings
            .region
            .family()
            .announces_snapshots_in_header()
        {
            return;
        }
        let Some(raw) = header(md, "x-asset-version") else {
            return;
        };
        let mut s = self.state.lock().await;
        s.snapshot_stale = true;
        let Ok((version, hash)) =
            select_platform(raw, &self.settings.client_version, self.settings.platform)
        else {
            return;
        };
        let Some(reference) = self.settings.cdn_credential_env.get(&s.cdn_root) else {
            return;
        };
        if !s.credential_valid {
            return;
        }
        s.snapshot = Some(ResourceSnapshot {
            schema_version: 2,
            region: self.settings.region,
            environment: self.settings.environment.clone(),
            platform: self.settings.platform.name(),
            client_version: self.settings.client_version.clone(),
            protocol_version: protocol_version.into(),
            master_version: s.observation.master_version.clone(),
            resource_version: version,
            platform_hash: hash,
            effective_cdn_root: s.cdn_root.clone(),
            credential_ref: reference.clone(),
            observed_at: Utc::now(),
            source: "remote",
            catalog_layout: None,
            catalog_url: None,
            bundle_base_url: None,
            cdn_authorization: None,
        });
        s.snapshot_stale = false;
    }
}
