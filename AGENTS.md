# Development rules

This is a standalone Sirius project for BanG Dream! Our Notes. Do not reintroduce Sekai game protocols,
CP/Nuverse providers, Sekai account databases or Ent schemas. Generic service persistence and Master publication/ingestion
may be restored for Sirius; do not restore game-specific table models.
Reuse Haruki concepts only where they fit the actual Sirius protocol.
Keep Haruki MIT attribution and Sirius attribution in LICENSE; sources are in docs/SOURCES.md.

- Rust implementation lives in `src/`; restore reusable service capabilities without importing Sekai adapters.
- Never commit tokens, credentials, local config, game binaries or downloaded resources.
- Build and test in an isolated Linux container or in CI, not on a maintainer's workstation. No test may need the live game,
  its CDN or its SDK.
- Run `cargo fmt --all -- --check`, `cargo check --locked --all-targets`,
  `cargo clippy --locked --all-targets --all-features -- -D warnings`, and `cargo test --locked`.
- The user authorized restoration, production-host full acceptance and releases 1.2.0, 1.2.1 and 1.2.2. Publish only after the restoration ledger and full acceptance gates pass. Preserve existing Actions settings; CI/Release/Docker target this project's binaries.
- Commit subjects use `[Feat]`, `[Fix]`, `[Chore]` or `[Docs]` and an imperative description.
- Include `Co-authored-by: Codex <noreply@openai.com>` in Codex commit bodies.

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

Tests of a crate live in that crate. Those of the code that is still in `src/`, and those that need several crates, live in
`src/tests/<area>/`; `src/tests.rs` lists the areas and explains how tests are sorted. Put a test into the highest area it
needs, and never mix tests that need the regional `Config` or a `GameClient` with tests that do not in one file. Shared
fakes belong in `crates/sirius-testkit`, which must not depend on another crate of this workspace; builders of
configurations and clients belong in `src/tests/support/`, those of a crate's own types behind its feature `test-support`.
Tests that need the built program or a process of their own belong in `tests/`. Keep test files below 1,500 lines and test
names unique across the repository.

Write README.md, AGENTS.md, release notes and user-facing documentation in English.
Use Sirius names and SIRIUS_* environment variables. The game is BanG Dream! Our Notes.
Keep explicit derived-from links to the appropriate Haruki repository in README.md.
Release archives must include runtime files, example configuration, documentation and licenses.
Keep repository visibility, release publication and workflow activation explicit operations.

Region is independent of environment. Preserve legacy JP defaults, explicit region identity in new snapshots,
region-scoped caches and the reserved (non-operational) CN boundary. Never silently use JP schemas or
credentials for Global. Keep the capability matrix in docs/REGIONS.md accurate.
