//! What code writes through the macros of `metrics`.

use metrics::LocalRecorderGuard;
use metrics_exporter_prometheus::{PrometheusBuilder, PrometheusHandle};

/// Takes what this thread writes until it is dropped. That is everything in a test whose runtime has
/// one thread, apart from work for blocking threads.
pub struct Metrics {
    written: PrometheusHandle,
    _local: LocalRecorderGuard<'static>,
}
impl Metrics {
    pub fn collect() -> Self {
        // With buckets the text tells which metrics are histograms.
        let builder = PrometheusBuilder::new().set_buckets(&[1.0]).unwrap();
        // The guard borrows the recorder. A test may keep it until its process ends.
        let recorder = Box::leak(Box::new(builder.build_recorder()));
        Self {
            written: recorder.handle(),
            _local: metrics::set_default_local_recorder(recorder),
        }
    }
    /// The samples of the metrics whose names begin with `prefix`, sorted, as `name{labels} value`. The
    /// order of the labels is that of the code. A histogram has only its `_count`, because no test can
    /// know a time.
    pub fn samples(&self, prefix: &str) -> Vec<String> {
        let text = self.written.render();
        let samples = text.lines().filter(|line| {
            let name = line.split(['{', ' ']).next().unwrap_or_default();
            let timed = name.ends_with("_bucket") || name.ends_with("_sum");
            line.starts_with(prefix) && !timed && !matches!(name, "" | "#")
        });
        let mut samples: Vec<_> = samples.map(str::to_owned).collect();
        samples.sort();
        samples
    }
    /// The one sample of `series`, which is a name with all its labels.
    #[track_caller]
    pub fn value(&self, series: &str) -> f64 {
        let text = self.written.render();
        let values = text
            .lines()
            .filter_map(|line| line.strip_prefix(series)?.strip_prefix(' '));
        let values: Vec<_> = values.collect();
        assert_eq!(values.len(), 1, "{series} in {text}");
        values[0].parse().unwrap()
    }
    /// The names of the histograms, sorted. A recorder needs the buckets of each.
    pub fn histograms(&self) -> Vec<String> {
        let text = self.written.render();
        let names = text
            .lines()
            .filter_map(|line| line.strip_prefix("# TYPE ")?.strip_suffix(" histogram"));
        let mut names: Vec<_> = names.map(str::to_owned).collect();
        names.sort();
        names
    }
}

#[cfg(test)]
mod tests {
    use super::Metrics;

    #[test]
    fn metrics_are_those_of_one_thread_from_the_beginning_to_the_drop() {
        let write = || {
            metrics::counter!("fixture_total", "of" => "b").increment(1);
            metrics::counter!("fixture_total", "of" => "a").increment(2);
            metrics::histogram!("fixture_seconds").record(0.5);
            metrics::gauge!("other").set(3.0);
        };
        write();
        let metrics = Metrics::collect();
        assert_eq!(metrics.samples(""), [""; 0]);
        write();
        std::thread::spawn(write).join().unwrap();
        assert_eq!(
            metrics.samples("fixture_"),
            [
                "fixture_seconds_count 1",
                r#"fixture_total{of="a"} 2"#,
                r#"fixture_total{of="b"} 1"#,
            ]
        );
        assert_eq!(metrics.value(r#"fixture_total{of="a"}"#), 2.0);
        assert_eq!(metrics.histograms(), ["fixture_seconds"]);
        drop(metrics);
        write();
        assert_eq!(Metrics::collect().samples(""), [""; 0]);
    }
}
