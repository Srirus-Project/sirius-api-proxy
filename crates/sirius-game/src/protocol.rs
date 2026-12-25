//! The protocol bundle that the calls are encoded and decoded with.
use crate::settings::GameSettings;
use chrono::Utc;
use sirius_core::{error::AppError, family::Family};
use sirius_protocol::{compatible, ProtocolBundle, ProtocolStatus};
use std::{
    path::PathBuf,
    sync::{Arc, RwLock},
};

/// A call takes the active bundle once and keeps it to its end.
pub(crate) struct Protocol {
    directory: PathBuf,
    family: Family,
    active: RwLock<Arc<ProtocolBundle>>,
}
impl Protocol {
    pub(crate) fn load(settings: &GameSettings) -> Result<Self, AppError> {
        let family = settings.region.family();
        let bundle = ProtocolBundle::load(&settings.protocol_directory)?;
        bundle.expect_family(family)?;
        Ok(Self {
            directory: settings.protocol_directory.clone(),
            family,
            active: RwLock::new(Arc::new(bundle)),
        })
    }
    pub(crate) fn active(&self) -> Result<Arc<ProtocolBundle>, AppError> {
        let active = self.active.read();
        Ok(active.map_err(|_| AppError::ProtocolDefinition)?.clone())
    }
    pub(crate) fn status(&self) -> Result<ProtocolStatus, AppError> {
        Ok(self.active()?.status.clone())
    }
    /// The bundle that is in the directory now.
    pub(crate) async fn read_again(&self) -> Result<ProtocolBundle, AppError> {
        let directory = self.directory.clone();
        let loading = tokio::task::spawn_blocking(move || ProtocolBundle::load(&directory));
        let loaded = loading.await.map_err(|_| AppError::ProtocolDefinition)?;
        Ok(loaded?)
    }
    /// The next generation with the content of `candidate`, if that may follow the active bundle.
    /// None if it is the same.
    pub(crate) fn successor(
        &self,
        mut candidate: ProtocolBundle,
    ) -> Result<Option<ProtocolBundle>, AppError> {
        let current = self.active()?;
        candidate.expect_family(self.family)?;
        if current.status.sha256 == candidate.status.sha256 {
            return Ok(None);
        }
        compatible(&current.pool, &candidate.pool)?;
        let next = current.status.generation.checked_add(1);
        candidate.status.generation = next.ok_or(AppError::ProtocolDefinition)?;
        candidate.status.loaded_at = Utc::now();
        Ok(Some(candidate))
    }
    pub(crate) fn activate(&self, bundle: ProtocolBundle) -> Result<(), AppError> {
        let active = self.active.write();
        *active.map_err(|_| AppError::ProtocolDefinition)? = Arc::new(bundle);
        Ok(())
    }
}
