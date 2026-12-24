# Node routing

Configure `node_routing` per region to route existing public game queries between the local
client and remote Sirius API nodes. Omitting it preserves local-only behavior. Remote nodes
must enable their dedicated `peer_token_env`; see [PEER_QUERIES.md](PEER_QUERIES.md).

```yaml
node_routing:
  local_priority: 0 # null excludes local execution from public query selection
  timeout_ms: 20000 # whole logical request, including admission and all targets
  max_inflight: 64
  failure_threshold: 3
  cooldown_ms: 30000
  transport:
    connect_timeout_ms: 5000
    request_timeout_ms: 20000
    max_response_bytes: 16777216
  targets:
    - name: secondary
      origin: https://secondary.example.invalid
      token_env: SIRIUS_JP_SECONDARY_PEER_TOKEN
      priority: 10
      regional_paths: true # false for a single-region peer deployment
      allow_http: false
```

Lower priorities run first. Local wins equal-priority ties; remote ties preserve configuration
order. At most 16 remote targets are allowed, with unique names and destinations. `local_priority:
null` plus at least one remote supports a public-query frontend without local game accounts.
The normal region, endpoint, client version and protocol configuration still identify the game
contract; no fabricated account or protocol is required. An empty target set with local disabled
is an error. Restart after changing routing configuration or token environment values.

Every peer request carries the selected region, environment, platform, client version and exact
semantic protocol fingerprint. Global nodes route the same operations as JP plus server
discovery (see [Global operations](REGIONS.md#global-operations)); shared HK/EN/KR schemas do
not merge their identities. CN is reserved. Outgoing peer
credentials cannot reuse public/admin/game/CDN/updater credentials or credentials for another
region. A region's dedicated peer credential may be shared among its cooperating nodes.

## Failover and health

All target attempts and admission share one absolute deadline. Request/connect/body bounds still
apply to each HTTP peer attempt. Anonymous reads can continue after target transport/protocol
failures while budget remains. Authenticated queries continue only when the attempt is known not
to have executed: connection failure, contract/capability rejection, an explicit account
admission rejection before game dispatch, which also covers an executor whose
[upstream path is open](REQUEST_POLICY.md#upstream-path-health) (no wire change), or, since
1.3.0, an HTTP 400, 401, 404, 405, 413, 415 or 422 answer from the peer route, which a Sirius
executor (1.2.0 onward) sends only before dispatch
([pre-dispatch statuses](PEER_QUERIES.md#pre-dispatch-http-statuses)). A wrong peer token, a
peer route or region the node does not serve (including a 1.1.x node or a `regional_paths`
mismatch), and an operation an older executor does not know during a rolling upgrade are
therefore served by the next node. These answers still count as target failures and cool the
node down; their body is never read, and `upstream_transport` is returned if no node completes.
Ambiguous timeout/transport/protocol failures and every other peer HTTP status (3xx, 403, 408,
409, 429 and 5xx included) return immediately for authenticated reads. This assumes that an
HTTP intermediary between nodes answers those seven statuses only while receiving a request,
never after forwarding it; nginx, Caddy, Cloudflare and Envoy report upstream-phase failures as
502/503/504. No concurrent hedging or same-target retry is performed by
the router. The executing node retains its existing local anonymous retry policy.
Before any target is chosen, identical concurrent public reads (same identity, protocol
generation and operation; rankings only with `upstream.coalesce_public_reads`) share one routed
execution: one router admission and at most one peer POST per target, whose outcome, error or
observation answers every joined request (see
[shared in-flight reads](REQUEST_POLICY.md#shared-in-flight-reads)). This is not hedging: no
extra request is sent.

Game gRPC outcomes, including maintenance/unavailable results, and `not_found` (a
looked-up player that does not exist) are terminal rather than presumed target failures. A peer
reports maintenance as its gRPC status plus `observation.maintenance` (describing that call); the
caller answers 503 `maintenance` (a 1.2.3 caller answers 502), so the wire format is unchanged.
Target failures increment a passive counter; after the threshold they enter
cooldown. An expired cooldown admits one probe while other calls use remaining targets. Successful
execution or a valid game outcome resets the counter. Cancelling a probe releases its slot.
Health is in-memory and resets on process restart. If every target is cooling down, the request
returns unavailable. Bounds: 100..300000 ms total timeout/cooldown, 1..4096 inflight calls and
1..100 failures before cooldown.

`GET /internal/v1/nodes` (or `/internal/v1/{region}/nodes`) requires the administrative token and
shows ordered names, priorities, failure counts, probe status and remaining cooldown. Origins,
credential references and values are not returned. The public bearer cannot access this status.

Health changes are logged once per transition, with the configured node name and the stable
error `code` of the failure (never an origin or credential): `node_router_ready` (info, at
startup), `node_cooldown_started` and `node_probe_failed` (warn, with `cooldown_ms`),
`node_recovered` (info) and `node_unavailable` (warn, for each call that no node completed,
including every call while all nodes cool down). Every target
failure is also logged at debug as `node_target_failed` with `failover` (whether another node is
tried). Since 1.3.0 `node_target_failed`, `node_cooldown_started` and `node_probe_failed` also
carry the peer's HTTP `status` when it answered a non-200 one (a number, never its body), so a
401 or 404 misconfiguration is visible without debug logging.

## Scope

System/version, server discovery, announcements, public profiles, event decks and ranking routes
use this router. Incoming peer queries execute locally even if this node has routing configured,
so peers cannot form forwarding loops. Account inspection/reload, protocol management, Master
storage/updating, resource snapshots and asset-dispatch workers remain local. In particular,
`local_priority: null` controls public queries; it does not disable explicitly configured local
background workers. Master table HTTP reads remain local snapshot reads.

`/system` returns the selected executor's observation. Remote observations never update the local
resource snapshot, account pool or CDN credentials. Each executor owns its local response cache;
there is no new shared cross-node cache. The router's own admission (`max_inflight`) still applies
to every routed query; a response-cache hit skips only the executor GameClient's admission
([hits before admission](RESPONSE_CACHE.md#hits-before-admission)). Ranking account-relative fields remain stripped at the
public boundary. Schema reload changes the identity used for subsequent peer requests; an old
identity queued at the executor is rejected before dispatch.

Service routing is covered by local integration tests; multi-node failover has not been exercised
in a production deployment. Only the public route handlers go through the router, `QueryService` in
`crates/sirius-routing/src/service.rs`. Everything that calls `GameClient` directly, such as the
routes for accounts and the workers of a region, deliberately stays on this node.
