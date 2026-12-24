//! The loop in which every worker runs: a pass at the start, then one after each wake-up and at the
//! latest after the interval, until the service stops.
//!
//! Every stage has a task of its own and none waits for another one, so a remote that hangs holds up
//! nobody else.

use std::{future::Future, time::Duration};
use tokio::{sync::watch, time::sleep};

/// Something that follows a source. It reads that source and renders its own status; what the stages
/// have in common is only when they work.
pub(crate) trait PublicationStage: Send {
    /// Compares the source with what was carried over before and carries over the difference. A
    /// failure ends in the status and the log of the stage, because the next pass is its retry.
    fn pass(&mut self) -> impl Future<Output = ()> + Send;

    /// Waits for a reason to start the next pass before its time. What arrives during a pass has to
    /// be remembered. A stage without this follows only its interval.
    fn woken(&self) -> impl Future<Output = ()> + Send {
        std::future::pending()
    }

    /// Follows the last pass, also one that the stop cut short.
    fn stopped(&mut self) {}
}

/// Runs `stage` until `stop` is true or its sender is gone. A stop drops the pass that is running, so
/// a stage must not lose anything at an `await`.
pub(crate) async fn reconcile(
    mut stage: impl PublicationStage,
    interval: Duration,
    mut stop: watch::Receiver<bool>,
) {
    while !*stop.borrow() {
        tokio::select! {
            biased;
            _ = stop.changed() => break,
            () = stage.pass() => {}
        }
        tokio::select! {
            biased;
            _ = stop.changed() => break,
            () = stage.woken() => {}
            () = sleep(interval) => {}
        }
    }
    stage.stopped();
}
