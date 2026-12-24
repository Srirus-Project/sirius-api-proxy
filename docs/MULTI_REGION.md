# Multi-region service

Use `SIRIUS_CONFIG_PATH=sirius-multi-region-config.yaml` with a copy of
`sirius-multi-region-config.example.yaml`. The example contains JP, HK, EN and KR;
remove regions you do not operate. Global CDN roots are the first line of each region's
verified server list; supply the corresponding environment secrets.

The top-level `listen` binds one HTTP listener, or HTTPS when [top-level TLS](LISTENER_TLS.md) is
configured. An optional
[`internal_listen`](LISTENER_TLS.md#a-second-listener-for-the-internal-routes) moves the internal
routes of all regions to a second address. `regions` maps region names to the same client settings
used by a single-region file, excluding `listen`, `internal_listen`, `tls`, `access_log`,
[`http_compression`](HTTP_COMPRESSION.md), [`metrics`](METRICS.md) and [`region_health`](HEALTH.md),
which are set once at the root. Each map key must match its client's region. A deprecated `tw` key
is read as `hk` ([the `hk` identifier](REGIONS.md#the-hk-identifier)); a map with both is rejected.
Empty maps, unknown settings, nested listeners, CN and mismatched known service roots fail at
startup before binding the listener. Paths remain relative to the process working directory, as in
single-region mode.

| Scope | Example |
| --- | --- |
| Public API | `GET /api/v1/jp/regions` |
| Version query | `GET /api/v1/en/system` |
| Internal snapshot | `GET /internal/v1/jp/resources/snapshot` |
| Protocol status/reload | `GET /internal/v1/kr/protocol`, `POST /internal/v1/kr/protocol/reload` |
| Process liveness | `GET /health` |
| Whether each region can do its work, when [configured](HEALTH.md) | `GET /health/regions` |

All existing resource suffixes are available under each region's prefix. Operations a
region does not support (for example `servers` on JP) return 501 without an upstream call. There is no implicit default
region route in this mode: `/api/v1/system` and unconfigured regions return 404.
Health is unauthenticated process liveness, not proof that every game server is ready. Its
`uptime_secs` counts whole seconds since the process started, shared by all regions.

Each region owns its client, protocol generation, observations, snapshot, game account
and session lock. Protocol reload affects only the selected region. Master workers
are created per region (JP, HK, EN, KR) and share graceful service shutdown. Each region needs
distinct Master directories, Git state directories, Git remotes and Git tokens; see
[the publisher example](examples/master-publisher.yaml). Configure game credentials
only for their owning region. Never copy JP credentials into Global settings. HK, EN and KR
profiles may reference the same Global identity file: each server keeps its own player and
session ([Global accounts](ACCOUNTS.md#global-accounts)).

Each route uses that region's API or internal token. Use distinct tokens across regions
for independent authorization; deliberately reusing a token grants access to all
regions configured with it. An API token equal to any region's internal token is
rejected, including cross-region collisions. A region can have two more
[internal tokens for one route each](DEPLOYMENT_CHECKS.md#internal-tokens-for-one-route); regions may
share those for the same purpose, and no other credential may equal one of them. Tokens and clients are
validated before listening. Changing regions, account identity or deployment settings requires restart.

Existing single-region files and `/api/v1/...`, `/internal/v1/...` routes remain supported.
Omitted single-region `listen` defaults to `127.0.0.1:9999`. The `master-update` one-shot
command requires a single-region file; `master-import` retains its offline interface.

For the asset updater, set `regional_routes: true`, the intended `region`, the proxy's
origin in `game_api_root`, and that region's token references. Both version refresh
and snapshot requests then use the region prefix. Leave `regional_routes: false`
(the default) when talking to a legacy single-region deployment. Snapshot region,
platform, protocol and credential checks remain mandatory in either mode. The updater has
one `game_api_root` for both requests, so read
[what it needs before the internal routes move](LISTENER_TLS.md#changing-a-running-deployment)
if you want to set `internal_listen`.
