//! `master-update`, `master-sync` and `master-import`: one new snapshot in the Master directory, from
//! the CDN, from the owner of the data or from downloaded files.
use super::{print, Outcome, USAGE};
use crate::{
    assembly::{for_command, master_updater},
    config,
    master_sync::Syncer,
    region::warn_deprecated_alias,
};
use sirius_core::region::Region;
use sirius_master::{
    decoder::{key_from_hex, MasterDecoder},
    import::import_directory_for_region,
};
use std::{error::Error, path::Path};

pub async fn update() -> Outcome {
    let deployment = config::read()?;
    let config = deployment.single()?;
    let (client, region) = for_command(config)?;
    if config.master_update.is_none() {
        return Err("master_update configuration is required".into());
    }
    let updater = master_updater(config, client, region.hub().clone())?;
    println!("{}", updater.update_once().await?);
    Ok(())
}

pub async fn sync() -> Outcome {
    let deployment = config::read()?;
    let config = deployment.single()?;
    let (_client, region) = for_command(config)?;
    let syncer = Syncer::new(config.sync_settings()?, Some(region.hub().clone()))?;
    println!("{}", syncer.update_once().await?);
    Ok(())
}

pub fn import(args: &[&str]) -> Outcome {
    let [source, output, options @ ..] = args else {
        return Err(USAGE.into());
    };
    let mut resource_version = None;
    let mut region = None;
    for option in options.chunks(2) {
        let (slot, value) = match *option {
            ["--resource-version", value] => (&mut resource_version, value),
            ["--region", value] => (&mut region, value),
            _ => return Err(USAGE.into()),
        };
        if slot.replace(value).is_some() {
            return Err(USAGE.into());
        }
    }
    // Without --region the import is recorded as JP, as before 1.2.1.
    let region = match region {
        None => Region::Jp,
        Some(name) => Region::from_config_name(name)
            .filter(|r| r.master_supported())
            .ok_or("--region must be jp, hk, en or kr")?,
    };
    warn_deprecated_alias();
    let key = secret_bytes("SIRIUS_MASTER_KEY_HEX")?;
    let iv = secret_bytes("SIRIUS_MASTER_IV_HEX")?;
    let receipt = import_directory_for_region(
        Path::new(source),
        Path::new(output),
        &MasterDecoder::new(&key, iv),
        resource_version,
        region,
    )
    .map_err(|error| error.to_string())?;
    print(&receipt)
}
/// The key and the IV of the encrypted files are never arguments: other users could see those.
fn secret_bytes(variable: &str) -> Result<[u8; 32], Box<dyn Error>> {
    let text = std::env::var(variable).map_err(|_| format!("{variable} is missing"))?;
    Ok(key_from_hex(&text)?)
}
