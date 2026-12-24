//! The listener of a service, plain or with TLS: `accept` takes the clients from the port,
//! `connection` answers one of them, and `serve` runs both until the service is asked to stop.

mod accept;
mod connection;
mod serve;
#[cfg(test)]
mod tests;
mod tls;

pub use serve::serve;
pub use tls::{LoadedTls, TlsConfig};
