# Optional Master database mirror

`master-db-import` verifies a pinned local Master snapshot, then publishes its manifest and
all JSON tables to PostgreSQL in one transaction. The API continues reading its existing
file snapshots. A database outage cannot roll back local `CURRENT` or delete local files.
This command needs no game account, API token or CDN key.

```sh
export SIRIUS_MASTER_DATABASE_PASSWORD='replace-with-a-dedicated-password'
sirius-api-proxy master-db-import docs/examples/master-database.yaml
```

Set `source`, scope and database connection fields in a private copy of the example. JP, HK,
EN and KR share the verified Master format; the source must pass existing manifest/table
verification and be recorded for the scope's region.
The configured scope must match the source deployment's region/environment/platform.

Transport defaults to TLS with CA and hostname verification, using the bundled WebPKI trust roots
or an explicit `root_certificate`. `plaintext_loopback: true` is permitted only for literal
loopback IPs (for a local test database or separately secured tunnel); it rejects DNS names
and non-loopback hosts. Passwords are loaded from the named environment variable; connection
strings and raw database errors are never printed. Ambient libpq variables that SQLx would
otherwise carry into the connection (`PGSSLROOTCERT`, `PGSSLCERT`, `PGSSLKEY`, `PGOPTIONS`) are
rejected to prevent importing trust roots, client certificates, keys or server options
unintentionally. `PGHOSTADDR` is rejected when it holds an IP address and the configured `host` is a
DNS name, because SQLx would connect there instead. `PGHOST`, `PGPORT`, `PGUSER`, `PGPASSWORD`,
`PGDATABASE`, `PGSSLMODE` and `PGAPPNAME` are always replaced by the explicit configuration,
`PGPASSFILE` is never read, and server installation variables such as `PGDATA`, `PGBIN` or
`PGROOT` are ignored, so hosts with PostgreSQL installed or `psql` defaults configured keep
working.

## Stored data and consistency

The database role needs permission to create the four `public.sirius_master_*` tables and
indexes on first use. Use a database dedicated to this service. SQLx query logging is disabled;
identifiers are fixed and all data values use bound parameters.

- `sirius_master_snapshots`: immutable verified manifest, keyed by scope and content hash.
- `sirius_master_documents`: exact original JSON bytes and SHA-256 plus a JSONB representation.
  A GIN index supports PostgreSQL JSON containment queries without game-specific schemas.
- `sirius_master_current`: current hash for each scope.
- `sirius_master_history`: ordered publication events, retained independently of document retention.
  Since 1.3.0 each event also records its Master `version`, asset `resource_version`, file count and
  plaintext byte total.

Scope is the serialized `{region, environment, platform}` object. A scoped publish, history
entry, current-pointer switch and retention are atomic. An advisory transaction lock serializes
writers and initial schema creation. Only one connection is used per import. The configured
`timeout_seconds` (default 120, 1–600) bounds publication, import and migration end to end and
sets their server statement/lock deadlines.
`read_timeout_seconds` (1–600; defaults to the smaller of `timeout_seconds` and 30) is the
separate deadline for HTTP and standalone registry reads. It bounds each read end to end,
including connecting and verification, and sets that read connection's server
`statement_timeout` and `lock_timeout`, so an abandoned read or one queued behind a lock is
cancelled by PostgreSQL too. It is independent of `timeout_seconds` and may exceed it. An expired
read answers 503 `master_unavailable`; there is no circuit breaker and no fallback to files.
Local source verification precedes connection establishment; it retains the existing Master
size/depth limits and loads the pinned snapshot into memory.

Identical current content is verified against existing stored bytes and JSONB, then acknowledged
without a new history event. Reimported local snapshot UUIDs do not create duplicate content.
Corrupt existing database content fails closed. Retrying after an uncertain commit reconciles
using content identity; it does not blindly append another publish event. Explicitly importing
older local content can intentionally make that content current again.

`keep_snapshots` defaults to 20 (range 1–10000) per scope, ordered by latest publication.
`max_read_connections` (default 4, range 1–64) sizes the lazily opened read pool used by HTTP and
standalone registry reads. Waiting for a read connection is capped at 5 s (or the read deadline
if shorter), so an exhausted pool surfaces as 503 after at most 5 s. Publication, import and migration always use a single connection because
each runs as one serialized, advisory-locked transaction; a larger writer pool would add nothing.
Pruning deletes old database documents through foreign keys, preserves current and other scopes,
and leaves historical event hashes and every local file intact. History is not automatically
pruned. PostgreSQL JSONB's supported numeric/string range still applies; a value PostgreSQL
cannot represent causes transaction rollback even though exact JSON bytes are also retained.

### Schema creation and changes

Every publication first looks up the tables, their indexes and the history columns of 1.3.0 in the
catalog, with one query under the advisory lock. While they are all there it runs no statement that
defines anything. It then takes only the locks that writing rows takes, so it neither waits for a
plain `VACUUM` of these tables nor holds one up, and other sessions can write rows meanwhile. If
something is missing, the publication creates it in its own transaction, under the same advisory
lock. Services that start together on an empty database therefore do not conflict, and a failed first
publication leaves nothing behind. A migration does the same and then also creates its receipt table.

Up to 1.3.7 every publication repeated the statements. Even without anything to create, `CREATE INDEX
IF NOT EXISTS` kept a `SHARE` lock on the documents and the history until the transaction ended.

### Schema upgrade from 1.2

The first 1.3 publication or migration adds the four nullable history columns in its transaction.
PostgreSQL does not rewrite the table for them, but the `ALTER TABLE` holds an exclusive lock on
`sirius_master_history` until that transaction commits, so history reads wait for it (up to their
deadline) once. Later publications find the columns and do not alter the table again. The role
must own the table, which is the case when the service created it. Otherwise that publication
fails with the sanitized database error until an owner runs, once:

```sql
ALTER TABLE public.sirius_master_history ADD COLUMN IF NOT EXISTS version TEXT,
 ADD COLUMN IF NOT EXISTS resource_version TEXT, ADD COLUMN IF NOT EXISTS file_count BIGINT,
 ADD COLUMN IF NOT EXISTS total_size BIGINT;
```

Mixed versions are safe during a rollout. A 1.2.x reader ignores the new columns, and a 1.2.x
writer names its columns, so its events read back with null metadata. A 1.3 reader also reads a
table that has not been upgraded yet, reporting null metadata. Downgrading leaves the extra
columns in place, where they are harmless.

## Background publication

Configure `master_database` on a JP, HK, EN or KR single-region configuration or profile of a
multi-region deployment. `master_directory` must be set. The connection fields match the CLI example:

```yaml
master_directory: ./master
master_database:
  interval_seconds: 300 # 10–86400; startup always reconciles CURRENT
  connection:
    host: database.example.invalid
    database: sirius_master
    username: sirius_master
    password_env: SIRIUS_MASTER_DATABASE_PASSWORD
    timeout_seconds: 120
    read_timeout_seconds: 30
    keep_snapshots: 20
    max_read_connections: 4
```

Successful in-process Master installations wake the database worker independently of Git and
consumer notifications. External file imports are found on the next interval. Notifications
coalesce; only one import runs per profile. Failures preserve local CURRENT and the last successful
receipt, then retry periodically. Shutdown cancels active database work and waits for the worker;
restart rechecks content identity, including recovery from an uncertain commit.

`GET /internal/v1/master-data/database` (or the regional internal prefix) requires the internal
token and returns `disabled`, `pending`, `running`, `ready`, `failed` or `stopped`, plus the last
successful receipt and static error code where applicable. It never returns connection settings,
passwords or filesystem paths. Last-success status is process-local and rebuilt after restart.

Use a dedicated database password distinct from API, internal, game, CDN, peer, updater,
notification and Git credentials in every deployment profile. Profiles may share database
credentials deliberately; rows remain scoped by region/environment/platform. CN is
rejected. Other service functions do not require the database to be up.

The [standalone registry](REGISTRY_SERVICE.md) serves the same tables with `backend: {kind: postgres}`
and, with an `owner`, also publishes to them. Only PostgreSQL is implemented; no database fallback
occurs.

The optional test `master_database_postgres_atomic_history_retention_integrity_and_retry` requires
an isolated PostgreSQL server with a `sirius_test` database and `postgres` user. Set
`SIRIUS_TEST_POSTGRES_PORT` and `SIRIUS_TEST_POSTGRES_PASSWORD`, then run it with `--ignored`.
It creates synthetic scoped data, injects a document-insert failure, exercises lock timeout and
cancellation, verifies concurrent deduplication, retention/isolation and corruption refusal,
and checks that verified TLS refuses a plaintext-only server. It also checks that a pruned event
keeps its version, file count, byte total and publication time. Never point it at production.

`master_database_postgres_steady_state_publish_takes_no_history_lock` publishes while another
transaction reads the history table, proving that an upgraded schema is never altered again.
`master_database_steady_state_publication_defines_and_locks_no_table` publishes, repeats and prunes
in a database that refuses every defining statement, while another session holds the strongest lock
on each table that still lets rows be written. `master_database_tables_are_the_same_from_every_start`
lets two publishers start together on an empty and on a 1.2 database, and
`master_database_missing_tables_columns_and_indexes_are_created` removes one thing at a time. These
three create and drop databases of their own named `sirius_schema_*`, so their user must be a
superuser.
`master_database_history_reads_legacy_schema_and_upgrades` temporarily sets the history table
aside, recreates the 1.2 table, reads a 1.2 event, upgrades through a publication and writes an
event the way a 1.2.x writer does. It restores the original table afterwards.

The optional `master_database_worker_start_wake_retry_auth_and_shutdown` test exercises real
startup publication, independent update hints, a failed database insert followed by timed recovery,
internal route authorization/redaction, and shutdown during a blocked database transaction.
The PostgreSQL tests serialize their schema-failure fixtures within the test process.

## Database mirror read API

These routes use the public API bearer and the configured profile's scope. For multi-region
services insert the region after `/api/v1`. They read the database mirror explicitly; the existing
file snapshot endpoints retain their behavior. A configured mirror may lag local installation;
check its internal publication status when freshness matters.

| Route | Result |
| --- | --- |
| `GET /api/v1/master-data/database/manifest` | Current database manifest |
| `GET /api/v1/master-data/database/by-hash/{hash}/manifest` | Retained manifest by content hash |
| `GET /api/v1/master-data/database/by-hash/{hash}/tables/{name}` | Exact table JSON; name omits `.json` |
| `GET /api/v1/master-data/database/history?limit=50&before=123` | Newest-first publication events |

Use `content_sha256` from the manifest to pin table requests. A table response contains the
original bytes, `x-master-version` and a hash ETag. Manifest ETags cover the whole manifest;
manifest responses use `private, no-cache` because a pruned then republished content hash can
have a different local snapshot UUID. Tables use immutable private caching. Hash verification
runs before conditional 304 handling, so invalid stored bytes cannot be hidden by an old ETag.
With [response compression](HTTP_COMPRESSION.md) negotiated, an encoded response sends the ETag
weak (`W/"<hash>"`); weak `If-None-Match` values still match.

A missing/pruned hash or unlisted table is 404. Missing configured database, connection failure,
missing listed table, oversized or corrupt content is 503. There is no fallback to local files.
A table read that cannot be admitted within 5 s (see
[table read admission](MASTER_REGISTRY.md#table-read-admission)) is also 503. That wait comes
before the read deadline, so a table read can take up to 5 s plus `read_timeout_seconds`;
manifest and history reads are not admitted and keep the read deadline alone.
Manifest/table reads share a repeatable-read, read-only transaction, preventing retention or
current-pointer changes from mixing versions within a response. Manifest and payload reads are
bounded to 1 MiB and 64 MiB respectively on the database side before allocating response bytes.

History returns `entries` containing decimal-string `sequence`, `content_sha256`, `retained`,
`published_at`, `version`, `resource_version`, `file_count` and `total_size`, plus optional
`next_before`. Pass that cursor as `before` on the next request. Pages have 1–200 entries; new
publications do not shift an existing sequence cursor. Events remain after payload retention, with
their metadata, and `retained` reflects availability when that page was read. History has
`no-store` caching. Sequence identifiers are global database IDs; gaps within a scope are expected.

`published_at` is an RFC 3339 UTC time: the database transaction time for a publication, or the
original file publication time for a migrated event. The other four fields describe the snapshot
as it was published and are always present, but may be null:

- `version`, `file_count` and `total_size` are null together on events written before 1.3.0 or by a
  1.2.x writer. Older events are not backfilled.
- `resource_version` is null when no asset version was recorded. It is taken from the published
  manifest when the event is written; a later publication of identical tables that records an asset
  version updates the retained manifest but not earlier events.

A stored event with invalid metadata (an unsafe version, a partial set of fields or impossible
totals) fails the page closed with 503, like an invalid hash. Values are never echoed.

Each profile lazily opens a shared pool of at most four read connections; publication uses its
separate single connection. The configured database deadline includes pool admission. Restart
the service when rotating database settings/passwords so the read pool uses the new values.
The pool is initialized on the first authenticated valid request, not during configuration checks.

The optional `master_database_read_http_integrity_retention_history_and_scope` test uses real
PostgreSQL through the actual HTTP router. It covers pinned bytes without local CURRENT,
conditional reads, pruning/history pagination across new publication, history metadata, scope
isolation, corrupt and oversized rows, and database outage without local fallback.

## One-time committed file-history migration

Run `sirius-api-proxy master-db-migrate DATABASE_CONFIG` with the same private configuration
as `master-db-import`. Stop or leave disabled the background database publisher until migration
completes. The selected database scope must be empty: existing snapshots, current pointers or
history cause refusal, including a scope previously populated by `master-db-import`. Other
scopes are untouched. This command does not merge databases or overwrite existing publications.

The migration pins local CURRENT and follows its predecessor chain, oldest first, up to 10000
committed snapshots. It never discovers staging/orphan directories by scanning. Every historical
table is verified before connecting, and each snapshot is verified again as it is written. Only
one decoded snapshot is held at a time; local files and CURRENT remain unchanged. New local
installations after the plan is pinned belong to a later normal publication. Missing or corrupt
history and cycles fail closed. A legacy snapshot without a publication record ends the chain;
`legacy_boundary: true` reports that older chronology is unknown. After file
[snapshot retention](MASTER_REGISTRY.md#snapshot-retention) has pruned the directory, the chain
ends at the recorded retention boundary: only the retained window is migrated and the receipt
includes `retention_boundary: true` (omitted when false).

Schema initialization, all events and documents, retention, current and a durable migration
receipt commit in one transaction. Original publication times are preserved to PostgreSQL's
microsecond precision; the legacy boundary's unknown time uses the migration transaction time.
Repeated consecutive content still preserves each committed file publication as an event.
`keep_snapshots` retains the most recently published distinct content hashes, while every event
remains. Migrated events carry each snapshot's version, recorded asset version, file count and
byte total. The additional `public.sirius_master_migrations` table stores the scoped source-plan
hash, head, publication count and legacy-boundary flag. It contains no credentials or paths.
The source-plan hash keeps the 1.2 format: it covers each entry's snapshot, version, content hash,
publication time, file count and byte total, not `resource_version`, so scopes migrated by 1.2.x
still replay. A retention boundary is part of the plan (serialized only when true), so plans of
never-pruned directories keep their 1.2 hash and no receipt column is added.

Retrying the same source plan returns `changed: false` without duplicating events or rewinding
subsequent database publications. A different plan in a previously migrated scope is refused;
use normal publication for subsequent updates. Pruning locally after migration likewise changes
the plan, so a rerun is refused exactly as after a new publication. The receipt acknowledges the completed migration,
not a new integrity audit of data changed afterward. Retrying requires the original source chain
to remain available and valid. Keep the files until migration has been confirmed.

The database deadline includes lock admission and all transactional source rereads/writes; the
initial local verification happens before that deadline. Timeout, cancellation, invalid JSONB
or any write failure rolls back the transaction. An interrupted response after commit is resolved
by the durable receipt. Database writers use the same advisory lock, including background imports.

The optional PostgreSQL migration test injects a failure at the final receipt insert and verifies
that no partial snapshots, documents, history, current or receipt survive. It also covers canceled
lock admission, concurrent identical migration, exact chronology and event metadata, the 1.2
receipt format, retention, occupied-scope refusal, scope isolation and receipt replay after a newer
publication. Default tests cover corrupt historical tables, cycles, orphan exclusion, the explicit
legacy boundary, the frozen receipt format and history row validation without connecting to a
database.
