//! Which routes a service answers at which address: all of them at one, or those for operators and for
//! the other services of the operator at an address of their own.
use crate::{access_log::AccessLog, request_id};
use axum::Router;
use sirius_core::problems::Problems;
use std::net::SocketAddr;

/// The routes of a service by who calls them.
#[derive(Default)]
pub struct Routes {
    /// Answered at every address.
    pub everywhere: Router,
    /// For clients.
    pub public: Router,
    /// For operators, for other services and for a monitoring system.
    pub internal: Router,
}
/// An address and what the service answers there.
pub struct Endpoint {
    pub listen: SocketAddr,
    pub router: Router,
}
impl Routes {
    pub fn merge(self, other: Self) -> Self {
        Self {
            everywhere: self.everywhere.merge(other.everywhere),
            public: self.public.merge(other.public),
            internal: self.internal.merge(other.internal),
        }
    }
    /// Names the region in what the routes write to the log.
    pub fn in_region(self, region: &'static str) -> Self {
        let named = |router: Router| match router.has_routes() {
            true => request_id::in_region(router, region),
            false => router,
        };
        Self {
            everywhere: named(self.everywhere),
            public: named(self.public),
            internal: named(self.internal),
        }
    }
    /// Puts everything at `listen`. With another address in `internal` the internal routes are at that
    /// second endpoint, and the first one does not know them. Both have the same access log.
    pub fn at(
        self,
        listen: SocketAddr,
        internal: Option<SocketAddr>,
        access_log: Option<&AccessLog>,
    ) -> (Endpoint, Option<Endpoint>) {
        // This goes around everything else, see `request_id::wrap`.
        let endpoint = |listen, router| {
            let logged = match access_log {
                Some(log) => log.wrap(router),
                None => router,
            };
            let router = request_id::wrap(logged);
            Endpoint { listen, router }
        };
        let public = self.everywhere.clone().merge(self.public);
        match internal {
            None => (endpoint(listen, public.merge(self.internal)), None),
            Some(second) => {
                let internal = self.everywhere.merge(self.internal);
                (endpoint(listen, public), Some(endpoint(second, internal)))
            }
        }
    }
}

/// Judges the setting `internal_listen` beside the address in `listen`.
pub fn check(problems: &mut Problems, listen: SocketAddr, internal: Option<SocketAddr>) {
    problems.unless(
        internal.is_none_or(|internal| !overlap(listen, internal)),
        "internal_listen",
        "must be another address than listen; an unspecified address such as 0.0.0.0 has every \
         address of the machine, so it needs another port",
    );
}
/// Whether both would take a port of the same address. Port 0 stands for any free one.
fn overlap(one: SocketAddr, other: SocketAddr) -> bool {
    let (a, b) = (one.ip().to_canonical(), other.ip().to_canonical());
    // `::` takes the IPv4 addresses, too, where the system lets it.
    let covers = |all: std::net::IpAddr, one: std::net::IpAddr| {
        all.is_unspecified() && (all.is_ipv6() || one.is_ipv4())
    };
    one.port() == other.port() && one.port() != 0 && (a == b || covers(a, b) || covers(b, a))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request, routing::get};
    use sirius_testkit::http::get_json;
    use tower::ServiceExt;

    #[test]
    fn two_addresses_overlap_when_one_of_them_has_the_other() {
        for (one, other, expected) in [
            ("127.0.0.1:1", "127.0.0.1:1", true),
            ("127.0.0.1:1", "127.0.0.1:2", false),
            ("127.0.0.1:1", "127.0.0.2:1", false),
            ("127.0.0.1:0", "127.0.0.1:0", false),
            ("0.0.0.0:1", "127.0.0.1:1", true),
            ("0.0.0.0:1", "0.0.0.0:1", true),
            ("0.0.0.0:1", "0.0.0.0:2", false),
            ("0.0.0.0:0", "0.0.0.0:0", false),
            ("[::]:1", "127.0.0.1:1", true),
            ("[::]:1", "0.0.0.0:1", true),
            ("[::]:1", "[::1]:1", true),
            ("0.0.0.0:1", "[::1]:1", false),
            ("127.0.0.1:1", "[::1]:1", false),
            ("127.0.0.1:1", "[::ffff:127.0.0.1]:1", true),
            ("[::ffff:0.0.0.0]:1", "127.0.0.1:1", true),
        ] {
            let (a, b) = (one.parse().unwrap(), other.parse().unwrap());
            assert_eq!(overlap(a, b), expected, "{one} {other}");
            assert_eq!(overlap(b, a), expected, "{other} {one}");
        }
    }

    fn routes() -> Routes {
        let route = |path: &'static str| {
            Router::new().route(path, get(move || async move { axum::Json(path) }))
        };
        Routes {
            everywhere: route("/everywhere"),
            public: route("/public"),
            internal: route("/internal"),
        }
    }
    /// The status of the three routes.
    async fn answers(endpoint: &Endpoint) -> [u16; 3] {
        let mut found = [0; 3];
        for (status, path) in found
            .iter_mut()
            .zip(["/everywhere", "/public", "/internal"])
        {
            let request = Request::get(path).body(Body::empty());
            let answer = endpoint.router.clone().oneshot(request.unwrap());
            *status = answer.await.unwrap().status().as_u16();
        }
        found
    }

    #[tokio::test]
    async fn the_internal_routes_are_at_one_address_only() {
        let listen: SocketAddr = "127.0.0.1:1".parse().unwrap();
        let second: SocketAddr = "127.0.0.1:2".parse().unwrap();
        let (public, internal) = routes().at(listen, None, None);
        assert_eq!(public.listen, listen);
        assert_eq!(answers(&public).await, [200, 200, 200]);
        assert!(internal.is_none());

        let (public, internal) = routes().at(listen, Some(second), None);
        let internal = internal.unwrap();
        assert_eq!((public.listen, internal.listen), (listen, second));
        assert_eq!(answers(&public).await, [200, 200, 404]);
        assert_eq!(answers(&internal).await, [200, 404, 200]);
    }

    /// A registry without an owner has no internal routes.
    #[tokio::test]
    async fn a_group_without_routes_is_no_obstacle() {
        let routes = Routes {
            public: routes().public,
            ..Routes::default()
        };
        let routes = Routes::default().merge(routes.in_region("jp"));
        let (public, _) = routes.at("127.0.0.1:1".parse().unwrap(), None, None);
        let (status, answer) = get_json(&public.router, "/public", "").await;
        assert_eq!((status, answer), (200, "/public".into()));
    }
}
