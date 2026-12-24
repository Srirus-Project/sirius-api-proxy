//! The jobs exchanged with the asset updater and the ledger that remembers them.

use crate::{
    jobs::{Client, Job, Operation, Request, Status},
    outbox::{Entry, Identity, Outbox, State},
};
use sirius_testkit::{
    contracts::{
        assert_recorded, directory as recorded, rejects_unknown_fields, round_trip, samples,
        vector, with_unknown_fields,
    },
    files::copy_tree,
    recorder::Recorder,
};
use std::collections::BTreeSet;

const REQUESTS: &str = "asset-updater/requests.jsonl";
const JOBS: &str = "asset-updater/jobs.jsonl";
const EXCHANGE: &str = "asset-updater/exchange.json";
const LEDGER: &str = "asset-updater/ledger";
/// The key of the vector `dispatch_identity`; the sampled jobs carry its hash.
const KEY: &str = "sirius-e7f8595187dda48575d1993869cef6b1133308f2f568e5116a9857e6b73d906a";

fn operation_name(operation: Operation) -> &'static str {
    match operation {
        Operation::Update => "update",
        Operation::Export => "export",
        Operation::Verify => "verify",
    }
}
fn status_name(status: Status) -> &'static str {
    match status {
        Status::Queued => "queued",
        Status::Running => "running",
        Status::Cancelling => "cancelling",
        Status::Completed => "completed",
        Status::Failed => "failed",
        Status::Cancelled => "cancelled",
    }
}
fn state_name(state: &State) -> &'static str {
    match state {
        State::Pending => "pending",
        State::Sending { .. } => "sending",
        State::Submitted { .. } => "submitted",
        State::Completed { .. } => "completed",
        State::Failed { .. } => "failed",
    }
}
fn update_request() -> Request {
    round_trip(&samples(REQUESTS)[0])
}

#[test]
fn job_request_samples_cover_every_operation_and_keep_their_bytes() {
    let operations: BTreeSet<_> = samples(REQUESTS)
        .iter()
        .map(|sample| operation_name(round_trip::<Request>(sample).operation))
        .collect();
    assert_eq!(operations.len(), 3, "{operations:?}");
}

/// Path, headers and body of the two calls this service makes.
#[tokio::test]
async fn job_calls_keep_their_requests() {
    let queued = samples(JOBS).remove(0);
    let job: Job = serde_json::from_str(&queued).unwrap();
    let updater = Recorder::start(202, queued.clone()).await;
    let client = Client::new(&updater.origin, "updater-token", true, 5_000).unwrap();
    client.submit(&update_request(), KEY).await.unwrap();
    assert_recorded(EXCHANGE, "submit", &updater.received());
    let updater = Recorder::start(200, queued).await;
    let client = Client::new(&updater.origin, "updater-token", true, 5_000).unwrap();
    client.get(&job.id, &update_request()).await.unwrap();
    assert_recorded(EXCHANGE, "read", &updater.received());
}

/// The updater may add fields to a job before this service knows them.
#[tokio::test]
async fn job_samples_cover_every_status_and_accept_newer_fields() {
    let mut statuses = BTreeSet::new();
    for sample in samples(JOBS) {
        let job: Job = serde_json::from_str(&sample).unwrap();
        statuses.insert(status_name(job.status));
        let newer = with_unknown_fields(&sample, None);
        for body in [sample]
            .into_iter()
            .chain(newer.into_iter().map(|(_, v)| v))
        {
            let updater = Recorder::start(200, body).await;
            let client = Client::new(&updater.origin, "updater-token", true, 5_000).unwrap();
            let read = client.get(&job.id, &update_request()).await.unwrap();
            assert_eq!(read.status, job.status);
            assert_eq!(read.outcome.is_some(), job.outcome.is_some());
        }
    }
    assert_eq!(statuses.len(), 6, "{statuses:?}");
}

/// Opening rewrites the file, so a changed format would change it at the first start.
#[test]
fn dispatch_ledger_keeps_its_bytes_and_finds_its_archive() {
    let directory = tempfile::tempdir().unwrap();
    copy_tree(&recorded().join(LEDGER), directory.path());
    let file = directory.path().join("outbox.json");
    let before = std::fs::read_to_string(&file).unwrap();
    let ledger = Outbox::open(directory.path(), 16).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
    let states: BTreeSet<_> = ledger
        .entries()
        .values()
        .map(|entry| state_name(&entry.state))
        .collect();
    assert_eq!(states.len(), 5, "{states:?}");

    let archive = std::fs::read_dir(directory.path().join("completed"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    assert_eq!(archive.len(), 1);
    let key = archive[0].file_stem().unwrap().to_str().unwrap();
    let entry = ledger.archived(key).unwrap().unwrap();
    assert_eq!(
        serde_json::to_string(&entry).unwrap(),
        std::fs::read_to_string(&archive[0]).unwrap()
    );
    rejects_unknown_fields::<Entry>(
        &std::fs::read_to_string(&archive[0]).unwrap(),
        // The request is the updater's own type, which this service reads leniently.
        Some("/identity/request"),
    );
}

/// The asset updater deduplicates jobs by this key and the ledger is indexed by it.
#[test]
fn dispatch_identity_key_matches_the_independent_vector() {
    let vector = vector("dispatch_identity");
    let identity: Identity = serde_json::from_value(vector["identity"].clone()).unwrap();
    assert_eq!(identity.key().unwrap(), vector["key"]);
}
