//! Replacing the protocol bundle or the accounts under a running client. The new part is loaded and
//! checked first, and the calls that began with the old one finish with it.
use crate::{
    accounts::Accounts, admission::Admission, path::Paths, protocol::Protocol, state::State,
};
use serde_json::Value;
use sirius_core::error::AppError;
use sirius_protocol::ProtocolStatus;
use std::sync::Arc;
use tokio::sync::Mutex;

pub(crate) struct Reloads {
    /// One reload at a time.
    running: Mutex<()>,
    admission: Arc<Admission>,
    protocol: Arc<Protocol>,
    state: Arc<Mutex<State>>,
    accounts: Arc<Accounts>,
    paths: Arc<Paths>,
}
impl Reloads {
    pub(crate) fn new(
        admission: Arc<Admission>,
        protocol: Arc<Protocol>,
        state: Arc<Mutex<State>>,
        accounts: Arc<Accounts>,
        paths: Arc<Paths>,
    ) -> Self {
        Self {
            running: Mutex::new(()),
            admission,
            protocol,
            state,
            accounts,
            paths,
        }
    }
    pub(crate) async fn protocol(&self) -> Result<ProtocolStatus, AppError> {
        let _reload = self.running.lock().await;
        let candidate = self.protocol.read_again().await?;
        // Compiling does not pause RPCs. Activation waits for the current logical
        // calls (including Version/Whoami bootstrap) to finish using their old bundle.
        let _calls = self.admission.drained().await;
        let Some(next) = self.protocol.successor(candidate)? else {
            return self.protocol.status();
        };
        let mut state = self.state.lock().await;
        self.protocol.activate(next)?;
        state.protocol_replaced();
        self.protocol.status()
    }
    /// Returns the status of the new accounts.
    pub(crate) async fn accounts(&self) -> Result<Value, AppError> {
        let _reload = self.running.lock().await;
        let candidate = self.accounts.load_again().await?;
        // Activation drains logical calls before replacing locks and credentials.
        let _calls = self.admission.drained().await;
        self.accounts.replace(candidate)?;
        self.paths.status()
    }
}
