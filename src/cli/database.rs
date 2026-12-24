//! `master-db-import` and `master-db-migrate`: copy installed snapshots into PostgreSQL, from a
//! configuration file of their own.
use super::{print, Outcome};
use crate::config::read_import;
use sirius_master_db::Import;
use std::{error::Error, path::Path};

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
    Ok(read_import(Path::new(file))?)
}
