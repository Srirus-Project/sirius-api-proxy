# Development rules

This is a standalone Sirius project for BanG Dream! Our Notes. Do not reintroduce Sekai game protocols,
CP/Nuverse providers, Sekai account databases or Ent schemas. Generic service persistence and Master publication/ingestion
may be restored for Sirius; do not restore game-specific table models.
Reuse Haruki concepts only where they fit the actual Sirius protocol.
Keep Haruki MIT attribution and Sirius attribution in LICENSE; sources are in docs/SOURCES.md.

- The program is a Cargo workspace, see [Layers](#layers). Restore reusable service capabilities without importing
  Sekai adapters.
- Never commit tokens, credentials, local config, game binaries or downloaded resources.
- Never write the names of our hosts, private addresses, tailnet names, home directories or server paths into tracked
  files, commit messages or release notes. Say what a machine is for, such as "the acceptance host". `tests/public_text.rs`
  finds addresses and home directories, but no bare host name.
- Build and test in an isolated Linux container or in CI, not on a maintainer's workstation. No test may need the live game,
  its CDN or its SDK. See [Checks](#checks).
- The user authorized restoration, production-host full acceptance and releases 1.2.0, 1.2.1 and 1.2.2. Publish only after the restoration ledger and full acceptance gates pass. Preserve existing Actions settings; CI/Release/Docker target this project's binaries.
- Commit subjects use `[Feat]`, `[Fix]`, `[Refactor]`, `[Test]`, `[Docs]` or `[Chore]` and an imperative description.
- Include `Co-authored-by: Codex <noreply@openai.com>` in Codex commit bodies.

## Layers

Every crate has one responsibility and uses only crates of lower layers. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) says
what each one does, what it uses and when a new one is justified.

| Layer | Crates in `crates/` | Contents |
| --- | --- | --- |
| L0 | `sirius-core`, `sirius-telemetry` | Shared facts of the domain; the process log and the metrics recorder |
| L1 | `sirius-net`, `sirius-postgres`, `sirius-protocol`, `sirius-cache`, `sirius-global-sdk`, `sirius-master`, `sirius-http` | One outside system or format each |
| L2 | `sirius-internal`, `sirius-client-auth`, `sirius-master-git`, `sirius-master-db` | Contracts between services; users of L1 |
| L3 | `sirius-game`, `sirius-routing`, `sirius-dispatch`, `sirius-master-pipeline`, `sirius-master-http` | The work of a service |
| L4 | `sirius-registry`, `sirius-api` | The two services with their routes |
| L5 | `sirius-api-proxy` in `src/` | Configuration, assembly, adapters and commands, nothing else |
| tests | `sirius-testkit` | Fakes and fixtures, only for dev-dependencies |

- `tests/workspace_boundaries.rs` holds the only list of allowed edges. Do not add one to get something compiled: move the
  code, pass a value or use a port. A new edge needs its reason in the commit.
- `tests/module_boundaries.rs` checks the code: the order of the modules in `src/`, no protocol families or game calls
  there, no re-export of another crate, no region or family compared by its name, no file above 500 lines without its
  tests and none that is not compiled. An exception needs its reason in the list there.
- Give a module one responsibility, and make nothing more visible than its users need.
- Library code returns typed errors and does not unwrap. Errors and logs never carry credentials, URLs or free text from an
  upstream.
- Change the documents, `docs/ARCHITECTURE.md` included, in the same commit as the code that they describe.

## Compatibility

Operators upgrade without changing their configuration or their stored state, and services of neighbouring releases work
together. Keep these unless a change is announced in `CHANGELOG.md` with its upgrade order:

- routes, methods, status codes, JSON fields and headers, of the API as of the registry and between nodes;
- configuration keys with their defaults, names of environment variables, commands with their arguments and output;
- Master snapshots with their content hashes, the dispatch ledger, Git state and SDK session files;
- the `sirius_*` tables, and what is sent to the game, its SDK and its CDN.

A new configuration key is optional, and leaving it out keeps the old behaviour. Earlier releases refuse unknown keys, so
name every new key in the changelog and in docs/DEPLOYMENT_CHECKS.md: it has to be removed before a rollback. The samples in
`tests/fixtures/contracts` and `tests/fixtures/game-wire` pin all this; read the README there before you change one.
`scripts/upgrade-rehearsal.sh` runs the previous release and this one in turn on the same state, see docs/RELEASING.md. The
Rust interfaces of the crates are internal and may change at any time.

## Checks

Run the whole gate in containers from the root of the repository:

```sh
docker compose -f scripts/test-gate.compose.yaml run --build --rm gate
docker compose -f scripts/test-gate.compose.yaml down --volumes
```

While you work, name single steps, for example `run --rm gate fmt clippy`. `scripts/test-gate.sh` lists them; inside a
prepared container it runs the same steps without Compose. Cargo commands need the whole workspace:

```sh
cargo fmt --all -- --check
cargo check --locked --workspace --all-targets
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace
```

Tests that need PostgreSQL, Redis or GnuPG are ignored there. The step `services` of the gate runs them.

## Protocol

Build generates native prost/pbjson codecs separately for JP and Global protocol families. Runtime loads the configured
`.proto` bundle and prefers native only on exact fingerprint match; otherwise use dynamic hot reload.
Keep build/runtime compilation and fingerprinting shared in crates/sirius-protocol/src/source.rs.
Keep only the RPCs in crates/sirius-core/src/rpc.rs and their transitive message/enum dependencies.
The reduced tests/fixtures/proxy-descriptors.pb is an independent regression baseline, not runtime input.
Do not add full game descriptors, protocol inventories, private research links or reverse-engineering artifacts.
Do not invent fields or add generic RPC passthrough. Preserve standard TLS verification,
gRPC trailers, request deadlines, response limits and Protobuf JSON int64 strings.
Game credentials and API/internal bearer tokens have separate scopes. Shared-account fields
must not appear in public rankings.

## Tests

Tests live with the code that they check: in its file, in a module `tests` beside it or, when they use only the interface
of a crate, in `crates/<name>/tests/`. Put a test into the lowest crate that can hold it. What needs several crates is
tested in the root package, beside the part of `src/` that is responsible: the configuration, the assembled services or
the commands. Tests that need the built program, the files of the repository or a process of their own belong in `tests/`.
Shared fakes belong in `crates/sirius-testkit`, which must not depend on another crate of this workspace, and builders of a
crate's own types in its `fixtures` module behind its feature `test-support`. Keep test files below 1,500 lines and test
names unique across the repository.

## Documents and releases

Write README.md, AGENTS.md, release notes and user-facing documentation in English.
Use Sirius names and SIRIUS_* environment variables. The game is BanG Dream! Our Notes.
Keep explicit derived-from links to the appropriate Haruki repository in README.md.
Name source files by their path from the root of the repository; `tests/public_text.rs` checks that they exist.
Release archives must include runtime files, example configuration, documentation and licenses.
Keep repository visibility, release publication and workflow activation explicit operations.

Region is independent of environment. Preserve legacy JP defaults, explicit region identity in new snapshots,
region-scoped caches and the reserved (non-operational) CN boundary. Never silently use JP schemas or
credentials for Global. Keep the capability matrix in docs/REGIONS.md accurate.
