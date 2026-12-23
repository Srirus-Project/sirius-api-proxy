//! The inbound runtime that the API and the registry share: listener with TLS, shutdown, access log,
//! compression, bearer checks, the health document and the mapping of errors to responses.

pub mod error;
