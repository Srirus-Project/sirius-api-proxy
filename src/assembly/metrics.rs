//! The metrics of a service: the recorder of its process and what one scrape does.
use crate::config::VERSION;
use sirius_core::error::AppError;
use sirius_http::metrics::Scrape;
use sirius_telemetry::metrics::{Buckets, Error, Reader, Recorder};
use std::sync::Arc;

/// Every histogram that the crates write, with the upper bounds of its buckets.
const HISTOGRAMS: [Buckets<'static>; 0] = [];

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
/// What a scrape answers. A value that changes without an event, such as an age or the state of a
/// file, is written here before the text is made.
pub(super) fn scrape(reader: Reader) -> Scrape {
    Arc::new(move || {
        let reader = reader.clone();
        Box::pin(async move { reader.render() })
    })
}
fn refused(error: Error) -> AppError {
    AppError::Config(match error {
        Error::Buckets => "a histogram of the metrics has no buckets",
        Error::Installed => "the metrics of this process are collected already",
        Error::Thread => "the metrics cannot be collected",
    })
}
