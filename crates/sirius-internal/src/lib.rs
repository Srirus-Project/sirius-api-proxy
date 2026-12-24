//! Contracts between Sirius services: peer operations and failures, observations, update hints,
//! resource snapshots, internal paths and what opens them, the port of the local executor and the peer
//! client.
//!
//! Nodes of different releases talk to each other. Both sides refuse unknown fields, so the messages
//! here only change together with a new contract version or an upgrade order.

pub mod capability;
pub mod executor;
pub mod hint;
pub mod observation;
pub mod paths;
pub mod peer;
pub mod snapshot;
