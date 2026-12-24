//! `master-db-import` and `master-db-migrate`: copy installed snapshots into PostgreSQL, from a
//! configuration file of their own.
use super::{print, Outcome};
use crate::config::warn_deprecated_alias;
use sirius_master_db::Import;
use std::{error::Error, fs::File, io::Read};

const MAX_CONFIG: u64 = 65_536;

pub async fn import(args: &[&str]) -> Outcome {
    let import = read(args)?;
    let receipt = sirius_master_db::publish(&import.database, &import.source, import.scope).await?;
    // Through a `Value`, which sorts the keys.
    print(&serde_json::to_value(receipt)?)
}

pub async fn migrate(args: &[&str]) -> Outcome {
    let import = read(args)?;
    let receipt =
        sirius_master_db::migrate_history(&import.database, &import.source, import.scope).await?;
    print(&serde_json::to_value(receipt)?)
}

fn read(args: &[&str]) -> Result<Import, Box<dyn Error>> {
    let [file] = args else {
        return Err(
            "usage: sirius-api-proxy master-db-import|master-db-migrate DATABASE_CONFIG".into(),
        );
    };
    let mut bytes = Vec::new();
    File::open(file)
        .map_err(|_| "database configuration unavailable")?
        .take(MAX_CONFIG + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "database configuration unavailable")?;
    if bytes.len() as u64 > MAX_CONFIG {
        return Err("database configuration too large".into());
    }
    let import = yaml_serde::from_slice(&bytes).map_err(|_| "invalid database configuration")?;
    warn_deprecated_alias();
    Ok(import)
}
