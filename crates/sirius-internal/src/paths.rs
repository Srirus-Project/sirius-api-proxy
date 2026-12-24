//! Where the services mount their routes, and the routes that one calls on another.
use crate::capability::Capability;
use sirius_core::region::Region;

/// `root` of a service with one region, `root/{region}` of one that serves several.
fn mounted(root: &str, region: Region, regional: bool) -> String {
    if regional {
        format!("{root}/{}", region.name())
    } else {
        root.into()
    }
}
/// The prefix of the routes for clients.
pub fn public(region: Region, regional: bool) -> String {
    mounted("/api/v1", region, regional)
}
/// The prefix of the routes for operators and other services.
pub fn internal(region: Region, regional: bool) -> String {
    mounted("/internal/v1", region, regional)
}
/// Where a node executes the queries of its peers.
pub fn peer_query(region: Region, regional: bool) -> String {
    internal(region, regional) + "/peer/query"
}
/// Where a Master consumer takes an [`UpdateHint`](crate::hint::UpdateHint).
pub fn master_sync(region: Region, regional: bool) -> String {
    internal(region, regional) + Capability::MasterNotify.route()
}
/// The directory of a Master owner with its manifest and its tables.
pub fn master_data(region: Region, regional: bool) -> String {
    public(region, regional) + "/master-data/"
}

#[test]
fn a_region_is_only_named_where_a_service_has_several() {
    type Path = fn(Region, bool) -> String;
    for (path, single, several) in [
        (
            peer_query as Path,
            "/internal/v1/peer/query",
            "/internal/v1/hk/peer/query",
        ),
        (
            master_sync,
            "/internal/v1/master-data/sync",
            "/internal/v1/hk/master-data/sync",
        ),
        (
            master_data,
            "/api/v1/master-data/",
            "/api/v1/hk/master-data/",
        ),
    ] {
        assert_eq!(path(Region::Hk, false), single);
        assert_eq!(path(Region::Hk, true), several);
    }
}
