//! Standalone Master reads without game configuration, credentials or runtime proto files.
use crate::{
    error::{ApiError, AppError},
    master_database as db, master_registry as registry,
};
use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    middleware,
    response::Response,
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sirius_core::{
    digest::{digest, hash_valid},
    names::safe_component,
    scope::Scope,
};
use std::{
    io::Read,
    net::SocketAddr,
    path::{Path as FsPath, PathBuf},
    sync::Arc,
};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub listen: SocketAddr,
    pub token_env: String,
    #[serde(deserialize_with = "sirius_core::scope::config_scope")]
    pub scope: Scope,
    #[serde(default)]
    pub regional_paths: bool,
    pub backend: Backend,
    pub owner: Option<crate::registry_owner::Config>,
    /// Outbound update hints to consumers after the served state changes.
    pub notify: Option<crate::master_notify::Config>,
    pub tls: Option<crate::server::TlsConfig>,
    pub logging: Option<crate::application_log::Config>,
    pub access_log: Option<crate::access_log::Config>,
    /// Opt-in negotiated gzip/zstd for the public Master routes only.
    pub http_compression: Option<crate::http_compression::Config>,
}
#[derive(Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Backend {
    Files { directory: PathBuf },
    Postgres { connection: db::Config },
}
impl Config {
    pub fn load(path: &FsPath) -> Result<Self, AppError> {
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .map_err(|_| invalid())?
            .take(65537)
            .read_to_end(&mut bytes)
            .map_err(|_| invalid())?;
        if bytes.len() > 65536 {
            return Err(invalid());
        }
        yaml_serde::from_slice(&bytes).map_err(|_| invalid())
    }
    pub fn prepare(&self) -> Result<Prepared, AppError> {
        self.prepare_with(crate::master_admission::Gate::tables())
    }
    #[cfg(test)]
    pub(crate) fn prepare_with_table_gate(
        &self,
        gate: crate::master_admission::Gate,
    ) -> Result<Prepared, AppError> {
        self.prepare_with(gate)
    }
    fn prepare_with(&self, tables: crate::master_admission::Gate) -> Result<Prepared, AppError> {
        if !self.scope.region.master_supported()
            || self.scope.environment.is_empty()
            || self.scope.environment.len() > 256
            || !self
                .scope
                .environment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || self.token_env.is_empty()
            || self.token_env.len() > 128
            || !self
                .token_env
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(invalid());
        }
        let token = sirius_core::secret::secret(&self.token_env)?;
        if token.is_empty() || token.len() > 4096 || !token.bytes().all(|b| (33..=126).contains(&b))
        {
            return Err(invalid());
        }
        if let Some(log) = &self.logging {
            log.validate().map_err(|_| invalid())?;
        }
        let tls = self
            .tls
            .as_ref()
            .map(|t| t.load())
            .transpose()
            .map_err(|_| invalid())?;
        let backend = match &self.backend {
            Backend::Files { directory } => {
                if directory.as_os_str().is_empty() {
                    return Err(invalid());
                }
                Source::Files(directory.clone())
            }
            Backend::Postgres { connection } => {
                if sirius_core::secret::secret(&connection.password_env)? == token {
                    return Err(invalid());
                }
                Source::Postgres(Box::new(
                    db::Reader::new(connection).map_err(|_| invalid())?,
                ))
            }
        };
        let mut internal_token = None;
        let owner = if let Some(owner) = &self.owner {
            if let Some(source) = &owner.source {
                source.validate()?;
            }
            if owner.internal_token_env.is_empty()
                || owner.internal_token_env.len() > 128
                || !owner
                    .internal_token_env
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return Err(invalid());
            }
            let internal = sirius_core::secret::secret(&owner.internal_token_env)?;
            let upstream = owner
                .source
                .as_ref()
                .map(|source| sirius_core::secret::secret(&source.token_env))
                .transpose()?;
            if internal.is_empty()
                || internal.len() > 4096
                || !internal.bytes().all(|b| (33..=126).contains(&b))
                || internal == token
                || upstream
                    .as_ref()
                    .is_some_and(|upstream| upstream == &token || upstream == &internal)
            {
                return Err(invalid());
            }
            let (directory, database) = match &self.backend {
                Backend::Files { directory } => {
                    if owner.staging_directory.is_some() {
                        return Err(invalid());
                    }
                    (directory.clone(), None)
                }
                Backend::Postgres { connection } => {
                    let password = sirius_core::secret::secret(&connection.password_env)?;
                    if password == internal || upstream.as_ref() == Some(&password) {
                        return Err(invalid());
                    }
                    (
                        owner.staging_directory.clone().ok_or_else(invalid)?,
                        Some(connection.clone()),
                    )
                }
            };
            internal_token = Some(internal);
            Some(crate::registry_owner::Worker::new(
                owner,
                self.scope.clone(),
                directory,
                database,
            )?)
        } else {
            None
        };
        let notify_status = Arc::new(tokio::sync::RwLock::new(
            json!({"status":"pending","content_sha256":null,"targets":[]}),
        ));
        let targets = if let Some(policy) = &self.notify {
            policy.validate_policy(&self.scope)?;
            // Outgoing credentials must not be able to authenticate to this service,
            // its upstream source or its database.
            let mut protected = vec![token.clone()];
            protected.extend(internal_token.clone());
            if let Some(owner) = &self.owner {
                if let Some(source) = &owner.source {
                    protected.push(sirius_core::secret::secret(&source.token_env)?);
                }
            }
            if let Backend::Postgres { connection } = &self.backend {
                protected.push(sirius_core::secret::secret(&connection.password_env)?);
            }
            for target in &policy.targets {
                if protected.contains(&sirius_core::secret::secret(&target.token_env)?) {
                    return Err(invalid());
                }
            }
            Some((
                crate::master_notify::Targets::new(policy, self.scope.clone())
                    .map_err(|_| invalid())?,
                std::time::Duration::from_secs(policy.interval_seconds),
            ))
        } else {
            None
        };
        let state = Arc::new(Service {
            scope: self.scope.clone(),
            backend,
            owner: owner.clone(),
            notify_status: self.notify.as_ref().map(|_| notify_status.clone()),
            tables,
        });
        let notifier = targets.map(|(targets, interval)| Notifier {
            targets,
            interval,
            service: state.clone(),
            status: notify_status,
        });
        let routes = Router::new()
            .route("/manifest", get(current))
            .route("/bundle", get(bundle_current))
            .route("/by-hash/{hash}/bundle", get(bundle_hash))
            .route("/by-hash/{hash}/manifest", get(by_hash))
            .route("/snapshots/{snapshot}/manifest", get(snapshot_manifest))
            .route("/snapshots/{snapshot}/tables/{table}/{hash}", get(table))
            .route("/history", get(history))
            .route_layer(middleware::from_fn_with_state(
                Arc::<str>::from(token),
                crate::api::authorize,
            ))
            .with_state(state.clone());
        // `/health` and the internal owner routes below stay identity.
        let routes = crate::http_compression::wrap(routes, self.http_compression.as_ref());
        let prefix = if self.regional_paths {
            format!("/api/v1/{}/master-data", self.scope.region.name())
        } else {
            "/api/v1/master-data".into()
        };
        let mut router = Router::new()
            .route(
                "/health",
                get(|| async { crate::api::health_body("sirius-master-registry") }),
            )
            .nest(&prefix, routes);
        if let Some(token) = internal_token {
            let internal = Router::new()
                .route("/master-data/updater", get(owner_status))
                .route("/master-data/refresh", post(owner_refresh))
                .route("/master-data/publish", post(owner_publish))
                .route("/master-data/notifications", get(notification_status))
                .route(
                    "/master-data/sync",
                    post(owner_hint).layer(axum::extract::DefaultBodyLimit::max(4096)),
                )
                .route_layer(middleware::from_fn_with_state(
                    Arc::<str>::from(token),
                    crate::api::authorize,
                ))
                .with_state(state);
            let internal_prefix = if self.regional_paths {
                format!("/internal/v1/{}", self.scope.region.name())
            } else {
                "/internal/v1".into()
            };
            router = router.nest(&internal_prefix, internal);
        }
        if let Some(log) = &self.access_log {
            router = crate::access_log::AccessLog::new(log.clone())
                .map_err(|_| invalid())?
                .wrap(router);
        }
        Ok(Prepared {
            listen: self.listen,
            tls,
            router,
            owner,
            notifier,
        })
    }
}
fn invalid() -> AppError {
    AppError::Config("invalid standalone registry configuration")
}
pub struct Prepared {
    pub listen: SocketAddr,
    pub tls: Option<crate::server::LoadedTls>,
    pub router: Router,
    pub owner: Option<Arc<crate::registry_owner::Worker>>,
    pub notifier: Option<Notifier>,
}
enum Source {
    Files(PathBuf),
    Postgres(Box<db::Reader>),
}
struct Service {
    scope: Scope,
    backend: Source,
    owner: Option<Arc<crate::registry_owner::Worker>>,
    notify_status: Option<Arc<tokio::sync::RwLock<Value>>>,
    /// Admission for the table route; bundle loads stay under the bundle gate.
    tables: crate::master_admission::Gate,
}
enum Selection {
    Current,
    Snapshot(String),
    Hash(String),
}
fn file_error(e: crate::master::MasterError) -> AppError {
    match e {
        crate::master::MasterError::NotFound => AppError::NotFound,
        _ => AppError::MasterUnavailable,
    }
}
fn db_error(e: db::Error) -> AppError {
    match e {
        db::Error::NotFound => AppError::NotFound,
        db::Error::InvalidRequest => AppError::InvalidRequest,
        _ => AppError::MasterUnavailable,
    }
}
fn invalid_table(snapshot: &str, name: &str, hash: &str) -> bool {
    !registry::valid_history_cursor(snapshot) || !safe_component(name) || !hash_valid(hash)
}
impl Service {
    /// `hold` keeps a table admission until the read finishes, even if the caller is cancelled.
    async fn document(
        &self,
        selection: Selection,
        table: Option<(String, String)>,
        hold: Option<crate::master_admission::Admission>,
    ) -> Result<registry::Document, AppError> {
        if match &selection {
            Selection::Hash(h) => !hash_valid(h),
            Selection::Snapshot(s) => !registry::valid_history_cursor(s),
            Selection::Current => false,
        } || table
            .as_ref()
            .is_some_and(|(name, hash)| !safe_component(name) || !hash_valid(hash))
        {
            return Err(AppError::InvalidRequest);
        }
        match &self.backend {
            Source::Files(root) => {
                let root = root.clone();
                let scope = self.scope.clone();
                tokio::task::spawn_blocking(move || {
                    let _hold = hold;
                    match (selection, table) {
                        (Selection::Snapshot(id), Some((name, hash))) => {
                            registry::table(&root, scope.region, &id, &name, &hash)
                        }
                        (Selection::Snapshot(id), None) => {
                            registry::manifest(&root, Some(&id), scope)
                        }
                        (Selection::Hash(hash), None) => {
                            registry::manifest_by_hash(&root, scope, &hash)
                        }
                        (Selection::Current, None) => registry::manifest(&root, None, scope),
                        _ => Err(crate::master::MasterError::Format),
                    }
                })
                .await
                .map_err(|_| AppError::MasterUnavailable)?
                .map_err(file_error)
            }
            Source::Postgres(reader) => {
                // Stable virtual IDs make the standard snapshot/table contract independent
                // of local writer UUIDs and subsequent retention/republication.
                let hash = match selection {
                    Selection::Current => None,
                    Selection::Hash(hash) => Some(hash),
                    Selection::Snapshot(id) => Some(
                        id.strip_prefix("master-")
                            .filter(|h| hash_valid(h))
                            .ok_or(AppError::InvalidRequest)?
                            .to_owned(),
                    ),
                };
                let mut doc = reader
                    .document(
                        &self.scope,
                        hash.as_deref(),
                        table.as_ref().map(|(n, _)| n.as_str()),
                    )
                    .await
                    .map_err(db_error)?;
                if let Some((_, expected)) = table {
                    if digest(&doc.bytes) != expected {
                        return Err(AppError::NotFound);
                    }
                } else {
                    let mut manifest: registry::PublishedManifest =
                        serde_json::from_slice(&doc.bytes)
                            .map_err(|_| AppError::MasterUnavailable)?;
                    manifest.snapshot = format!("master-{}", manifest.content_sha256);
                    doc.bytes =
                        serde_json::to_vec(&manifest).map_err(|_| AppError::MasterUnavailable)?;
                    doc.etag = format!("\"{}\"", digest(&doc.bytes));
                }
                Ok(doc)
            }
        }
    }
}
/// Manifest reads; tables go through `table` and its admission.
async fn respond(
    s: Arc<Service>,
    selection: Selection,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let document = s.document(selection, None, None).await?;
    Ok(crate::api::registry_document(document, headers, false)?)
}
async fn current(State(s): State<Arc<Service>>, headers: HeaderMap) -> Result<Response, ApiError> {
    respond(s, Selection::Current, headers).await
}
async fn by_hash(
    State(s): State<Arc<Service>>,
    Path(hash): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    respond(s, Selection::Hash(hash), headers).await
}
async fn snapshot_manifest(
    State(s): State<Arc<Service>>,
    Path(snapshot): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    respond(s, Selection::Snapshot(snapshot), headers).await
}
async fn table(
    State(s): State<Arc<Service>>,
    Path((snapshot, table, hash)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    // Malformed requests never queue for admission.
    if invalid_table(&snapshot, &table, &hash) {
        return Err(AppError::InvalidRequest.into());
    }
    let admission = s.tables.admit().await?;
    let doc = s
        .document(
            Selection::Snapshot(snapshot),
            Some((table, hash)),
            Some(admission.clone()),
        )
        .await?;
    Ok(admission.attach(crate::api::registry_document(doc, headers, true)?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryQuery {
    before: Option<String>,
    #[serde(default = "history_limit")]
    limit: usize,
}
fn history_limit() -> usize {
    20
}
async fn history(
    State(s): State<Arc<Service>>,
    Query(q): Query<HistoryQuery>,
) -> Result<Response, ApiError> {
    if !(1..=100).contains(&q.limit) {
        return Err(AppError::InvalidRequest.into());
    }
    let value: Value = match &s.backend {
        Source::Files(root) => {
            if q.before
                .as_deref()
                .is_some_and(|v| !registry::valid_history_cursor(v))
            {
                return Err(AppError::InvalidRequest.into());
            }
            let root = root.clone();
            let scope = s.scope.clone();
            let page = tokio::task::spawn_blocking(move || {
                registry::history_page(&root, scope, q.limit, q.before.as_deref())
            })
            .await
            .map_err(|_| AppError::MasterUnavailable)?
            .map_err(file_error)?;
            json!({"backend":"files","history":page})
        }
        Source::Postgres(reader) => {
            let before = q
                .before
                .map(|v| v.parse::<i64>().map_err(|_| AppError::InvalidRequest))
                .transpose()?;
            let page = reader
                .history(&s.scope, q.limit, before)
                .await
                .map_err(db_error)?;
            json!({"backend":"postgres","history":page})
        }
    };
    Response::builder()
        .header("content-type", "application/json")
        .header("cache-control", "private, no-store")
        .body(axum::body::Body::from(
            serde_json::to_vec(&value).map_err(|_| AppError::MasterUnavailable)?,
        ))
        .map_err(|_| AppError::MasterUnavailable.into())
}

async fn bundle_current(
    State(s): State<Arc<Service>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    bundle(s, Selection::Current, headers).await
}
async fn bundle_hash(
    State(s): State<Arc<Service>>,
    Path(hash): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    bundle(s, Selection::Hash(hash), headers).await
}
async fn bundle(
    s: Arc<Service>,
    selection: Selection,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let permit = crate::master_bundle::permit()?;
    let document = s.document(selection, None, None).await?;
    let manifest: registry::PublishedManifest =
        serde_json::from_slice(&document.bytes).map_err(|_| AppError::MasterUnavailable)?;
    let snapshot = manifest.snapshot.clone();
    let version = manifest.version.clone();
    let hash = manifest.content_sha256.clone();
    let bundle = crate::master_bundle::build(
        manifest,
        move |file| {
            let s = s.clone();
            let snapshot = snapshot.clone();
            async move {
                let name = file
                    .name
                    .strip_suffix(".json")
                    .ok_or(AppError::MasterUnavailable)?
                    .to_owned();
                s.document(
                    Selection::Snapshot(snapshot),
                    Some((name, file.sha256)),
                    None,
                )
                .await
                .map(|d| d.bytes)
            }
        },
        permit,
    )
    .await?;
    Ok(bundle.response(headers, &version, &hash)?)
}

async fn owner_status(State(s): State<Arc<Service>>) -> Result<Json<Value>, ApiError> {
    Ok(Json(
        s.owner.as_ref().ok_or(AppError::NotFound)?.status().await,
    ))
}
async fn owner_refresh(
    State(s): State<Arc<Service>>,
) -> Result<(axum::http::StatusCode, Json<Value>), ApiError> {
    let owner = s.owner.as_ref().ok_or(AppError::NotFound)?;
    if !owner.has_source() {
        return Err(AppError::NotFound.into());
    }
    owner.refresh();
    Ok((
        axum::http::StatusCode::ACCEPTED,
        Json(json!({"status":"accepted"})),
    ))
}
async fn owner_hint(
    State(s): State<Arc<Service>>,
    Json(hint): Json<crate::master_sync::UpdateHint>,
) -> Result<(axum::http::StatusCode, Json<Value>), ApiError> {
    s.owner.as_ref().ok_or(AppError::NotFound)?.hint(&hint)?;
    Ok((
        axum::http::StatusCode::ACCEPTED,
        Json(json!({"status":"accepted"})),
    ))
}

async fn owner_publish(
    State(s): State<Arc<Service>>,
) -> Result<(axum::http::StatusCode, Json<Value>), ApiError> {
    s.owner.as_ref().ok_or(AppError::NotFound)?.publish_local();
    Ok((
        axum::http::StatusCode::ACCEPTED,
        Json(json!({"status":"accepted"})),
    ))
}

async fn notification_status(State(s): State<Arc<Service>>) -> Result<Json<Value>, ApiError> {
    Ok(Json(
        s.notify_status
            .as_ref()
            .ok_or(AppError::NotFound)?
            .read()
            .await
            .clone(),
    ))
}

/// Announces the content this process currently serves: CURRENT for files, the
/// committed database state for PostgreSQL. A staged snapshot whose database
/// publication failed is therefore never announced. Hints only wake consumers,
/// which still fetch and verify the manifest themselves.
pub struct Notifier {
    targets: crate::master_notify::Targets,
    interval: std::time::Duration,
    service: Arc<Service>,
    status: Arc<tokio::sync::RwLock<Value>>,
}
impl Notifier {
    async fn served_hash(&self) -> Result<String, AppError> {
        let document = self
            .service
            .document(Selection::Current, None, None)
            .await?;
        let manifest: registry::PublishedManifest =
            serde_json::from_slice(&document.bytes).map_err(|_| AppError::MasterUnavailable)?;
        Ok(manifest.content_sha256)
    }
    /// Deliver the served hash to every target that has not accepted it.
    pub async fn reconcile(&mut self) -> Result<usize, &'static str> {
        let hash = match self.served_hash().await {
            Ok(hash) => hash,
            Err(_) => {
                *self.status.write().await = json!({"status":"unavailable","error_code":"served_state_unavailable","content_sha256":null,"targets":self.targets.status()});
                return Err("served_state_unavailable");
            }
        };
        let result = self.targets.deliver(&hash).await;
        let status = if result.is_ok() { "ready" } else { "retrying" };
        *self.status.write().await = json!({"status":status,"content_sha256":hash,"checked_at":chrono::Utc::now(),"targets":self.targets.status()});
        result.map_err(|_| "delivery_incomplete")
    }
    pub async fn run(mut self, mut shutdown: tokio::sync::watch::Receiver<bool>) {
        let owner = self.service.owner.clone();
        loop {
            if *shutdown.borrow() {
                break;
            }
            tokio::select! {biased;
                _ = shutdown.changed() => break,
                result = self.reconcile() => {
                    if let Err(code) = result {
                        tracing::warn!(error_code = code, "Registry notification incomplete; retrying on next interval");
                    }
                }
            }
            tokio::select! {biased;
                _ = shutdown.changed() => break,
                _ = async {
                    match &owner {
                        Some(owner) => owner.publication_notified().await,
                        None => std::future::pending().await,
                    }
                } => {},
                _ = tokio::time::sleep(self.interval) => {},
            }
        }
        let mut status = self.status.write().await;
        status["status"] = json!("stopped");
    }
}
