# Standalone Master registry reads

Run `sirius-api-proxy registry-serve REGISTRY_CONFIG` using a private copy of
[the example](examples/master-registry.yaml). Set `SIRIUS_REGISTRY_TOKEN` to a dedicated
random bearer token. This command initializes no game client, account pool, CDN transport,
background game updater or runtime Protobuf bundle. An optional owner worker fetches only verified Master data. It can run from a directory without
`protocol/`. It shares the normal binary's TLS listener, application/access logging and
SIGINT/SIGTERM shutdown. Configuration is bounded to 64 KiB and rejects unknown fields.

A process serves one explicit region/environment/platform scope (`jp`, `hk`, `en` or `kr`) using
either immutable local file snapshots or the PostgreSQL mirror. Reserved CN is rejected before
network activity. File snapshots recorded for another region are not served. `regional_paths:
true` inserts the scope's region after `/api/v1` and `/internal/v1` (for example `/api/v1/hk`);
there are no implicit aliases. Use separate instances/listeners for different scopes.

The file backend observes CURRENT on each request. The PostgreSQL backend reads committed
state directly, so it needs no local source files. It does not initialize or mutate the
schema: first publish/import/migrate using the documented database writer, and grant the
registry role SELECT access to the existing tables. Database passwords must differ from
the registry bearer. Verified TLS, lazy bounded pooling, read deadlines and corruption
checks match [the database mirror](MASTER_DATABASE.md). Reads use the connection's
`read_timeout_seconds` (default the smaller of `timeout_seconds` and 30); with an owner worker,
its database publication uses `timeout_seconds`, so the writer budget can stay long while reads
stay short. A database outage or an expired read returns 503; there is no file fallback. Restart to rotate tokens or connection settings.

## Routes and consumers

All Master reads require exactly one `Authorization: Bearer ...` header. Missing, incorrect
and duplicate headers return 401. `/health` is public and reports process liveness, version and
`uptime_secs` (whole seconds since process start) only; it does not assert that Master data or the database is ready. Game and internal proxy
routes are absent. The optional root section `metrics` adds [`GET /metrics`](METRICS.md) with a token of
its own, which must differ from every other credential here. The owner and the notifier are in it with
their passes, failures, last success and the installed version. The optional root section `region_health`
adds [`GET /health/regions`](HEALTH.md), which says whether the synchronization and the publication of the
owner keep failing. Its `access: internal` needs an owner, whose internal token opens it. The optional
[`internal_listen`](LISTENER_TLS.md#a-second-listener-for-the-internal-routes) moves the routes of the owner,
`/metrics` and an internal `/health/regions` to a second address. Producers that notify this registry then
need that address as their `origin`; consumers of the Master data change nothing.

| Route under `/api/v1/master-data` | Meaning |
| --- | --- |
| `/manifest` | Current verified manifest |
| `/by-hash/{content_sha256}/manifest` | Retained manifest by scoped content identity |
| `/snapshots/{snapshot}/manifest` | Pinned manifest |
| `/snapshots/{snapshot}/tables/{table}/{sha256}` | Pinned original JSON bytes; table omits `.json` |
| `/bundle` or `/by-hash/{content_sha256}/bundle` | Verified tar of one complete snapshot |
| `/history?limit=20&before=...` | Backend-tagged publication history, 1–100 entries |

The standard manifest and pinned-table contract works with existing `master_sync` consumers.
Configure their `origin`, matching `regional_paths`, scope and token reference. Both backends
are tested through real HTTP consumer installation and unchanged-content reconciliation.
The registry has no dependency on a running game server.

Database manifests expose `master-<content_sha256>` as a stable virtual snapshot ID. This
adapter changes no table bytes or content identity and avoids coupling clients to a writer's
local snapshot UUID. Always use the ID returned by the registry; a local writer UUID is not
a database registry address. Retention can remove old content, producing 404. Manifest ETags
cover the adapted bytes, and manifests require revalidation. Verified table responses have
immutable private caching. Integrity verification precedes conditional 304 handling.
The optional root `http_compression: {enabled: true}` negotiates gzip/zstd on these public
routes only, never on `/health` or the internal owner routes; an encoded response sends its
ETag weak (`W/"<hash>"`), which `If-None-Match` still matches. See
[response compression](HTTP_COMPRESSION.md).

History returns `{backend, history}`. File history contains committed snapshot IDs and uses
`next_before` as its snapshot cursor; since 1.3.0 its entries also include a nullable
`resource_version`. PostgreSQL history contains decimal-string sequences, content hashes,
retention flags, `published_at` and nullable `version`, `resource_version`, `file_count` and
`total_size` (null on events written before 1.3.0, see
[MASTER_DATABASE.md](MASTER_DATABASE.md#database-mirror-read-api)); use its `next_before` sequence
cursor. Do not reuse a
cursor after changing backends. History uses private `no-store` caching. The endpoint does
not pretend that file installation chronology and database publication chronology are identical.

## Remaining registry work

The service can serve files or database state written externally or by the optional publication worker
below, and can notify consumers after the served state changes (see
[outbound consumer notifications](#outbound-consumer-notifications)). No Sekai-specific music metadata
or app-identity overrides are introduced. The standalone registry is covered by local tests and
packaged-CLI smoke tests; it is not part of the acceptance runs in production.


## Verified snapshot bundles

The two bundle routes return `application/x-tar` with `metadata/manifest.json` and only the
listed `tables/<name>.json` entries. They do not scan directories or include runtime config,
credentials, encrypted inputs, orphan files or unrelated publication records. Table JSON bytes
are preserved exactly. Headers use regular files, mode 0644, UID/GID 0 and mtime 0. Manifests
retain the backend's snapshot identity; archive entries are an export format, not a writable
Master directory or an automatically extracted import request.

The service pins one manifest, verifies every table's size/hash/JSON and builds the whole tar
in an anonymous temporary file before returning 200. A change to CURRENT cannot mix versions.
A database retention race or unreadable/corrupt file fails the request rather than returning a
successful partial archive. Build work is bounded to 120 seconds after manifest selection,
528 MiB of temporary archive bytes, and one decoded table at a time (existing 64 MiB/table and
512 MiB total source limits). Two process-wide permits cover construction and response streaming;
additional simultaneous bundle requests return 503. Temporary files and permits are dropped on
failure, disconnect or completion, including cancellation while a bounded blocking write finishes.

The table route applies the same [table read admission](MASTER_REGISTRY.md#table-read-admission)
as the proxy: 16 process-wide permits, a FIFO wait of up to 5 s, then 503 `master_unavailable`.
Malformed table requests are rejected before they queue. This gate is separate from the two
bundle permits; the tables a bundle loads count only against the bundle gate.

The response is never content-encoded. It includes exact Content-Length, an ETag covering the
actual tar bytes, Master version, scoped content hash and a safe content-derived download
filename. Bundle responses use private `no-cache`: reimporting identical file content can
change the embedded local snapshot UUID and therefore the archive bytes. Conditional 304 is considered only after full source verification
and archive construction, so it cannot conceal later corruption. Range/resume is not implemented.
Clients must still check successful HTTP completion before using or extracting a downloaded file.


## Optional owner pull and publication

Configure `owner` to synchronize from a verified Sirius Master endpoint on startup, at the
configured interval, and when an authenticated refresh or update hint arrives:

```yaml
owner:
  internal_token_env: SIRIUS_REGISTRY_INTERNAL_TOKEN
  source:
    origin: https://owner.example.invalid
    token_env: SIRIUS_MASTER_OWNER_TOKEN
    regional_paths: false
    interval_seconds: 300 # 60–86400
    timeout_seconds: 600
    request_timeout_ms: 60000
  # PostgreSQL backends require this local verified snapshot directory:
  # staging_directory: ./registry-master
  # Optional; see "Snapshot retention" in MASTER_REGISTRY.md:
  # retention:
  #   keep_snapshots: 20 # 2..10000
```

File backends synchronize into their configured serving directory and reject `staging_directory`
to avoid ambiguous ownership. PostgreSQL backends require that directory: first the worker
installs a fully verified local snapshot, then it transactionally publishes to the database.
The second step does not need the first one: see [when something fails](#when-something-fails).
With this worker enabled, the database role needs the writer's schema/publication permissions;
a SELECT-only role is suitable only for a registry without an owner worker.

`owner.retention` prunes the snapshots this owner's synchronization writes: the files backend's
serving directory, or the PostgreSQL `staging_directory`. It requires `source`, because a
local-only owner writes no snapshots, and it is independent of the upstream owner's retention.
The PostgreSQL mirror keeps its own `keep_snapshots`, counted in distinct content hashes. After
a files backend has been pruned, its history, lookup by content identity, bundles and pinned
reads stop at the retention boundary, and pruned identities answer 404.

`owner.internal_token_envs.master_notify` optionally names a second token for the producers that send
[update hints](#outbound-consumer-notifications). It opens `POST /master-data/sync` and nothing else, so
a producer needs no token that can start a refresh or a publication; see
[internal tokens for one route](DEPLOYMENT_CHECKS.md#internal-tokens-for-one-route). It must differ from
every other credential here.

Public read, internal administration and source bearer values must all differ. Database passwords
must also differ from all three. Source transport uses verified HTTPS, no ambient proxy, no redirects
or hidden retries; explicit HTTP is limited to the existing loopback-only testing policy. No game
account, game server access or runtime proto bundle is needed. Restart to rotate configuration/secrets.

| Internal route under `/internal/v1` (or `/internal/v1/{region}`) | Behavior |
| --- | --- |
| `GET /master-data/updater` | Pending/running/ready/failed/stopped, process-local last success and the [failures](#when-something-fails) |
| `POST /master-data/refresh` | Queue a coalesced source reconciliation; return 202 |
| `POST /master-data/publish` | Queue local verification/database publication without contacting the source; return 202 |
| `POST /master-data/sync` | Validate a bounded scoped `{scope, content_sha256}` hint, queue reconciliation; return 202 |

These routes exist only with an owner configured and require its internal token; the last one also takes
the token of `internal_token_envs.master_notify`. The update hint
matches the existing `master_notify` contract; point a producer's notification target at this registry.
A hint never supplies a URL, content or authority: the configured source's current manifest remains
authoritative. Acceptance means a wakeup was queued, not that publication finished. Hints during an
active transfer coalesce into a subsequent reconciliation. Wakes are process-local; startup reconciliation
and polling recover after restarts or lost notifications.

Each worker serializes its transfers. Failed source download/integrity checks preserve local CURRENT.
Failed database publication may leave a newer verified local snapshot, while the served database and
last-success status remain at their previous version. Retry reuses local verified tables and reconciles
the database by content identity. There is no file fallback for database reads. Errors expose fixed codes
without credentials, URLs or paths. Shutdown cancels in-flight owner requests/database work; the normal
snapshot and transaction cancellation protections remain in force.

Tests exercise a real HTTP owner, startup, authorization, scoped hints, source failure/recovery,
stalled-request shutdown, actual PostgreSQL insertion failure/retry, observed advisory-lock blocking
at shutdown, restart deduplication, a database that is repaired after the source has gone, and a
separately executed real 60-second periodic retry without hints.

### When something fails

Every pass has two halves: the synchronization with the source, and the verification and publication of
the installed snapshot. The second one follows also when the first one has failed. A snapshot that
PostgreSQL has refused, or that somebody has installed by hand, therefore goes out while the source is
unreachable, and consumers are notified as usual. Such a pass is still `failed` with `owner_sync_failed`.

| `error_code` | What failed |
| --- | --- |
| `owner_sync_failed` | The synchronization, whatever became of the publication |
| `local_verification_failed` | The verification of the snapshot that is served from files, also when there is none |
| `database_publish_failed` | The verification of the staged snapshot or its publication to PostgreSQL |

After a failed publication the next pass, with both halves, comes after 60 seconds. The wait doubles with
every further failure in a row, up to 30 minutes, and is never longer than the interval. A failed
synchronization alone is repeated in the interval as before. A refresh, a hint and a local publication
start a pass at once, whatever the wait.

`GET /master-data/updater` has the keys `last_checked_at`, `last_success_at`, `consecutive_failures` and
`last_error` with the meaning, the steps and the codes of
[every Master worker](MASTER_NETWORK.md#status-of-the-master-workers). `publication` has the same four for the
second half alone, and `content_sha256`, the content that it published or verified last. So `last_success`
and `last_success_at` can be old because the source is down while `publication` is up to date. The step
of a failed publication is `publish`, and its code is `snapshot` (the snapshot is missing, broken or for
another scope), `database_operation`, `timeout`, `integrity`, `configuration` or `secret_unavailable`.


### Local publication without a source

Omit `owner.source` to run a local publication worker instead of a puller:

```yaml
owner:
  internal_token_env: SIRIUS_REGISTRY_INTERNAL_TOKEN
  local_interval_seconds: 300 # optional; 60–86400, default 300
  # staging_directory: ./registry-master # required for PostgreSQL, omitted for files
```

Startup and periodic reconciliation fully verify a pinned local CURRENT. File backends already
serve installed snapshots directly, so verification does not create a new snapshot or history entry;
the local verification receipt's `changed` field is always false. PostgreSQL backends transactionally
publish local CURRENT with the existing content deduplication and retention rules. Database failures
leave published state unchanged. No game account, upstream bearer or owner URL is needed in this mode.
The refresh and source-hint endpoints return 404 without a source. Status and local publish remain
protected by the configured internal token. `local_interval_seconds` is rejected when a source is
configured; source mode uses `source.interval_seconds` without silently ignoring either setting.

`POST /master-data/publish` also works with a source configured, even when that source is unavailable.
It queues local work on the same serial worker; it does not pull, alter local CURRENT or accept files
from the caller. A 202 acknowledges process-local queued work; inspect status for completion. Concurrent
local-publish and source-refresh requests are coalesced separately: local publication runs first, followed
by the requested source reconciliation. Periodic source reconciliation may subsequently install newer
source content. Failed local verification retains last success and never publishes corrupted tables.


## Outbound consumer notifications

The original registry notifies subscribers after publishing. Configure `notify` to send the existing
bounded `{scope, content_sha256}` update hint to other registries or proxies that pull from this one:

```yaml
notify:
  interval_seconds: 30        # 10–3600 retry/reconciliation interval
  request_timeout_ms: 5000    # 100–30000
  targets:                    # 1–16, unique names
    - name: replica-a
      origin: https://replica-a.example.invalid
      token_env: SIRIUS_REPLICA_A_NOTIFY_TOKEN # the consumer's master_notify or internal token
      regional_paths: false
```

The announced hash is always the state this process serves: CURRENT for files and the committed
current document for PostgreSQL. A snapshot staged locally whose database publication failed is
therefore never announced. The notifier runs at startup, after each successful publication of the owner,
also in a pass whose synchronization failed, and at the retry interval. Every target is attempted independently; a target
that accepted a hash is not sent it again, while failed targets retry. Without an `owner` the
notifier still announces externally written state on its interval. Notification never modifies
publication state.

Hints only wake a consumer; it still fetches and verifies the manifest from its configured source.
Acceptance (202 `{"status":"accepted"}`) is not synchronization success, and delivery is not
exactly-once: acknowledgement state is process-local, so a restart may resend the current hint.
Consumers must keep periodic polling. Transport uses verified HTTPS, no ambient proxy, no redirects
or hidden retries, and bounded replies; `allow_http` is an explicit testing opt-in.

Notification tokens must differ from the registry read token, internal token, source token and
database password. With an owner, `GET /internal/v1[/{region}]/master-data/notifications` (internal token)
reports `pending`, `ready`, `retrying`, `unavailable` or `stopped`, the served content hash and each
target's name and accepted hash, without origins, credentials or paths. It has the same
`last_checked_at`, `last_success_at`, `consecutive_failures` and `last_error` as the owner. The step is
`manifest` with the code `served_state_unavailable`, or `publish` with `delivery_incomplete`. Shutdown
cancels an in-flight delivery.

Tests cover a real consumer woken by a local publication with 86400 s consumer polling and 3600 s
notifier retry, partial failure retry without resending, missing served state, stalled delivery
shutdown, credential separation and policy bounds; an optional PostgreSQL test proves a staged
snapshot is not announced while database publication fails and is announced after recovery.
