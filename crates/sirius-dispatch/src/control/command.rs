//! The bounded queue between the operators and the worker that owns the ledger.
use super::{Control, DispatchStatus, Error};
use crate::outbox::Outbox;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};

/// Work for the owner of the ledger. It answers its caller itself.
pub struct Command(Box<dyn FnOnce(&mut Outbox) + Send>);

/// A control, the commands it sends and the place where the worker publishes its status.
pub fn channel(
    initial: DispatchStatus,
) -> (
    Control,
    mpsc::Receiver<Command>,
    watch::Sender<DispatchStatus>,
) {
    let (sender, receiver) = mpsc::channel(16);
    let (publisher, status) = watch::channel(initial);
    (Control { sender, status }, receiver, publisher)
}
pub fn handle(command: Command, outbox: &mut Outbox) {
    (command.0)(outbox)
}
impl Control {
    pub(super) async fn call<T: Send + 'static>(
        &self,
        action: impl FnOnce(&mut Outbox) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let (reply, receiver) = oneshot::channel();
        let command = Command(Box::new(move |outbox| {
            // Requests abandoned while waiting for network reconciliation must not mutate later.
            if !reply.is_closed() {
                let _ = reply.send(action(outbox));
            }
        }));
        self.sender
            .try_send(command)
            .map_err(|_| Error::Unavailable)?;
        tokio::time::timeout(Duration::from_secs(5), receiver)
            .await
            .map_err(|_| Error::Unavailable)?
            .map_err(|_| Error::Unavailable)?
    }
}
