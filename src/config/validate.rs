//! What a region may look like, judged by its text alone: no variable is read. The first fault
//! found is the one reported, so the order of the checks is part of what an operator sees.
use super::{credentials, Config};
use sirius_core::error::AppError;
use sirius_global_sdk::OriginPolicy;
use sirius_http::{access_log, listener::TlsConfig, metrics};

impl Config {
    pub fn validate(&self) -> Result<(), AppError> {
        self.validate_nodes_and_clients()?;
        process_sections(
            self.logging.as_ref(),
            self.tls.as_ref(),
            self.access_log.as_ref(),
            self.metrics.as_ref(),
        )?;
        self.validate_publication()?;
        let game = self.game_settings();
        game.validate_accounts_and_calls(OriginPolicy::Official)?;
        self.validate_update()?;
        game.validate_services()
    }
    fn validate_nodes_and_clients(&self) -> Result<(), AppError> {
        credentials::peer_reference(self)?;
        if let Some(routing) = &self.node_routing {
            routing.validate(self.region)?;
        }
        if let Some(auth) = &self.client_auth {
            auth.validate()?;
            credentials::client_references(self, auth)?;
        }
        if let Some(dispatch) = &self.asset_dispatch {
            dispatch.validate()?;
        }
        Ok(())
    }
    /// Everything that takes Master data from another service or passes it on.
    fn validate_publication(&self) -> Result<(), AppError> {
        let directory = self.master_directory.as_deref();
        if let Some(database) = &self.master_database {
            database.validate(self.region, directory)?;
        }
        if let Some(git) = &self.master_git {
            git.validate(self.region, directory)?;
        }
        if let Some(notify) = &self.master_notify {
            notify.validate(&self.scope(), directory)?;
        }
        let writable = directory.is_some_and(|p| !p.as_os_str().is_empty());
        if let Some(sync) = &self.master_sync {
            sync.validate()?;
            if self.master_update.is_some() || !writable {
                return Err(AppError::Config("Master owner synchronization requires an output directory and excludes CDN updating"));
            }
        }
        if let Some(retention) = &self.master_retention {
            // Without a writer in this process the field would parse yet never apply.
            if !retention.valid()
                || !writable
                || (self.master_update.is_none() && self.master_sync.is_none())
            {
                return Err(AppError::Config("Master retention requires master_directory, master_update or master_sync, and keep_snapshots 2..10000"));
            }
        }
        Ok(())
    }
    fn validate_update(&self) -> Result<(), AppError> {
        if !self.region.master_supported()
            && (self.master_update.is_some() || self.master_directory.is_some())
        {
            return Err(AppError::Config(
                "automatic Master storage is not available for this region",
            ));
        }
        match &self.master_update {
            Some(update) => update.validate(
                self.region,
                self.master_directory.as_deref(),
                self.has_cdn_credential(),
            ),
            None => Ok(()),
        }
    }
}
/// The sections that a process has once, also when it serves several regions.
pub(super) fn process_sections(
    logging: Option<&sirius_telemetry::Config>,
    tls: Option<&TlsConfig>,
    access_log: Option<&access_log::Config>,
    metrics: Option<&metrics::Config>,
) -> Result<(), AppError> {
    if let Some(log) = logging {
        log.validate()
            .map_err(|_| AppError::Config("invalid application logging configuration"))?;
    }
    if let Some(tls) = tls {
        tls.validate()
            .map_err(|_| AppError::Config("invalid listener TLS configuration"))?;
    }
    if let Some(log) = access_log {
        log.validate()
            .map_err(|_| AppError::Config("invalid access log configuration"))?;
    }
    if let Some(metrics) = metrics {
        metrics.validate()?;
    }
    Ok(())
}
