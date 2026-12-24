//! The request to stop that a service gets from its environment: SIGTERM, which `docker stop` and
//! service managers send, or Ctrl-C.
use std::{
    future::{poll_fn, Future},
    io,
    task::Poll,
};
#[cfg(unix)]
use tokio::signal::unix::Signal as Handler;
#[cfg(windows)]
use tokio::signal::windows::CtrlC as Handler;

/// A signal, and what came of the attempt to handle it.
type Installed = (&'static str, io::Result<Handler>);

/// Ends when the environment asks the program to stop.
///
/// The handlers are installed by the call and not by the first poll, so that no request is lost
/// while the service starts. From then on the signals no longer end the process: whoever calls this
/// has to wait for the result, also before it listens.
pub fn shutdown_signal() -> impl Future<Output = ()> + Send + 'static {
    first_request(install())
}

#[cfg(unix)]
fn install() -> Vec<Installed> {
    use tokio::signal::unix::{signal, SignalKind};
    vec![
        ("SIGTERM", signal(SignalKind::terminate())),
        ("SIGINT", signal(SignalKind::interrupt())),
    ]
}
#[cfg(windows)]
fn install() -> Vec<Installed> {
    vec![("Ctrl-C", tokio::signal::windows::ctrl_c())]
}

/// Waits for one of `signals`. One that cannot be handled is reported here and not where it was
/// installed, because the log may start later than that. It is no request to stop.
async fn first_request(signals: Vec<Installed>) {
    let mut handlers = Vec::new();
    for (name, handler) in signals {
        match handler {
            Ok(handler) => handlers.push((name, handler)),
            Err(_) => tracing::error!(
                error_code = "signal_handler_unavailable",
                "{name} cannot be handled, so it does not let the service finish its requests"
            ),
        }
    }
    let name = poll_fn(|cx| {
        for (name, handler) in &mut handlers {
            if handler.poll_recv(cx) == Poll::Ready(Some(())) {
                return Poll::Ready(*name);
            }
        }
        Poll::Pending
    })
    .await;
    tracing::info!(
        event = "stop_requested",
        "{name} received, the service finishes its requests and stops"
    );
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::signal::unix::{signal, SignalKind};

    /// Nobody can handle SIGKILL.
    fn refused() -> Installed {
        ("SIGKILL", signal(SignalKind::from_raw(9)))
    }

    #[tokio::test(start_paused = true)]
    async fn a_handler_that_cannot_be_installed_is_no_request_to_stop() {
        assert!(refused().1.is_err());
        for signals in [vec![refused()], vec![refused(), refused()]] {
            let day = Duration::from_secs(86_400);
            let stop = tokio::time::timeout(day, first_request(signals));
            assert!(stop.await.is_err(), "the service was asked to stop");
        }
    }

    #[tokio::test]
    async fn the_other_signals_still_stop_the_service() {
        let ours = signal(SignalKind::user_defined2());
        let stop = first_request(vec![refused(), ("SIGUSR2", ours)]);
        let send = format!("kill -s USR2 {}", std::process::id());
        let sent = tokio::process::Command::new("sh")
            .args(["-c", &send])
            .status();
        assert!(sent.await.unwrap().success());
        let limit = Duration::from_secs(30);
        tokio::time::timeout(limit, stop).await.unwrap();
    }
}
