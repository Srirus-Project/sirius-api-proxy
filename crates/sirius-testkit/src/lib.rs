//! Fake services and fixtures for the tests of every crate.
//!
//! Nothing here knows a Sirius type: a fake states in its own words what the other side of a
//! connection does, so it also checks the code that talks to it. Only dev-dependencies may name
//! this crate, so it is never part of the program.
//!
//! Every server listens on a free loopback port. The helpers panic on a problem, because they only
//! run in tests.

pub mod capture;
pub mod cdn;
pub mod contracts;
pub mod env;
pub mod files;
pub mod game_server;
pub mod git;
pub mod global_game;
pub mod http;
pub mod locks;
pub mod metrics;
pub mod paths;
pub mod peer;
pub mod postgres;
pub mod protocol;
pub mod proxy;
pub mod recorder;
pub mod redis;
pub mod relay;
pub mod replies;
pub mod sdk;
pub mod sources;
pub mod tls;
pub mod updater;
