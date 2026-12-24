//! Bounded access logging and explicit trusted-hop resolution. Never logs raw URLs.
use crate::request_id::{route, RequestId};
use axum::{
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderName},
    middleware::{self, Next},
    response::Response,
    Router,
};
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use sirius_core::problems::Problems;
use sirius_telemetry::sink::{Format, Output};
use std::{
    io::{self, Write},
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Instant,
};
use tracing_appender::non_blocking::{NonBlocking, WorkerGuard};

fn queue_capacity() -> usize {
    4096
}
fn proxy_header() -> String {
    "x-forwarded-for".into()
}
#[derive(Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub format: Format,
    #[serde(deserialize_with = "sirius_telemetry::sink::output")]
    pub output: Output,
    pub queue_capacity: usize,
    pub trusted_proxies: Vec<String>,
    pub proxy_header: String,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            format: Format::default(),
            output: Output::default(),
            queue_capacity: queue_capacity(),
            trusted_proxies: vec![],
            proxy_header: proxy_header(),
        }
    }
}
impl Config {
    pub fn validate(&self) -> io::Result<()> {
        self.trust()?;
        self.output
            .validate(self.queue_capacity)
            .map_err(|_| invalid())
    }
    pub fn check(&self, problems: &mut Problems) {
        problems.unless(
            self.trusted_proxies.len() <= 128,
            "trusted_proxies",
            "must have at most 128 entries",
        );
        problems.unless(
            trusted_header(&self.proxy_header).is_some(),
            "proxy_header",
            "must be the name of a header that proxies add, not of one with credentials",
        );
        for (index, proxy) in self.trusted_proxies.iter().enumerate() {
            problems.unless(
                proxy.parse::<IpNet>().is_ok(),
                &format!("trusted_proxies[{index}]"),
                "must be a network such as 10.0.0.0/8",
            );
        }
        for fault in self.output.faults(self.queue_capacity) {
            problems.push(fault.setting(), fault.to_string());
        }
    }
    fn trust(&self) -> io::Result<Trust> {
        if self.trusted_proxies.len() > 128 {
            return Err(invalid());
        }
        let header = trusted_header(&self.proxy_header).ok_or_else(invalid)?;
        let proxies = self
            .trusted_proxies
            .iter()
            .map(|p| p.parse().map_err(|_| invalid()))
            .collect::<io::Result<Vec<IpNet>>>()?;
        Ok(Trust { proxies, header })
    }
}
/// The header that names the client. Those with another meaning are no assertion about an address.
fn trusted_header(name: &str) -> Option<HeaderName> {
    let header = HeaderName::from_bytes(name.as_bytes()).ok()?;
    let other = ["authorization", "proxy-authorization", "cookie", "host"];
    (!other.contains(&header.as_str())).then_some(header)
}
fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "invalid access log configuration",
    )
}
struct Trust {
    proxies: Vec<IpNet>,
    header: HeaderName,
}
impl Trust {
    fn trusted(&self, ip: IpAddr) -> bool {
        self.proxies.iter().any(|p| p.contains(&ip))
    }
    fn resolve(&self, peer: Option<IpAddr>, headers: &HeaderMap) -> Option<IpAddr> {
        let mut candidate = normalize(peer?);
        let original = candidate;
        if !self.trusted(candidate) {
            return Some(candidate);
        }
        let mut values = headers.get_all(&self.header).iter();
        let Some(value) = values.next() else {
            return Some(candidate);
        };
        if values.next().is_some() || value.as_bytes().len() > 4096 {
            return Some(candidate);
        }
        let Ok(value) = value.to_str() else {
            return Some(candidate);
        };
        let entries: Vec<_> = value.split(',').collect();
        if entries.len() > 32 {
            return Some(candidate);
        }
        let Some(addresses) = entries
            .iter()
            .map(|p| p.trim().parse::<IpAddr>().ok().map(normalize))
            .collect::<Option<Vec<_>>>()
        else {
            return Some(candidate);
        };
        for address in addresses.into_iter().rev() {
            if !self.trusted(candidate) {
                break;
            }
            candidate = address;
        }
        Some(if value.is_empty() {
            original
        } else {
            candidate
        })
    }
}
fn normalize(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v) => v.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        _ => ip,
    }
}
#[derive(Clone, Copy)]
pub struct ClientIp(pub Option<IpAddr>);
struct Inner {
    config: Config,
    trust: Trust,
    writer: NonBlocking,
    _guard: WorkerGuard,
}
#[derive(Clone)]
pub struct AccessLog(Arc<Inner>);
impl AccessLog {
    pub fn new(config: Config) -> io::Result<Self> {
        let trust = config.trust()?;
        let (writer, guard) = config
            .output
            .open(config.queue_capacity)
            .map_err(|_| invalid())?;
        Ok(Self(Arc::new(Inner {
            trust,
            config,
            writer,
            _guard: guard,
        })))
    }
    pub fn wrap(&self, router: Router) -> Router {
        router.layer(middleware::from_fn_with_state(self.clone(), access))
    }
    fn dropped_records(&self) -> usize {
        self.0.writer.error_counter().dropped_lines()
    }
}
#[derive(Serialize)]
struct Record {
    timestamp: String,
    request_id: String,
    method: String,
    route: String,
    peer_ip: Option<IpAddr>,
    client_ip: Option<IpAddr>,
    status: Option<u16>,
    outcome: &'static str,
    duration_ms: u64,
    queue_dropped_records: usize,
}
struct Pending {
    log: AccessLog,
    record: Record,
    start: Instant,
}
impl Drop for Pending {
    fn drop(&mut self) {
        self.record.duration_ms = self.start.elapsed().as_millis().min(u64::MAX as u128) as u64;
        self.record.queue_dropped_records = self.log.dropped_records();
        let mut line = match self.log.0.config.format {
            Format::Json => match serde_json::to_vec(&self.record) { Ok(bytes) => bytes, Err(_) => return },
            Format::Text => format!("{} id={} peer={} client={} method={} route={:?} status={} outcome={} duration_ms={} queue_dropped_records={}",
                self.record.timestamp, self.record.request_id,
                self.record.peer_ip.map_or_else(|| "-".into(), |p| p.to_string()),
                self.record.client_ip.map_or_else(|| "-".into(), |p| p.to_string()),
                self.record.method, self.record.route,
                self.record.status.map_or_else(|| "-".into(), |s| s.to_string()),
                self.record.outcome, self.record.duration_ms, self.record.queue_dropped_records).into_bytes(),
        };
        line.push(b'\n');
        let _ = self.log.0.writer.clone().write_all(&line);
    }
}
async fn access(State(log): State<AccessLog>, mut request: Request, next: Next) -> Response {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|p| normalize(p.0.ip()));
    let client = log.0.trust.resolve(peer, request.headers());
    let id = RequestId::of(&mut request);
    let route = route(&request).to_owned();
    let method = request.method().as_str();
    let method = if matches!(
        method,
        "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS" | "CONNECT" | "TRACE"
    ) {
        method.to_owned()
    } else {
        "OTHER".into()
    };
    request.extensions_mut().insert(ClientIp(client));
    let mut pending = Pending {
        log,
        start: Instant::now(),
        record: Record {
            timestamp: chrono::Utc::now().to_rfc3339(),
            request_id: id.as_str().to_owned(),
            method,
            route,
            peer_ip: peer,
            client_ip: client,
            status: None,
            outcome: "cancelled",
            duration_ms: 0,
            queue_dropped_records: 0,
        },
    };
    let mut response = next.run(request).await;
    pending.record.status = Some(response.status().as_u16());
    pending.record.outcome = "response";
    response.headers_mut().insert(
        "x-request-id",
        id.as_str().parse().expect("generated UUID header"),
    );
    response
}
