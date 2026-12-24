//! The context that an event gets from the spans around it.

use super::application_log::logged;
use crate::{sink::Format, Config, Level};
use serde_json::{json, Value};
use tracing::field::Empty;

/// The fields of every line, as a log of `level` has them.
fn fields(level: Level, events: impl FnOnce()) -> Vec<Value> {
    let config = Config {
        level,
        format: Format::Json,
        ..Default::default()
    };
    let lines = logged(&config, events);
    let lines = lines.iter().map(|line| serde_json::from_str(line).unwrap());
    lines.map(|mut line: Value| line["fields"].take()).collect()
}

#[test]
fn the_fields_of_an_event_win_over_those_of_its_spans() {
    let lines = fields(Level::Info, || {
        let outer = tracing::info_span!("outer", region = "jp", worker = "outer", attempt = 1_u64);
        let _outer = outer.enter();
        tracing::info!("outside");
        let inner = tracing::info_span!("inner", region = "hk", status = 200_u16);
        inner.in_scope(|| {
            tracing::info!("inside");
            tracing::info!(region = "en", status = 503_u16, attempt = 2_u64, "own");
        });
        tracing::info!("outside again");
    });
    let outside = json!({"region": "jp", "worker": "outer", "attempt": 1});
    let with = |fields: Value| {
        let mut all = outside.clone();
        let fields = fields.as_object().unwrap().clone();
        all.as_object_mut().unwrap().extend(fields);
        all
    };
    assert_eq!(
        lines,
        [
            with(json!({"message": "outside"})),
            with(json!({"message": "inside", "region": "hk", "status": 200})),
            with(json!({"message": "own", "region": "en", "status": 503, "attempt": 2})),
            with(json!({"message": "outside again"})),
        ]
    );
}

#[test]
fn a_span_can_learn_a_field_later_but_never_shows_one_that_is_not_permitted() {
    let lines = fields(Level::Info, || {
        let span = tracing::info_span!(
            "request",
            request_id = "id-1",
            route = Empty,
            path = "must-not-appear",
            authorization = Empty
        );
        span.in_scope(|| tracing::info!("before"));
        span.record("route", "/players/{id}");
        span.record("authorization", "must-not-appear");
        span.in_scope(|| tracing::info!("after"));
    });
    assert_eq!(
        lines,
        [
            json!({"message": "before", "request_id": "id-1"}),
            json!({"message": "after", "request_id": "id-1", "route": "/players/{id}"}),
        ]
    );
}

#[test]
fn the_context_does_not_depend_on_the_level_of_the_log() {
    let events = || {
        let span = tracing::trace_span!("worker", worker = "master_update");
        let foreign = tracing::info_span!(target: "hyper::proto", "connection", region = "jp");
        let _entered = (span.entered(), foreign.entered());
        tracing::info!("progress");
        tracing::error!("failure");
    };
    let failure = json!({"message": "failure", "worker": "master_update"});
    assert_eq!(fields(Level::Error, events), [failure]);
    assert!(fields(Level::Off, events).is_empty());
}
