//! Unit and integration tests, split by the part of the service that owns the behaviour.
//!
//! The areas follow the dependency direction of the code, lowest first: `telemetry`; `net`,
//! `protocol`, `cache`, `global_sdk`, `http`, `master_store`; `internal`, `client_auth`,
//! `master_git`, `master_db`; `game`, `routing`, `dispatch`, `pipeline`; `registry`, `api`; `app`.
//! A test that needs several areas belongs to the highest one, and to `app` when neither of them
//! may know the other. `golden` holds recorded wire and file formats, `support` the shared fakes
//! and builders. The tests of code that has moved to a crate are in that crate.
//!
//! A file never mixes tests that need the regional `Config` or a `GameClient` with tests that do
//! not. All tests of this tree stay in one test binary, because the PostgreSQL and bundle locks in
//! `support` and the process-wide Master read gates only work within one process.

mod api;
mod app;
mod cache;
mod client_auth;
mod dispatch;
mod game;
mod global_sdk;
mod golden;
mod http;
mod internal;
mod master_db;
mod master_git;
mod master_store;
mod net;
mod pipeline;
mod protocol;
mod registry;
mod routing;
mod support;
mod telemetry;
