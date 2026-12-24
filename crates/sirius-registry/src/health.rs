//! What a registry tells about its region at `GET /health/regions`: how the synchronization with the
//! source goes, and how the publication. A registry without an owner only serves what is there, so
//! nothing is observed.
use crate::owner::Owner;
use sirius_internal::health::{Passes, Probe, Reason, Region};
use sirius_master_pipeline::{hub::Worker, status::Tally};
use std::sync::Arc;

pub(crate) fn probe(owner: Option<Arc<Owner>>) -> Probe {
    Arc::new(move || {
        let owner = owner.clone();
        Box::pin(async move { owner.as_deref().map(region).unwrap_or_default() })
    })
}
fn region(owner: &Owner) -> Region {
    let tallies = owner.tallies();
    let publication = passes(tallies.publication);
    let mut region = Region::default();
    // The game is not known here. What this service is there for is the publication.
    region.succeeded(publication.last_success_at);
    if owner.has_source() {
        let sync = passes(tallies.sync);
        region.worker(Worker::Sync.name(), sync, Reason::MasterSyncFailing);
    }
    let reason = Reason::MasterPublicationFailing;
    region.worker("master_publication", publication, reason);
    region
}
fn passes(tally: Tally) -> Passes {
    Passes {
        consecutive_failures: tally.consecutive_failures,
        last_success_at: tally.last_success_at,
    }
}
