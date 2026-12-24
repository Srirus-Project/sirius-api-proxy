//! The metrics of a service: the recorder of its process and what one scrape does.
use crate::config::VERSION;
use sirius_api::RegionState;
use sirius_core::{error::AppError, future::BoxFuture};
use sirius_http::metrics::Scrape;
use sirius_telemetry::metrics::{Buckets, Error, Reader, Recorder};
use std::sync::Arc;

/// Every histogram that the crates write, with the upper bounds of its buckets.
const HISTOGRAMS: [Buckets<'static>; 6] = [
    sirius_game::metrics::REQUEST_DURATION,
    sirius_game::metrics::LOGIN_DURATION,
    sirius_game::metrics::LOCK_WAIT,
    sirius_routing::metrics::REQUEST_DURATION,
    sirius_master_pipeline::metrics::RUN_DURATION,
    sirius_dispatch::metrics::RUN_DURATION,
];

/// Makes a recorder that of the process, as [`Recorder::install`] does. That works once, so a test that
/// builds one service after the other brings something else.
pub(crate) type Install = fn(Recorder) -> Result<(), Error>;

/// The recorder for `service`, ready before any part is built that could write to it.
pub(super) fn record(service: &'static str, install: Install) -> Result<Reader, AppError> {
    let recorder = Recorder::new(service, VERSION, &HISTOGRAMS).map_err(refused)?;
    let reader = recorder.reader();
    install(recorder).map_err(refused)?;
    Ok(reader)
}
/// Writes values that change without an event, such as an age or the state of a file.
pub(super) type Refresh = Box<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

/// The values of one region.
pub(super) fn refresh_region(state: RegionState) -> Refresh {
    let state = Arc::new(state);
    Box::new(move || {
        let state = state.clone();
        Box::pin(async move { state.record_metrics() })
    })
}
/// What a scrape answers: everything as it is after `refreshes`.
pub(super) fn scrape(reader: Reader, refreshes: Vec<Refresh>) -> Scrape {
    let refreshes: Arc<[Refresh]> = refreshes.into();
    Arc::new(move || {
        let (reader, refreshes) = (reader.clone(), refreshes.clone());
        Box::pin(async move {
            for refresh in &*refreshes {
                refresh().await;
            }
            reader.render()
        })
    })
}
fn refused(error: Error) -> AppError {
    AppError::Config(match error {
        Error::Buckets => "a histogram of the metrics has no buckets",
        Error::Installed => "the metrics of this process are collected already",
        Error::Thread => "the metrics cannot be collected",
    })
}
