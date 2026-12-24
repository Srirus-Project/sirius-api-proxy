//! The workers around a real store, Git repository, CDN and consumer. The game exists only as its
//! port: what an updater does with a real client is tested in the root package, where the two meet.

mod git_config;
mod git_worker;
mod maintenance;
mod metrics;
mod notify_delivery;
mod notify_targets;
mod notify_worker;
mod reconciler;
mod status;
mod support;
mod sync;
mod update;
mod update_backoff;
mod update_failures;
mod update_network;
mod update_targets;
