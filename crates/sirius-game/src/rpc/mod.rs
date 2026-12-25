//! One unary gRPC call: the request, its exchange with the game and what the answer means.
//!
//! Every call goes through [`Rpc::execute_once`], the calls without an account through
//! [`Rpc::execute`], which may repeat them. Nothing else sends a request to the game. The
//! [`RpcKind`](crate::kind::RpcKind) of the call decides which headers the request carries, and
//! `classify` what the answer says.
mod classify;
mod exchange;
mod request;

pub(crate) use exchange::{Answer, Exchange};
pub(crate) use request::Caller;

use crate::{
    path::Paths, settings::GameSettings, snapshot::Snapshots, state::State, transport::HttpClient,
    version::Versions,
};
use std::sync::Arc;
use tokio::sync::Mutex;

/// The calls to the game. What an answer says beside its message goes into the state, the versions
/// and the snapshot, and what becomes of an attempt to its path.
pub(crate) struct Rpc {
    settings: Arc<GameSettings>,
    http: HttpClient,
    state: Arc<Mutex<State>>,
    paths: Arc<Paths>,
    versions: Arc<Versions>,
    snapshots: Arc<Snapshots>,
}
impl Rpc {
    pub(crate) fn new(
        settings: Arc<GameSettings>,
        http: HttpClient,
        state: Arc<Mutex<State>>,
        paths: Arc<Paths>,
        versions: Arc<Versions>,
        snapshots: Arc<Snapshots>,
    ) -> Self {
        Self {
            settings,
            http,
            state,
            paths,
            versions,
            snapshots,
        }
    }
}
