//! The recorder for the metrics of the process and their text form for Prometheus.
//!
//! The crates write through the macros of `metrics`, and the names and labels stay with the code that
//! writes them. Without a recorder these macros do nothing, so a service that shows no metrics and the
//! one-shot commands need none.
use metrics_exporter_prometheus::{
    Matcher, PrometheusBuilder, PrometheusHandle, PrometheusRecorder,
};
use std::{thread, time::Duration};

/// The media type of [`Reader::render`].
pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";
/// Names the program: always 1, with the service and its version as labels.
const BUILD_INFO: &str = "sirius_build_info";
/// How long the samples of the histograms are kept one by one before they are added up.
const UPKEEP: Duration = Duration::from_secs(5);

/// The name of a histogram and the upper bounds of its buckets.
pub type Buckets<'a> = (&'a str, &'a [f64]);

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Error {
    #[error("a histogram needs at least one bucket")]
    Buckets,
    #[error("the process already has a metrics recorder")]
    Installed,
    #[error("the thread of the metrics recorder cannot be started")]
    Thread,
}

/// Keeps the metrics. Nothing is written to it before [`Recorder::install`].
pub struct Recorder(PrometheusRecorder);
impl Recorder {
    /// `service` and `version` are what `sirius_build_info` shows. A histogram that has no buckets here
    /// is written as a summary.
    pub fn new(
        service: &'static str,
        version: &'static str,
        buckets: &[Buckets<'_>],
    ) -> Result<Self, Error> {
        let mut builder = PrometheusBuilder::new();
        for (name, bounds) in buckets {
            builder = builder
                .set_buckets_for_metric(Matcher::Full((*name).to_owned()), bounds)
                .map_err(|_| Error::Buckets)?;
        }
        let recorder = builder.build_recorder();
        metrics::with_local_recorder(&recorder, || {
            metrics::describe_gauge!(BUILD_INFO, "The service and its version; always 1.");
            metrics::gauge!(BUILD_INFO, "service" => service, "version" => version).set(1.0);
        });
        Ok(Self(recorder))
    }
    /// Reads this recorder, before and after its installation.
    pub fn reader(&self) -> Reader {
        Reader(self.0.handle())
    }
    /// Makes this the recorder of the whole process, which works once. A thread that ends with the
    /// process bounds its memory, also when nobody asks for the metrics.
    pub fn install(self) -> Result<(), Error> {
        let handle = self.0.handle();
        metrics::set_global_recorder(self.0).map_err(|_| Error::Installed)?;
        let upkeep = move || loop {
            thread::sleep(UPKEEP);
            handle.run_upkeep();
        };
        thread::Builder::new()
            .name("metrics-upkeep".into())
            .spawn(upkeep)
            .map_err(|_| Error::Thread)?;
        Ok(())
    }
    /// Takes what `work` writes on this thread, without an installation.
    #[cfg(any(test, feature = "test-support"))]
    pub fn record<T>(&self, work: impl FnOnce() -> T) -> T {
        metrics::with_local_recorder(&self.0, work)
    }
}

/// Reads the metrics that a [`Recorder`] keeps.
#[derive(Clone)]
pub struct Reader(PrometheusHandle);
impl Reader {
    /// All metrics as text of the type [`CONTENT_TYPE`].
    pub fn render(&self) -> String {
        without_retired(&self.0.render())
    }
}

/// Leaves out the samples of `_info` metrics that are 0. Such a metric describes the present with its
/// labels and has the value 1. The recorder cannot forget a series, so whoever writes one sets the
/// series of the past to 0.
fn without_retired(text: &str) -> String {
    let lines = text.split_inclusive('\n');
    lines.filter(|line| !retired(line.trim_end())).collect()
}
fn retired(line: &str) -> bool {
    let name = line.split(['{', ' ']).next().unwrap_or_default();
    name.ends_with("_info") && matches!(line.rsplit_once(' '), Some((_, "0" | "-0")))
}
