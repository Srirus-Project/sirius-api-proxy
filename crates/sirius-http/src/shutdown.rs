//! The request to stop that a service gets from its environment.
use std::io;

/// Waits for Ctrl-C or, on Unix, SIGTERM. The handlers are installed by the first poll; the error is
/// that of a SIGTERM handler that cannot be installed.
pub async fn signal() -> io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate())?;
        tokio::select! {_=tokio::signal::ctrl_c()=>{},_=term.recv()=>{}}
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
    Ok(())
}
