//! What a registry tells about its region at `GET /health/regions`: how the synchronization with the
//! source goes, and how the publication. A registry without an owner only serves what is there, so
//! nothing is observed.
use crate::owner::Owner;
use axum::Router;
use sirius_core::region::Region as Name;
use sirius_http::{
    bearer::Tokens,
    health::regions::{self, Passes, Reason, Region},
};
use sirius_master_pipeline::status::Tally;
use std::sync::Arc;

/// Without `tokens` everybody may ask.
pub(crate) fn router(name: Name, owner: Option<Arc<Owner>>, tokens: Option<Tokens>) -> Router {
    let probe = move || {
        let owner = owner.clone();
        let region: sirius_core::future::BoxFuture<'static, Region> =
            Box::pin(async move { owner.as_deref().map(region).unwrap_or_default() });
        region
    };
    regions::router(vec![(name.name(), Arc::new(probe))], tokens)
}
fn region(owner: &Owner) -> Region {
    let tallies = owner.tallies();
    let publication = passes(tallies.publication);
    let mut region = Region::default();
    // The game is not known here. What this service is there for is the publication.
    region.succeeded(publication.last_success_at);
    if owner.has_source() {
        let sync = passes(tallies.sync);
        region.worker("master_sync", sync, Reason::MasterSyncFailing);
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
