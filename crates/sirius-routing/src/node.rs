//! One node that queries can go to, and a single attempt there.
use crate::{
    breaker::Breaker,
    execution::{failure_error, Execution},
};
use sirius_core::error::AppError;
use sirius_internal::{
    executor::LocalExecutor,
    peer::{
        client::{Client, Error},
        Failure, Outcome, Reply, Request,
    },
};
use std::sync::Arc;
use tokio::time::Instant;

pub(crate) struct Node {
    pub name: String,
    pub priority: i32,
    /// Absent for this node itself.
    pub remote: Option<Client>,
    pub breaker: Breaker,
}
pub(crate) struct Attempt {
    pub execution: Execution,
    /// The peer's HTTP status when it answered an unexpected one (a bare number, never a body).
    pub status: Option<u16>,
    /// Proof that the query did not reach the game: a connection-level not-sent error, a typed
    /// pre-dispatch outcome, or a peer HTTP status the executor answers only before dispatch
    /// (`PRE_DISPATCH_STATUSES`).
    pub not_executed: bool,
}
impl Node {
    /// Asks the node once, without a retry and not beyond `deadline`.
    pub async fn attempt(
        &self,
        local: &Arc<dyn LocalExecutor>,
        request: &Request,
        deadline: Instant,
    ) -> Attempt {
        match &self.remote {
            Some(remote) => match remote.call(request, deadline).await {
                Ok(reply) => replied(reply),
                Err(error) => unanswered(error),
            },
            None => run(local, request, deadline).await,
        }
    }
}
fn replied(reply: Reply) -> Attempt {
    let not_executed = matches!(
        &reply.outcome,
        Outcome::Failure {
            kind: Failure::IdentityMismatch {}
                | Failure::UnsupportedOperation {}
                | Failure::UnavailableBeforeDispatch {}
        }
    );
    let result = match reply.outcome {
        Outcome::Success { data } => Ok(data),
        Outcome::Failure { kind } => Err(failure_error(kind, reply.observation.maintenance)),
    };
    Attempt {
        execution: Execution {
            result,
            observation: reply.observation,
        },
        status: None,
        not_executed,
    }
}
fn unanswered(error: Error) -> Attempt {
    let not_executed = error.definitely_not_sent() || error.rejected_before_dispatch();
    let status = match error {
        Error::Status(code) => Some(code),
        _ => None,
    };
    let error = match error {
        Error::Timeout | Error::NotSent => AppError::Timeout,
        Error::Protocol => AppError::Protocol,
        Error::Config | Error::Connect | Error::Transport | Error::Status(_) => AppError::Transport,
    };
    Attempt {
        execution: Execution::error(error),
        status,
        not_executed,
    }
}
/// Holds this node to the same protocol bundle as a peer: a reload in the meantime is refused.
async fn run(local: &Arc<dyn LocalExecutor>, request: &Request, deadline: Instant) -> Attempt {
    let protocol = request.identity.protocol_sha256.clone();
    let result = tokio::time::timeout_at(
        deadline,
        local.clone().run(&request.operation, Some(protocol)),
    )
    .await
    .unwrap_or(Err(AppError::Timeout));
    let not_executed = matches!(
        &result,
        Err(AppError::PeerIdentityMismatch
            | AppError::PeerAccountUnavailable
            | AppError::UnsupportedRegionOperation)
    );
    Attempt {
        execution: Execution {
            result,
            observation: local.observation().await,
        },
        status: None,
        not_executed,
    }
}
