//! The listener of a service, plain or with TLS.

mod serve;
mod tls;

pub use serve::serve;
pub use tls::{LoadedTls, TlsConfig};
