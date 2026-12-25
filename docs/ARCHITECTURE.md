# Architecture

The source is a Cargo workspace. The package `sirius-api-proxy` in the root is the program: it reads the
configuration, builds the services and holds the commands. Everything that a service does is in a
library crate in `crates/`, and each of them has one responsibility. A crate can only use what its
manifest names, so the compiler keeps the borders.

- [Crates](#crates) lists them with their dependencies.
- [Ports](#ports) shows how two crates work together that must not know each other.
- [Calls](#calls), [Master data](#master-data) and [Start and stop](#start-and-stop) follow the work
  through the crates.
- [Rules](#rules) and [Adding a crate](#adding-a-crate) keep it this way.

The documentation of a crate begins in its `src/lib.rs`, which also names the order of its modules.

## Crates

A crate depends only on crates of lower layers. The last column is complete for the crates of this
repository.

| Layer | Crate | Responsibility | Uses |
| --- | --- | --- | --- |
| L0 | `sirius-core` | Facts and small tools that every layer shares: regions and protocol families, scopes, the error type with its codes, the list of configuration problems, the RPC table, names, header values, digests, secrets, private files and their durable replacement, file locks, shared in-flight calls, the future type of the ports. No network, HTTP server, SQL or logging | none |
| L0 | `sirius-telemetry` | The process log: outputs with rotation, which events and fields are written, and the context of an event; the recorder of the metrics | none |
| L1 | `sirius-net` | Rules for requests to every service that is not the game: proxies, downloads with limits and retries, CDN authorization, origins, service tokens, the one HTTP client constructor | `core` |
| L1 | `sirius-postgres` | PostgreSQL connection policy: TLS, loopback, refused libpq variables, deadlines | none |
| L1 | `sirius-protocol` | Protocol bundles: compilation, fingerprint, the generated and the dynamic codec, the check against the RPC contract | `core` |
| L1 | `sirius-cache` | Response cache in memory or Redis | `core` |
| L1 | `sirius-global-sdk` | OneSDK client of the Global regions: device, signatures, shared session with its state file, identity files and their creation | `core` |
| L1 | `sirius-master` | Master snapshots on disk: manifests, decoding, import, publication through `CURRENT`, tables, history, retention, bundles, read admission. No network, SQL or HTTP | `core` |
| L1 | `sirius-http` | Inbound runtime of both services: listener with TLS, shutdown, request IDs for the logs, access log, compression, bearer checks, `/health`, the routes `/health/regions` and `/metrics`, errors as responses, and which routes are at which address | `core`, `telemetry` |
| L2 | `sirius-internal` | Contracts between Sirius services, and the client for other nodes: peer operations and failures, observations, update hints, resource snapshots, the health of regions with its reasons, internal paths and what opens them | `core`, `net` |
| L2 | `sirius-client-auth` | Tokens of single API clients and their users in PostgreSQL | `core`, `postgres` |
| L2 | `sirius-master-git` | Commits of Master snapshots, signatures, pushes and the adoption of a remote branch. The only crate that runs other programs | `core`, `master` |
| L2 | `sirius-master-db` | PostgreSQL mirror of the Master store: publication, migration, bounded reads | `core`, `postgres`, `master` |
| L3 | `sirius-game` | Game access of one region: transport, versions, accounts, logins, calls, resource snapshots, health of the upstream path | `core`, `protocol`, `net`, `cache`, `global-sdk`, `internal` |
| L3 | `sirius-routing` | Choice between this node and its peers for each read: priorities, circuit breakers, deadlines, shared queries | `core`, `internal` |
| L3 | `sirius-dispatch` | Durable delivery of jobs to the asset updater | `core`, `net`, `internal` |
| L3 | `sirius-master-pipeline` | The way of a Master snapshot through one service: update from the CDN or synchronization from an owner, then Git, database and notices to consumers | `core`, `net`, `internal`, `master`, `master-git`, `master-db` |
| L3 | `sirius-master-http` | The HTTP form of Master documents that the API and the registry share: entity tags, bundles, history pages, answers that hold their read permit | `core`, `master`, `master-db` |
| L4 | `sirius-registry` | The standalone Master registry service | `core`, `telemetry`, `http`, `internal`, `master`, `master-db`, `master-pipeline`, `master-http` |
| L4 | `sirius-api` | All routes of the API service: public, internal, peer and dispatch | `core`, `protocol`, `http`, `internal`, `game`, `routing`, `client-auth`, `dispatch`, `master`, `master-db`, `master-pipeline`, `master-http` |
| L5 | `sirius-api-proxy` | The program: configuration, assembly of the parts, adapters between them, commands | `core`, `telemetry`, `cache`, `global-sdk`, `master`, `http`, `internal`, `client-auth`, `master-git`, `master-db`, `game`, `routing`, `dispatch`, `master-pipeline`, `registry`, `api` |
| tests | `sirius-testkit` | Fake services and fixtures for the tests of every crate. Only dev-dependencies may name it | none |

What is deliberately impossible: the game client knows no Master store, router or client token; the
Master workers and the asset dispatcher do not know the game; the registry does not know the API, the
game or its protocol; the codecs do not know the client; the cache, the router and the dispatcher do not
know HTTP routes.

## Ports

Where one crate has to call another that it must not know, it defines a trait and somebody above both
supplies the implementation.

| Trait | Defined in | Implemented by | Purpose |
| --- | --- | --- | --- |
| `LocalExecutor` | `crates/sirius-internal/src/executor.rs` | `GameClient` in `sirius-game` | The router and the peer route use the game of this node without its client |
| `MasterTargetSource` | `crates/sirius-master-pipeline/src/target.rs` | `src/adapters.rs` | The updater learns which Master data the game announces |
| `SnapshotSource` | `crates/sirius-dispatch/src/source.rs` | `src/adapters.rs` | The dispatcher learns which resources the game has |

The adapters are types of the root package, because it owns neither the traits nor the client.

## Calls

A public read passes these places. Every step is in one crate, and a step knows nothing of the ones
above it.

1. `crates/sirius-api/src/auth.rs` checks the bearer or the client token, a handler in
   `crates/sirius-api/src/game` turns the path into an `Operation`.
2. `crates/sirius-routing/src/router.rs` takes this node or a peer. A peer answers through
   `crates/sirius-api/src/peer.rs` and never forwards.
3. On this node `crates/sirius-game/src/client` runs the logical call: first the stored response, then
   admission, account, version headers and session. `src/lib.rs` of the crate has the order of the parts
   that it goes through, each of which owns its state and its lock.
4. `sirius-protocol` encodes the request. At a start or reload it selects the generated codec when the
   fingerprint of the bundle is the one that was compiled in, and the dynamic codec otherwise.
5. `crates/sirius-game/src/rpc` sends it as HTTP/2 unary gRPC and classifies the answer. The outcome goes
   to the account, to the health of the path and into the state of the region.

Only the RPCs in `crates/sirius-core/src/rpc.rs` can be called. There is no arbitrary passthrough.

Each region has its own configuration, protocol bundle, accounts, state, routes and workers. The regions
of one process share the addresses, the logs, the SDK sessions and the limits for Master reads. A
single-region deployment keeps the plain paths; several regions add a prefix
([multi-region configuration](MULTI_REGION.md)).

## Master data

Only `sirius-master` installs a snapshot and switches `CURRENT`. A snapshot is complete and verified
before `CURRENT` points to it, and readers pin the one that they started with.

`sirius-master-pipeline` installs snapshots with `update` (from the CDN of the game) or `sync` (from
another Sirius service) and passes them on with `git_stage`, `database_stage` and `notify`. Each is a
`PublicationStage` with a task of its own in the one loop of `reconciler`: a pass at the start, after a
wake-up and after the pause that it chooses, normally its interval. The workers meet only in the hub,
which wakes them and holds their status documents. A failed stage never changes the installed snapshot
and does not stop the others. The owner and the notifier of the registry are such stages, too, and
report with the same `status` and `metrics`.

The API and the registry serve the same documents with some differences that consumers rely on. What is
equal is in `sirius-master-http`; `tests/fixtures/contracts` records the rest.

## Start and stop

1. `src/main.rs` starts the clock of `/health` and chooses a command from `src/cli`.
2. The log starts with the `logging` section of the configuration, or with defaults for commands that
   use no service configuration. The commands that serve install the handlers of SIGINT and SIGTERM
   before they build anything.
3. `src/config` reads the YAML file and judges its text alone, before any secret. The file holds none, it
   only names them: tokens, keys and passwords are in environment variables, the key of the listener and
   the credentials of game accounts (`credentials_file`, `global_identity_file`) can be in private files.
   Each section judges its own settings and reports every problem with its path (`ConfigProblem` in
   `sirius-core`), so an operator learns all of them at once.
4. `src/assembly` lets `src/config` read every credential that the settings name and check that none opens
   two doors. Again all problems are told together. Then it builds the SDK sessions and, for each
   region, the game client, the state of the routes, the workers and the router. Every part reads the
   secrets that its settings name again when it is built. The game client reads those of its accounts
   again with every reload of the accounts, and the SDK sessions keep theirs in
   `global_login.state_directory`. Nothing listens or runs yet, and neither the game nor a CDN is
   contacted.
5. `src/cli/service.rs` ends the program if it was asked to stop in the meantime. Otherwise it takes the
   port and, with `internal_listen`, the second one for the internal routes. Only then do the workers
   start, because another process may be at work with the same state as long as a port is taken.
6. On SIGINT or SIGTERM every listener stops accepting and the workers get the stop signal at the same
   time. The program ends when open requests are answered and every worker has finished. What else ends a
   connection is in [LISTENER_TLS.md](LISTENER_TLS.md#when-a-connection-ends).

`registry-serve` follows the same steps with its own file and builds a `sirius-registry` instead of the
regions.

Every component has a settings type beside its code. The keys of a region are one flat mapping that only
`src/config/region.rs` knows; it builds the settings from it. Every setting that names a variable with a
credential is listed in `src/config/credentials/refs.rs`, and which of them may be equal is decided in
`src/config/credentials/rules.rs` alone.

## Rules

`tests/workspace_boundaries.rs` holds the only list of allowed edges between crates and checks the
manifests against it. A new edge needs an entry there and a reason in the commit, and an entry that no
manifest uses has to go.

- Some external crates stand for a responsibility and may only be linked where it lives: `axum` in
  `sirius-http`, `sirius-master-http`, `sirius-registry`, `sirius-api` and the program, `sqlx` in
  `sirius-postgres`, `sirius-client-auth` and `sirius-master-db`, `redis` in `sirius-cache`, `sha2` in
  `sirius-core`, `metrics-exporter-prometheus` in `sirius-telemetry`, `reqwest` in the crates that send
  requests. The same test holds that list.
- `sirius-core` takes only what two crates need that must not know each other.
- An unsafe relaxation, such as plain HTTP or an SDK on loopback, is a constructor argument. It is never a
  Cargo feature. The feature `test-support` is enabled by dev-dependencies only and never part of a release.
- Limits of the process, such as the 16 permits for table reads, exist once, in `sirius-master`.

`tests/module_boundaries.rs` checks the code itself for what no manifest can state:

- The modules of the root package have an order: `config`, `adapters`, `assembly`, `cli`, `main`. Each one
  names only those before it, and a new one needs its place there.
- The root package has no protocol family checks, RPC names, SQL or file formats. The test finds the first
  two, and the manifest links no database client.
- The modules of a crate do not need each other, neither directly nor through others: what two of them
  need goes into one below both. `sirius-master` and the root package also list their order.
- A crate does not re-export the modules of another crate.
- Regions and families are compared by their types. Only the files listed there write out a name.
- A source file has at most 500 lines without tests, and a `mod` declaration reaches every one.

Its exceptions have their reasons beside them, and it fails when one is no longer needed.

These formats are shared with running nodes, consumers, stored state and other programs. They change only
with a new version or a migration, never as a side effect:

- the messages between nodes and to consumers, and the job calls to the asset updater;
- Master manifests, snapshots, the history chain and content hashes, resource snapshots;
- the keys and files of the dispatch ledger, the Git state and commit trailers, SDK session files;
- the `sirius_*` tables, their advisory locks and the migration digest;
- the fingerprint of a protocol bundle.

The samples in `tests/fixtures/contracts` and `tests/fixtures/game-wire` pin them, together with every
request to the game and to its SDK. The [upgrade rehearsal](RELEASING.md#upgrade-rehearsal) lets the
previous release and this one take turns on them. The Rust interfaces of the crates are internal and carry no such
promise.

## Adding a crate

Add one only when it cuts a real edge: a group of code that some user must not see, a dependency that
must not spread, or a second user of the same code that is not allowed to know the first. A new module is
enough for everything else. A crate needs

1. a manifest like its neighbours: version `0.0.0`, `publish = false`, no default features, every
   dependency inherited from the workspace;
2. an entry in `members`, `default-members` and `[workspace.dependencies]` of `Cargo.toml`;
3. a row with its layer and edges in `tests/workspace_boundaries.rs`;
4. its name in `crates/sirius-telemetry/src/targets.rs`, or its log events are dropped;
5. a row in the table above and in the one of `AGENTS.md`.

Tests check all five.

Sirius Asset Updater consumes resource snapshots without owning the account lifecycle. No Sekai account
models are included. Other game versions require independent validation. Original project attribution is
preserved without unrelated source code or development history.
