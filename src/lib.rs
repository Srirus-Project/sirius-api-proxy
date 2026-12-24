//! The API proxy for BanG Dream! Our Notes. The program calls [`cli`]; below it are `assembly`, which
//! builds the services, and `config`, which reads what an operator wrote.

pub mod cli;

mod adapters;
mod assembly;
mod config;

pub mod api;
pub mod client;
pub mod client_auth;
pub mod error;
pub mod game_settings;
pub mod master;
pub mod master_update;
pub mod protocol;
pub mod resources;

#[cfg(test)]
mod tests;

pub mod region;

pub mod region_runtime;

pub mod accounts;

pub mod global_account;
pub mod global_sdk;
pub mod sdk_keepalive;
mod sdk_session;

pub mod response_cache;

pub mod server;

pub mod access_log;

pub mod http_compression;

pub mod application_log;

pub mod asset_jobs;

pub mod asset_outbox;

pub mod asset_dispatch;

pub mod peer;

pub mod peer_transport;

pub mod node_routing;

pub mod master_registry;

pub mod master_sync;

pub mod master_notify;

pub mod asset_dispatch_admin;

pub mod master_git;

pub mod master_git_worker;

pub mod master_database;
pub mod master_database_worker;

pub mod registry_service;

mod master_admission;

pub mod registry_owner;
