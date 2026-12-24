//! Standalone owner synchronization and optional transactional database publication.
use crate::{error::AppError, master_database as db, master_sync};
use serde::Deserialize;
use serde_json::{json, Value};
use sirius_core::scope::Scope;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::{Notify, RwLock};
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub source: Option<master_sync::Config>,
    /// Local-only reconciliation interval; rejected when a source is configured.
    pub local_interval_seconds: Option<u64>,
    pub internal_token_env: String,
    /// Required for PostgreSQL; file backends use their serving directory.
    pub staging_directory: Option<PathBuf>,
    /// Retention of the directory this owner writes (the files backend directory or
    /// `staging_directory`). Requires `source`: only synchronization writes snapshots here.
    #[serde(default)]
    pub retention: Option<crate::master_registry::Retention>,
}
impl Config {
    pub fn validate(&self) -> Result<(), AppError> {
        if self.source.is_some() && self.local_interval_seconds.is_some() {
            return Err(AppError::Config(
                "local interval requires a local-only registry publisher",
            ));
        }
        if !(60..=86400).contains(&self.interval_seconds()) {
            return Err(AppError::Config("invalid registry publication interval"));
        }
        if self
            .retention
            .is_some_and(|r| self.source.is_none() || !r.valid())
        {
            return Err(AppError::Config(
                "registry owner retention requires a source and keep_snapshots 2..10000",
            ));
        }
        Ok(())
    }
    fn interval_seconds(&self) -> u64 {
        match &self.source {
            Some(source) => source.interval_seconds,
            None => self.local_interval_seconds.unwrap_or(300),
        }
    }
}
/// What a [`Worker`] is built from.
pub struct Settings {
    pub policy: Config,
    pub scope: Scope,
    /// Where the snapshots are installed: the served ones, or the staged ones of `database`.
    pub directory: PathBuf,
    pub database: Option<db::Config>,
    /// What `policy.source` accepts for reading.
    pub source_token: Option<String>,
}
pub struct Worker {
    sync: Option<Arc<master_sync::Syncer>>,
    scope: Scope,
    directory: PathBuf,
    database: Option<db::Config>,
    interval: Duration,
    wake: Notify,
    published: Notify,
    pending: std::sync::atomic::AtomicU8,
    status: RwLock<Value>,
}
impl Worker {
    pub fn new(settings: Settings) -> Result<Arc<Self>, AppError> {
        let Settings {
            policy,
            scope,
            directory,
            database,
            source_token,
        } = settings;
        policy.validate()?;
        let interval = policy.interval_seconds();
        let sync = policy
            .source
            .map(|source| {
                let settings = master_sync::Settings {
                    token: source_token.ok_or(AppError::Config("invalid Master owner token"))?,
                    policy: source,
                    scope: scope.clone(),
                    directory: directory.clone(),
                    retention: policy.retention,
                };
                master_sync::Syncer::new(settings, None)
            })
            .transpose()?;
        if directory.as_os_str().is_empty() {
            return Err(AppError::Config(
                "registry publication directory is required",
            ));
        }
        Ok(Arc::new(Self {
            sync,
            scope,
            directory,
            database,
            interval: Duration::from_secs(interval),
            wake: Notify::new(),
            published: Notify::new(),
            pending: std::sync::atomic::AtomicU8::new(0),
            status: RwLock::new(json!({"status":"pending","last_success":null})),
        }))
    }
    pub fn has_source(&self) -> bool {
        self.sync.is_some()
    }
    pub fn refresh(&self) {
        self.pending
            .fetch_or(1, std::sync::atomic::Ordering::Release);
        self.wake.notify_one();
    }
    pub fn publish_local(&self) {
        self.pending
            .fetch_or(2, std::sync::atomic::Ordering::Release);
        self.wake.notify_one();
    }
    pub fn hint(&self, hint: &master_sync::UpdateHint) -> Result<(), AppError> {
        if !self.has_source() {
            return Err(AppError::NotFound);
        }
        if hint.scope != self.scope || !sirius_core::digest::hash_valid(&hint.content_sha256) {
            return Err(AppError::InvalidRequest);
        }
        self.refresh();
        Ok(())
    }
    /// Wakes the outbound notifier after a successful reconciliation. The notifier
    /// still reads the served backend, so a wake never announces unpublished content.
    pub(crate) async fn publication_notified(&self) {
        self.published.notified().await;
    }
    pub async fn status(&self) -> Value {
        self.status.read().await.clone()
    }
    async fn update(&self, pull: bool) -> Result<Value, &'static str> {
        let result = if pull {
            match &self.sync {
                Some(sync) => Some(sync.update_once().await.map_err(|_| "owner_sync_failed")?),
                None => None,
            }
        } else {
            None
        };
        let local = if self.database.is_none() {
            Some(
                db::verify_current(&self.directory, self.scope.clone())
                    .await
                    .map_err(|_| "local_verification_failed")?,
            )
        } else {
            None
        };
        let publication = if let Some(database) = &self.database {
            Some(
                db::publish(database, &self.directory, self.scope.clone())
                    .await
                    .map_err(|_| "database_publish_failed")?,
            )
        } else {
            None
        };
        Ok(json!({"sync":result,"database":publication,"local":local}))
    }
    pub async fn run(self: Arc<Self>, mut shutdown: tokio::sync::watch::Receiver<bool>) {
        let mut last_success = Value::Null;
        let mut pull = true;
        loop {
            if *shutdown.borrow() {
                break;
            }
            *self.status.write().await = json!({"status":"running","last_success":last_success});
            tokio::select! {biased;
                _=shutdown.changed()=>break,
                result=self.update(pull)=>{
                    match result{
                        Ok(receipt)=>{
                            last_success=json!({"completed_at":chrono::Utc::now(),"receipt":receipt});
                            *self.status.write().await=json!({"status":"ready","last_success":last_success});
                            self.published.notify_one();
                        },
                        Err(code)=>{
                            *self.status.write().await=json!({"status":"failed","error_code":code,"last_success":last_success});
                            tracing::warn!(error_code=code,"Registry owner update failed; published data retained");
                        }
                    }
                }
            }
            pull = tokio::select! {biased;
                _=shutdown.changed()=>break,
                _=self.wake.notified()=>{
                    let pending=self.pending.swap(0,std::sync::atomic::Ordering::AcqRel);
                    if pending&2!=0 {
                        // Local publication is independent of source reachability. If both
                        // were requested, reconcile the source in the following iteration.
                        if pending&1!=0{self.refresh();}
                        false
                    }else{true}
                },
                _=tokio::time::sleep(self.interval)=>true
            };
        }
        *self.status.write().await = json!({"status":"stopped","last_success":last_success});
    }
}
