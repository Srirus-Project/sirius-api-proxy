//! All routes of the API service: public game reads, Master documents and the internal routes for
//! accounts, protocol, status, synchronization, peers and dispatch.
//!
//! [`RegionState`] holds what the routes of one region work with. [`router`] shares it out: each
//! group of handlers below it gets only its own part. [`peer`] and [`dispatch`] stand beside it,
//! because a region has them only when it is configured so, and need nothing of the state.
//!
//! Whoever joins the routers must keep to the rule of [`peer::router`].

mod auth;
pub mod dispatch;
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures;
mod game;
mod internal;
mod master;
pub mod peer;
pub mod router;
mod state;
#[cfg(test)]
mod tests;

pub use state::{ClientAuth, RegionState, Settings};
