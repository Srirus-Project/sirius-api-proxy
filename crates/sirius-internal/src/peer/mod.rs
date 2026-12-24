//! Reads that one node executes for another: no generic RPC, credentials or forwarding hops.
//!
//! A node answers in the identity it was asked for, so a caller never mixes regions, environments
//! or protocol bundles.

pub mod client;
mod failure;
mod message;
mod operation;
#[cfg(test)]
mod tests;

pub use failure::Failure;
pub use message::{Identity, Outcome, Reply, Request, CONTRACT_VERSION};
pub use operation::Operation;
