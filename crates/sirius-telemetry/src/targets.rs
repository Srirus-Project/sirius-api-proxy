//! Whose events are written: those of this workspace and of no dependency.

/// Every crate of the program. Events of any other target are not written, so a crate that is missing
/// here loses its log; a test compares the list with the workspace members.
pub const CRATES: [&str; 21] = [
    "sirius_api",
    "sirius_api_proxy",
    "sirius_cache",
    "sirius_client_auth",
    "sirius_core",
    "sirius_dispatch",
    "sirius_game",
    "sirius_global_sdk",
    "sirius_http",
    "sirius_internal",
    "sirius_master",
    "sirius_master_db",
    "sirius_master_git",
    "sirius_master_http",
    "sirius_master_pipeline",
    "sirius_net",
    "sirius_postgres",
    "sirius_protocol",
    "sirius_registry",
    "sirius_routing",
    "sirius_telemetry",
];
/// The target of an event is its module path unless the call site names one: a crate name, alone or
/// followed by `::`.
pub(crate) fn application_target(target: &str) -> bool {
    let name = target.split_once("::").map_or(target, |(name, _)| name);
    CRATES.contains(&name)
}
