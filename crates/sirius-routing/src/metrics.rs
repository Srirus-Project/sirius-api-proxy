//! What the choice between the nodes of a region writes for the metrics of the process.
//! `docs/METRICS.md` explains them.
//!
//! The labels are the region, the name of a node from the configuration and values from fixed sets.
//! Without a recorder all of this does nothing.
use crate::breaker::{Phase, Transition};
use metrics::{
    counter, describe_counter, describe_gauge, describe_histogram, gauge, histogram, Counter,
};
use sirius_core::{error::AppError, region::Region};
use std::time::Duration;

/// How long the nodes take, with the upper bounds of the buckets in seconds. The recorder needs them
/// before the first query.
pub const REQUEST_DURATION: (&str, &[f64]) = (
    "sirius_node_request_duration_seconds",
    &[
        0.001, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0,
    ],
);
const REQUESTS: &str = "sirius_node_requests_total";
const FAILOVERS: &str = "sirius_node_failovers_total";
const TRANSITIONS: &str = "sirius_node_transitions_total";
const STATE: &str = "sirius_node_state";

fn describe() {
    describe_counter!(REQUESTS, "Queries that a node was asked, by their result.");
    describe_histogram!(REQUEST_DURATION.0, "How long a node takes to answer.");
    describe_counter!(
        FAILOVERS,
        "Queries that went on to another node after this one had failed."
    );
    describe_counter!(TRANSITIONS, "Changes of the state of a node.");
    describe_gauge!(
        STATE,
        "Whether queries go to the node: 0 yes, 1 no, 2 the next one is a probe."
    );
}

/// A region begins to use a node. The counters of what is rare are there with 0 from now on, because one
/// that appears with its first event shows no increase.
pub(crate) fn begin(region: Region, node: &str) {
    describe();
    failovers(region, node).increment(0);
    for transition in ["cooldown_started", "probe_failed", "recovered"] {
        transitions(region, node, transition).increment(0);
    }
}
/// A node was asked and has answered or failed.
pub(crate) fn asked(region: Region, node: &str, error: Option<&AppError>, time: Duration) {
    let result = error.map_or("ok", AppError::code);
    counter!(
        REQUESTS,
        "region" => region.name(), "node" => node.to_owned(), "result" => result
    )
    .increment(1);
    histogram!(REQUEST_DURATION.0, "region" => region.name(), "node" => node.to_owned())
        .record(time);
}
/// `node` failed and the query goes on to another one.
pub(crate) fn failed_over(region: Region, node: &str) {
    failovers(region, node).increment(1);
}
fn failovers(region: Region, node: &str) -> Counter {
    counter!(FAILOVERS, "region" => region.name(), "node" => node.to_owned())
}
pub(crate) fn changed(region: Region, node: &str, transition: &Transition) {
    let transition = match transition {
        Transition::None => return,
        Transition::CooldownStarted => "cooldown_started",
        Transition::ProbeFailed => "probe_failed",
        Transition::Recovered => "recovered",
    };
    transitions(region, node, transition).increment(1);
}
fn transitions(region: Region, node: &str, transition: &'static str) -> Counter {
    counter!(
        TRANSITIONS,
        "region" => region.name(), "node" => node.to_owned(), "transition" => transition
    )
}
/// What a query meets at the node now.
pub(crate) fn state(region: Region, node: &str, phase: Phase) {
    let state = match phase {
        Phase::Closed => 0,
        Phase::Open => 1,
        Phase::HalfOpen => 2,
    };
    gauge!(STATE, "region" => region.name(), "node" => node.to_owned()).set(state);
}
