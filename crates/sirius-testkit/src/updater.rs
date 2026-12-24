//! An asset updater that takes one job after the other.

use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    Json, Router,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard},
};
use tokio::sync::Notify;

/// The script of an updater and what it has received. Clones share both. Serve [`Updater::router`]
/// with [`peer_http_server`](crate::http::peer_http_server).
///
/// A POST submits a job. The default script accepts all of them as queued. Every other request is
/// answered with the last accepted job, whichever ID it names.
#[derive(Clone, Default)]
pub struct Updater {
    state: Arc<Mutex<Script>>,
    release: Option<Arc<Notify>>,
}

#[derive(Default)]
struct Script {
    /// Without a list every submission is accepted.
    statuses: Option<VecDeque<u16>>,
    outcome: Option<Value>,
    job: Option<Value>,
    received: Vec<(Method, HeaderMap)>,
}

impl Updater {
    /// Answers the submissions with `statuses`, in order, and further ones with 500. Only 202
    /// accepts a job.
    pub fn answering(statuses: impl IntoIterator<Item = u16>) -> Self {
        let updater = Self::default();
        updater.state().statuses = Some(statuses.into_iter().collect());
        updater
    }
    /// Answers a submission only after a notification of `release`.
    pub fn held_by(release: Arc<Notify>) -> Self {
        Self {
            release: Some(release),
            ..Self::default()
        }
    }
    pub fn router(&self) -> Router {
        Router::new().fallback(answer).with_state(self.clone())
    }
    /// Reports the job, and every later one, as completed with `outcome`.
    pub fn complete(&self, outcome: Value) {
        self.state().outcome = Some(outcome);
    }
    /// The last accepted job.
    pub fn job(&self) -> Option<Value> {
        self.state().job.clone()
    }
    /// The headers of every request.
    pub fn received(&self) -> Vec<HeaderMap> {
        let state = self.state();
        state.received.iter().map(|(_, h)| h.clone()).collect()
    }
    /// The `Idempotency-Key` of every submission.
    pub fn submissions(&self) -> Vec<String> {
        let state = self.state();
        let posts = state.received.iter().filter(|(m, _)| m == Method::POST);
        posts.map(|(_, headers)| key(headers)).collect()
    }
    fn state(&self) -> MutexGuard<'_, Script> {
        self.state.lock().unwrap()
    }
}

fn key(headers: &HeaderMap) -> String {
    headers["idempotency-key"].to_str().unwrap().to_owned()
}

async fn answer(
    State(updater): State<Updater>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    updater
        .state()
        .received
        .push((method.clone(), headers.clone()));
    if method != Method::POST {
        let state = updater.state();
        let mut job = state.job.clone().expect("no job was accepted");
        if let Some(outcome) = &state.outcome {
            job["status"] = "completed".into();
            job["outcome"] = outcome.clone();
        }
        return Json(job).into_response();
    }
    if let Some(release) = &updater.release {
        release.notified().await;
    }
    let mut state = updater.state();
    let status = state
        .statuses
        .as_mut()
        .map_or(202, |statuses| statuses.pop_front().unwrap_or(500));
    if status != 202 {
        let status = StatusCode::from_u16(status).unwrap();
        return (status, "updater detail must-not-leak").into_response();
    }
    let request: Value = serde_json::from_slice(&body).unwrap();
    let digest = Sha256::digest(key(&headers));
    let digest: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    let job = json!({
        "id": uuid::Uuid::new_v4().to_string(),
        "request": request,
        "status": "queued",
        "idempotency_sha256": digest,
    });
    state.job = Some(job.clone());
    (StatusCode::ACCEPTED, Json(job)).into_response()
}
