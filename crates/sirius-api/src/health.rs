//! What a region of the API tells about itself at `GET /health/regions`. Every value has its source in
//! the part that does the work; here is only which reason it gives.
use crate::RegionState;
use sirius_dispatch::control::Control;
use sirius_http::health::regions::{Passes, Reason, Region};
use sirius_master_pipeline::hub::Worker;

impl RegionState {
    /// `dispatcher` is that of the asset dispatcher of the region, if it has one.
    pub async fn health(&self, dispatcher: Option<&Control>) -> Region {
        let mut region = Region::default();
        self.game(&mut region).await;
        for (worker, tally) in self.hub.tallies() {
            let (name, reason) = match worker {
                Worker::Update => ("master_update", Reason::MasterUpdateFailing),
                Worker::Sync => ("master_sync", Reason::MasterSyncFailing),
                Worker::Git => ("master_git", Reason::MasterPublicationFailing),
                Worker::Database => ("master_database", Reason::MasterPublicationFailing),
            };
            let passes = Passes {
                consecutive_failures: tally.consecutive_failures,
                last_success_at: tally.last_success_at,
            };
            region.worker(name, passes, reason);
        }
        if let Some(dispatcher) = dispatcher {
            dispatch(&mut region, dispatcher);
        }
        region
    }
    async fn game(&self, region: &mut Region) {
        let game = self.client.health().await;
        region.succeeded(game.last_success_at);
        if game.called {
            region.observed();
        }
        if game.maintenance {
            region.under_maintenance();
        }
        for (present, reason) in [
            (game.client_outdated, Reason::ClientUpdateRequired),
            (game.no_account, Reason::NoAvailableAccount),
            (game.game_path_open, Reason::GamePathOpen),
            (game.sdk_path_open, Reason::SdkPathOpen),
            (
                game.cdn_credential_unapproved,
                Reason::CdnCredentialUnapproved,
            ),
        ] {
            if present {
                region.degraded(reason);
            }
        }
    }
}
/// Beside failed cycles there are two states that no later cycle ends: a delivery that has failed for
/// good, and a worker that has given up.
fn dispatch(region: &mut Region, dispatcher: &Control) {
    let status = dispatcher.status();
    let reason = Reason::AssetDispatchFailing;
    let passes = Passes {
        consecutive_failures: status.progress.consecutive_failures,
        last_success_at: status.progress.last_success_at,
    };
    region.worker("asset_dispatch", passes, reason);
    if status.progress.given_up > 0 || status.broken() {
        region.degraded(reason);
    }
}
