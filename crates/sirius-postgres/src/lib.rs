//! PostgreSQL connection policy: parameters, TLS and loopback rules, the refused libpq environment
//! and the deadlines the server keeps. Knows no table and no configuration section: every section
//! that names a database converts to a [`Connection`].

mod ambient;
mod connection;
mod error;
#[cfg(test)]
mod tests;

pub use connection::Connection;
pub use error::Error;
