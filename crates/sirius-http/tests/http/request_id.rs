//! The request and the region that a line of the application log belongs to.

use super::{access_log_config, AccessRecord};
use axum::{body::Body, http::Request, routing::get, Router};
use serde_json::Value;
use sirius_http::{access_log::AccessLog, endpoints::Routes};
use sirius_telemetry::sink::{Format, Output, Rotation};
use std::path::Path;
use tower::ServiceExt;

/// Handlers that write to the application log, also in another task.
fn service(log: Option<&AccessLog>) -> Router {
    use tracing::Instrument;
    let event = || async { tracing::info!(target: "sirius_http::fixture", "handled") };
    let task = move || async move { tokio::spawn(event().in_current_span()).await.unwrap() };
    let region = |name| {
        let path = format!("/{name}/players/{{id}}");
        public(Router::new().route(&path, get(event))).in_region(name)
    };
    let routes = public(Router::new().route("/task", get(task)));
    let routes = routes.merge(region("jp")).merge(region("hk"));
    let anywhere = ([127, 0, 0, 1], 0).into();
    routes.at(anywhere, None, log).0.router
}
fn public(public: Router) -> Routes {
    Routes {
        public,
        ..Default::default()
    }
}
/// Sends the requests and returns their `x-request-id` headers and the fields of all events.
async fn requests(
    app: Router,
    paths: &[&str],
    directory: &Path,
) -> (Vec<Option<String>>, Vec<Value>) {
    let path = directory.join("application.log");
    let config = sirius_telemetry::Config {
        format: Format::Json,
        output: Output::File {
            path: path.clone(),
            rotation: Rotation::Never,
            max_files: 1,
        },
        ..Default::default()
    };
    let (subscriber, guard) = config.subscriber().unwrap();
    let default = tracing::subscriber::set_default(subscriber);
    // Without a second dispatcher a parallel test without a subscriber could switch the callsites off.
    let second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::new());
    let mut ids = Vec::new();
    for path in paths {
        let request = Request::get(*path).header("x-request-id", "of-the-caller");
        let request = request.body(Body::empty()).unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let id = response.headers().get("x-request-id");
        ids.push(id.map(|id| id.to_str().unwrap().to_owned()));
    }
    drop((default, second, guard));
    let text = std::fs::read_to_string(path).unwrap();
    assert!(!text.contains("of-the-caller") && !text.contains("private"));
    let lines = text.lines().map(|line| serde_json::from_str(line).unwrap());
    let fields = lines.map(|mut line: Value| line["fields"].take());
    (ids, fields.collect())
}

const PATHS: [&str; 4] = [
    "/jp/players/private-1?token=private-2",
    "/hk/players/private-3",
    "/task",
    "/private-4",
];

#[tokio::test]
async fn every_event_of_a_request_has_its_identity_without_an_access_log() {
    let directory = tempfile::tempdir().unwrap();
    let (ids, events) = requests(service(None), &PATHS, directory.path()).await;
    // The answers are those of a service without this layer.
    assert_eq!(ids, [None, None, None, None]);
    let known = |event: &Value| {
        let field = |name| {
            event
                .get(name)
                .map(|value| value.as_str().unwrap().to_owned())
        };
        (field("region"), field("route").unwrap())
    };
    let known: Vec<_> = events.iter().map(known).collect();
    assert_eq!(
        known,
        [
            (Some("jp".into()), "/jp/players/{id}".into()),
            (Some("hk".into()), "/hk/players/{id}".into()),
            (None, "/task".into()),
        ]
    );
    let mut ids: Vec<_> = events
        .iter()
        .map(|event| uuid::Uuid::parse_str(event["request_id"].as_str().unwrap()).unwrap())
        .collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 3);
}

#[tokio::test]
async fn the_access_log_and_the_application_log_name_a_request_alike() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("access.log");
    let log = AccessLog::new(access_log_config(path.clone())).unwrap();
    let (ids, events) = requests(service(Some(&log)), &PATHS, directory.path()).await;
    drop(log);
    let text = std::fs::read_to_string(path).unwrap();
    let records: Vec<AccessRecord> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let recorded: Vec<_> = records.iter().map(|r| Some(r.request_id.clone())).collect();
    assert_eq!(ids, recorded);
    assert_eq!(records[3].route, "<unmatched>");
    assert_eq!(events.len(), 3);
    for (event, record) in events.iter().zip(&records) {
        assert_eq!(event["request_id"], record.request_id.as_str());
        assert_eq!(event["route"], record.route.as_str());
    }
}
