//! libpq settings in the environment. SQLx reads them like libpq does, so another service's
//! identity, trust roots or server options could end up in a connection that never names them.
use std::net::IpAddr;

/// Variables that SQLx `PgConnectOptions::new_without_pgpass()` reads and whose values would
/// survive the explicit settings of a [`Connection`](crate::Connection): a trust root when none is
/// configured, a client certificate/key, and server options appended to our own.
///
/// SQLx also reads PGHOST, PGPORT, PGUSER, PGPASSWORD, PGDATABASE, PGSSLMODE and PGAPPNAME, but
/// every one of those is unconditionally replaced by an explicit value, and PGPASSFILE is only
/// consulted by the password-file lookup this transport never uses. PGHOSTADDR depends on the
/// configured host, see [`address_redirects`]. Server installation variables (PGDATA, PGBIN,
/// PGROOT, ...) are not client configuration at all. Hosts with PostgreSQL tooling (including
/// GitHub Windows runners, which set PGUSER and PGPASSWORD) therefore keep working.
///
/// Review this list whenever SQLx is upgraded; last done for 0.9.1. The tests fail when a known
/// libpq variable starts to survive.
const INHERITED: [&str; 4] = ["PGSSLROOTCERT", "PGSSLCERT", "PGSSLKEY", "PGOPTIONS"];
const ADDRESS: &str = "PGHOSTADDR";

/// The variable of this process that would change a connection to `host`, if there is one.
pub(crate) fn conflict(host: &str) -> Option<&'static str> {
    inherited(|name| std::env::var_os(name).is_some()).or_else(|| {
        address_redirects(host, std::env::var(ADDRESS).ok().as_deref()).then_some(ADDRESS)
    })
}
pub(crate) fn inherited(is_set: impl Fn(&str) -> bool) -> Option<&'static str> {
    INHERITED.into_iter().find(|name| is_set(name))
}
/// Since SQLx 0.9.1 the explicit host no longer replaces PGHOSTADDR: SQLx connects to that
/// address and uses the host only to verify the certificate. An IP address as host is also set as
/// the explicit address of the connection and wins. For a DNS name there is no way to unset the
/// variable, so refuse it instead of sending the credentials to another server. SQLx ignores a
/// value that is not an IP address, so that one is harmless.
pub(crate) fn address_redirects(host: &str, address: Option<&str>) -> bool {
    let is_address = |value: &str| value.parse::<IpAddr>().is_ok();
    !is_address(host) && address.is_some_and(is_address)
}
