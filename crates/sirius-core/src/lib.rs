//! Facts and small tools of the Sirius domain that several crates share: regions and protocol
//! families, scopes, the error type with its stable codes, what is wrong with a configuration, the
//! RPC table, names, digests, header values, secrets, private files, file locks, shared in-flight
//! calls and the futures of ports.
//!
//! No network, HTTP server, SQL or logging. Something belongs here only when two crates that must
//! not know each other need it.

pub mod digest;
pub mod error;
pub mod family;
pub mod file_lock;
pub mod files;
pub mod future;
pub mod header;
pub mod names;
pub mod problems;
pub mod region;
pub mod rpc;
pub mod scope;
pub mod secret;
pub mod single_flight;
