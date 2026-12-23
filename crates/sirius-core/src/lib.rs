//! Facts and small tools of the Sirius domain that several crates share: regions and protocol
//! families, scopes, the error type with its stable codes, the RPC table, names, digests, secrets,
//! private files, file locks and shared in-flight calls.
//!
//! No network, HTTP server, SQL or logging. Something belongs here only when two crates that must
//! not know each other need it.
