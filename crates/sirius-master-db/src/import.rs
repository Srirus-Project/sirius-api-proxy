//! The settings file of the one-time commands `master-db-import` and `master-db-migrate`.

use crate::Config;
use serde::Deserialize;
use sirius_core::scope::Scope;
use std::path::PathBuf;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Import {
    pub source: PathBuf,
    #[serde(deserialize_with = "sirius_core::scope::config_scope")]
    pub scope: Scope,
    pub database: Config,
}
