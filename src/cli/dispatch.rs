//! `asset-dispatch-*`: offline recovery of the state directory of the asset dispatcher. It belongs to
//! one process at a time, so the service has to be stopped first.
use super::{print, Outcome};
use sirius_dispatch::outbox::Outbox;
use std::{error::Error, path::Path};

const USAGE: &str = "usage: sirius-api-proxy asset-dispatch-status STATE_DIRECTORY | asset-dispatch-adopt STATE_DIRECTORY DISPATCH_KEY JOB_UUID | asset-dispatch-archive STATE_DIRECTORY DISPATCH_KEY JOB_UUID | asset-dispatch-entry STATE_DIRECTORY DISPATCH_KEY";

pub fn status(args: &[&str]) -> Outcome {
    let [directory] = args else {
        return Err(USAGE.into());
    };
    print(open(directory)?.entries())
}

pub fn adopt(args: &[&str]) -> Outcome {
    let [directory, key, job] = *args else {
        return Err(USAGE.into());
    };
    let mut outbox = open(directory)?;
    outbox.adopt(key, job)?;
    print(&outbox.entries().get(key))
}

pub fn archive(args: &[&str]) -> Outcome {
    let [directory, key, job] = args else {
        return Err(USAGE.into());
    };
    print(&open(directory)?.archive_completed(key, job)?)
}

/// Also finds an entry that is archived.
pub fn entry(args: &[&str]) -> Outcome {
    let [directory, key] = *args else {
        return Err(USAGE.into());
    };
    let outbox = open(directory)?;
    let archived = outbox.archived(key)?;
    print(&outbox.entries().get(key).or(archived.as_ref()))
}

fn open(directory: &str) -> Result<Outbox, Box<dyn Error>> {
    let directory = Path::new(directory);
    // Opening would create it.
    if !directory.join("outbox.json").is_file() {
        return Err("existing asset dispatch state is required".into());
    }
    Ok(Outbox::open(directory, 100_000)?)
}
