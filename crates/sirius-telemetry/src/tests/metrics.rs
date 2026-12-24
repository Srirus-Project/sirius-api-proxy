//! The recorder, its text form and its installation.

use crate::metrics::{Error, Recorder};

const HISTOGRAMS: [(&str, &[f64]); 1] = [("sirius_fixture_seconds", &[0.5, 2.0])];

fn recorder() -> Recorder {
    Recorder::new("some-service", "1.2.3", &HISTOGRAMS).unwrap()
}
/// The samples without the comments, in the order of their names.
fn samples(text: &str) -> Vec<&str> {
    let lines = text.lines();
    let mut samples: Vec<_> = lines
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    samples.sort();
    samples
}
const BUILD: &str = r#"sirius_build_info{service="some-service",version="1.2.3"} 1"#;

#[test]
fn a_recorder_shows_the_build_and_what_was_written_to_it() {
    let recorder = recorder();
    let reader = recorder.reader();
    let text = reader.render();
    assert_eq!(samples(&text), [BUILD]);
    assert!(text.contains("# TYPE sirius_build_info gauge\n"), "{text}");
    assert!(text.contains("# HELP sirius_build_info The service"));

    recorder.record(|| {
        for region in ["jp", "hk", "hk"] {
            metrics::counter!("sirius_fixture_total", "region" => region).increment(1);
        }
        metrics::gauge!("sirius_fixture_open").set(0.0);
        metrics::histogram!("sirius_fixture_seconds").record(1.5);
        metrics::histogram!("sirius_fixture_seconds").record(0.25);
    });
    let text = reader.render();
    assert_eq!(
        samples(&text),
        [
            BUILD,
            "sirius_fixture_open 0",
            r#"sirius_fixture_seconds_bucket{le="+Inf"} 2"#,
            r#"sirius_fixture_seconds_bucket{le="0.5"} 1"#,
            r#"sirius_fixture_seconds_bucket{le="2"} 2"#,
            "sirius_fixture_seconds_count 2",
            "sirius_fixture_seconds_sum 1.75",
            r#"sirius_fixture_total{region="hk"} 2"#,
            r#"sirius_fixture_total{region="jp"} 1"#,
        ]
    );
    // Another scrape reads the same again.
    assert_eq!(samples(&reader.render()), samples(&text));
}

#[test]
fn a_retired_info_series_is_not_shown() {
    let recorder = recorder();
    recorder.record(|| {
        let version = |name| metrics::gauge!("sirius_fixture_info", "version" => name);
        version("one 0").set(1.0);
        version("one 0").set(0.0);
        version("two").set(1.0);
        metrics::gauge!("sirius_fixture_gone_info").set(-0.0);
        // Only the end of the name counts, and other metrics keep their zeros.
        metrics::counter!("sirius_fixture_info_total", "of" => "x_info").increment(0);
    });
    let text = recorder.reader().render();
    assert_eq!(
        samples(&text),
        [
            BUILD,
            r#"sirius_fixture_info_total{of="x_info"} 0"#,
            r#"sirius_fixture_info{version="two"} 1"#,
        ]
    );
    assert!(text.contains("# TYPE sirius_fixture_info gauge\n"));
}

/// The only test of this binary that installs one, because a process has one at most.
#[test]
fn the_first_installed_recorder_takes_what_the_process_writes() {
    let write = || metrics::counter!("sirius_fixture_process_total").increment(1);
    write();
    let first = recorder();
    let reader = first.reader();
    first.install().unwrap();
    write();
    std::thread::spawn(write).join().unwrap();
    let line = "sirius_fixture_process_total 2\n";
    assert!(reader.render().contains(line), "{}", reader.render());

    let second = recorder();
    let unused = second.reader();
    let error = second.install().unwrap_err();
    assert_eq!(error, Error::Installed);
    assert_eq!(
        error.to_string(),
        "the process already has a metrics recorder"
    );
    write();
    assert_eq!(samples(&unused.render()), [BUILD]);
}

#[test]
fn a_histogram_without_buckets_is_refused() {
    let refused = Recorder::new("some-service", "1.2.3", &[("sirius_fixture_seconds", &[])]);
    assert_eq!(refused.err(), Some(Error::Buckets));
}
