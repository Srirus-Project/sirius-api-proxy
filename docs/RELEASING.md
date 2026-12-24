# Preparing and publishing a release

Release preparation does not change repository visibility, enable Actions, create a tag or
publish an image. Keep these operations explicit. The public history should contain
only reviewed source, minimal protocol dependencies, synthetic fixtures and documentation.
Never include real configuration, credentials, game assets or private research.

Below, `X.Y.Z` is the version in `Cargo.toml` and `vX.Y.Z` its tag. A version with a `-`, such as
`X.Y.Z-rc.1`, is a pre-release.

## Changelog

The section `## X.Y.Z` of `CHANGELOG.md` becomes the text of the GitHub release, because many people
read only that page before an upgrade. Rename the heading `## Unreleased` when the version is set.
The section must name what to check before the upgrade, intended behaviour changes, new configuration keys
with their defaults, the upgrade order when owner and consumer differ, and what to do before a rollback. It must not name
hosts, private addresses, server paths or accounts.

`python3 scripts/release-notes.py X.Y.Z` prints the text. The release stops when the section is missing
or empty.

## Local gates

1. Run the test gate: format, build, Clippy with all targets and features, the test suite, a build
   with the oldest supported Rust, the tests that need PostgreSQL, Redis and GnuPG, and the tests of
   the release scripts. In containers:

   ```sh
   docker compose -f scripts/test-gate.compose.yaml run --build --rm gate
   docker compose -f scripts/test-gate.compose.yaml down --volumes
   ```

   Outside of containers, `scripts/test-gate.sh` runs the same steps, or only the ones that are named,
   for example `scripts/test-gate.sh fmt clippy`. Its header lists the settings of the step
   `services`. That step creates and changes tables: use an empty server of its own, never a real one.
2. Build with `cargo build --release --locked -p sirius-api-proxy`, using the Rust version in
   `Cargo.toml` or later. Without the package Cargo also builds the test fakes. Ensure
   `Cargo.toml` and the root package in `Cargo.lock` both identify `X.Y.Z`. Do not package an executable
   from a target directory in which `cargo test --release` ran later: the tests link it again with
   the features of the development dependencies.
3. Run `python3 scripts/package-release.py --target macos-arm64` on the matching host;
   use linux-x64, linux-arm64 or windows-x64 on those matching build hosts. The script
   packages an explicit allowlist, not the checkout. Python 3.12+ is release tooling only.
4. Run `python3 scripts/smoke-release.py dist/ARCHIVE`. It extracts into a fresh directory,
   verifies the exact manifest/file hashes and starts the packaged application offline.
   API checks include native protocol loading, version reporting and token isolation.
5. Build the Dockerfile with
   `docker build --pull --no-cache-filter runtime --build-arg VERSION=vX.Y.Z -t IMAGE .`. The Alpine
   packages of the stage `runtime` are not pinned; without the filter a warm cache would keep old root
   certificates and an old git. Validate non-root startup, mounted configuration and runtime
   dependencies with `python3 scripts/smoke-container.py IMAGE`, which prints the versions of these
   packages. The builder still runs `cargo build --release --locked -p sirius-api-proxy` and checks the
   build argument against `Cargo.toml`; on a cold cache it also installs the pinned cargo-chef from
   crates.io to cache dependencies.
6. Audit the tracked tree and every public branch/tag for credentials, private paths and
   unnecessary history. Keep any development-history backup outside the repository.

## Upgrade rehearsal

Operators change the program and nothing else, in both directions. Rehearse that when a release changes
stored state, the messages between services or the configuration. Unpack the source of the previous
release, then run in a container with Rust, Git and PostgreSQL 17:

```sh
scripts/upgrade-rehearsal.sh PREVIOUS_SOURCE
```

It builds both releases and starts a publisher, a registry and a consumer with synthetic data. Their
programs change one after the other from the old release to the new one and back, while the directories,
the databases, Redis and the configuration files stay. After every step new Master data has to reach every
service, and queries, client tokens and peer calls have to work. The old release has to read what the new
one has written, a dispatch ledger with a superseded delivery included, and nothing may be logged in,
exported or downloaded a second time. At the end the new release runs with every new setting, and the old
one has to refuse each of them. The scenario is in `examples/upgrade-rehearsal`; extend it together with
the state or the settings that a release adds, and drop what the previous release already knows. No
workflow runs it, because it needs the source of another release.

## Publication gate

Every push to main and every pull request runs the CI workflow. Its last job, `CI OK`, passes only
when every other job has passed: the Rust checks, the oldest supported Rust, the service tests, the
Windows tests, the image with its offline smoke test, and the checks of the workflows and scripts. A
skipped or cancelled job counts as a failure. Runs on main are never cancelled, so the head of every
push gets a result.

After review, explicitly configure Actions and registry permissions and create `vX.Y.Z` at the
reviewed commit on main. The tag starts the release workflow:

1. The gate compares the tag with `Cargo.toml`, looks up the changelog section and waits up to 30
   minutes until every CI run of the tagged commit has finished. Then `CI OK` of the newest run
   decides; a failed or missing one ends the release. Pull request runs do not count, because they
   test the merge with main and not the commit itself.
2. Every advertised host archive is tested, then built, packaged and smoke-tested. The tests use a
   target directory of their own. Each archive includes `protocol/`, examples, documentation,
   licenses and a per-file manifest.
3. The image is built, smoke-tested and pushed to GHCR.
4. The GitHub release is published with the three archives and `SHA256SUMS-vX.Y.Z.txt`.

Each step needs all earlier ones, so nothing is published for a commit that failed a test or for a
release with a missing archive. A pre-release is marked as one and never becomes the latest release or
the `latest` image. To verify a download, put the archives and the checksum file in one directory and
run `sha256sum --check SHA256SUMS-vX.Y.Z.txt` there; add `--ignore-missing` when some archives are
absent.

When the gate fails because of CI, rerun the failed CI jobs of that commit first and the failed release
jobs after they have passed. If the tagged commit has no CI run, start the CI workflow by hand on the
tag. A running publication is never cancelled by a newer one.

A manual run of the release workflow only tests, builds and packages the archives; they stay
available as workflow artifacts for seven days. With the input `publish_image` it also waits for
`CI OK` and pushes the verified image of that commit. Pushes to main and pull requests build and
smoke-test the image but never push it.

Repository visibility remains a separate owner decision. No internal development history is required
in the public release branch. The pre-release codename has changed: migrate old configuration names and
environment references to the Sirius examples. No aliases for the previous names are provided.
Application, game client, protocol and resource versions are independent.

## Repository settings

These settings are not part of the repository, only its owner can change them:

- Make `CI OK` the required status check of main. No other check has to be listed.
- Turn on Dependabot alerts and Dependabot security updates. `.github/dependabot.yml` only covers the
  weekly version updates; they become pull requests that run CI and publish nothing.
