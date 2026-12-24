#!/usr/bin/env bash
# Rehearse an upgrade from an older release to this checkout and the rollback to it, before a version
# is released that shares its state with the older one.
#   scripts/upgrade-rehearsal.sh <source tree of the older release>
# The scenario is in examples/upgrade-rehearsal. Everything runs on the loopback interface with
# synthetic data: the game, its CDN, the SDK, the asset updater and Redis are fakes, PostgreSQL is a
# new cluster of its own. No configuration, account or state of a real deployment is read. It takes
# about ten minutes. Run it in a container, as a user other than root, with a Rust toolchain,
# Git and the server programs of PostgreSQL 17.
#
# Both programs are built from copies of their sources with two changes, because the game endpoint
# and the SDK accept neither another certificate nor another address by configuration: the crate
# webpki-roots, which has the certificate authorities for the game endpoint, contains only the
# certificate of the fakes, and the SDK is at a local port. The code that handles state, files and
# peers is unchanged. So neither program could reach the real services.
#   UPGRADE_REHEARSAL_DIRECTORY                             default: target/upgrade-rehearsal
#   UPGRADE_REHEARSAL_SDK_PORT, UPGRADE_REHEARSAL_POSTGRES_PORT    two free ports
#   UPGRADE_REHEARSAL_POSTGRES_PROGRAMS                     the directory of initdb, default: from PATH
set -euo pipefail

fail() {
  echo "upgrade-rehearsal: $*" >&2
  exit 1
}
step() {
  echo "upgrade-rehearsal: $(date +%H:%M:%S) $*"
}

[ $# -eq 1 ] || fail "usage: upgrade-rehearsal.sh <source tree of the older release>"
[ -f "$1/Cargo.lock" ] || fail "no source tree in $1"
old_source=$(cd "$1" && pwd)
new_source=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
work=${UPGRADE_REHEARSAL_DIRECTORY:-$new_source/target/upgrade-rehearsal}
sdk_port=${UPGRADE_REHEARSAL_SDK_PORT:-18443}
postgres_port=${UPGRADE_REHEARSAL_POSTGRES_PORT:-15439}
programs=${UPGRADE_REHEARSAL_POSTGRES_PROGRAMS:-}
if [ -z "$programs" ]; then
  initdb=$(command -v initdb) || fail "needs initdb of PostgreSQL in PATH"
  programs=$(dirname "$initdb")
fi
for program in initdb pg_ctl psql; do
  [ -x "$programs/$program" ] || fail "no $program in $programs"
done
[ "$(id -u)" -ne 0 ] || fail "PostgreSQL does not run as root"
# A proxy of the environment must not see the calls to the fakes.
unset http_proxy https_proxy all_proxy HTTP_PROXY HTTPS_PROXY ALL_PROXY
mkdir -p "$work"
work=$(cd "$work" && pwd)

# In place of webpki-roots: it trusts the certificate of the fakes and nobody else.
trust() { # <directory> <version>
  mkdir -p "$1/src"
  cp "$new_source/tests/fixtures/listener-cert.pem" "$1/src/certificate.pem"
  cat > "$1/Cargo.toml" << EOF
[package]
name = "webpki-roots"
version = "$2"
edition = "2021"

[dependencies]
pki-types = { package = "rustls-pki-types", version = "1", default-features = false, features = ["alloc"] }
webpki = { package = "rustls-webpki", version = "0.103", default-features = false, features = ["alloc"] }

[workspace]
EOF
  cat > "$1/src/lib.rs" << 'EOF'
use pki_types::{pem::PemObject, CertificateDer, TrustAnchor};
use std::sync::LazyLock;

pub static TLS_SERVER_ROOTS: LazyLock<Vec<TrustAnchor<'static>>> = LazyLock::new(|| {
    let certificate = CertificateDer::from_pem_slice(include_bytes!("certificate.pem")).unwrap();
    vec![webpki::anchor_from_trusted_cert(&certificate).unwrap().to_owned()]
});
EOF
}

build() { # <old|new> <source tree>
  local copy=$work/$1/source version file files
  step "build the $1 release"
  rm -rf "$copy"
  mkdir -p "$copy"
  # With the current time on every file, or Cargo would not notice another tree.
  tar -C "$2" --exclude=./target --exclude=./.git --exclude=./dist -cf - . | tar -C "$copy" -xmf -
  # The directory may be below this checkout, which is a workspace.
  grep -q '^\[workspace\]' "$copy/Cargo.toml" || printf '\n[workspace]\n' >> "$copy/Cargo.toml"
  version=$(awk '$1 == "name" { found = $3 == "\"webpki-roots\"" } found && $1 == "version" { gsub("\"", "", $3); print $3; exit }' "$copy/Cargo.lock")
  [ -n "$version" ] || fail "$1: no webpki-roots in Cargo.lock"
  trust "$work/$1/trust" "$version"
  files=$(grep -rl --include='*.rs' 'https://[a-z0-9]*-sdk-login' "$copy/src" "$copy"/crates/*/src 2> /dev/null || true)
  [ -n "$files" ] || fail "$1: the origins of the SDK are not where they were"
  while IFS= read -r file; do
    sed -i "s#https://[a-z0-9]*-sdk-login[a-z0-9.-]*#https://localhost:$sdk_port#" "$file"
  done <<< "$files"
  (
    cd "$copy"
    CARGO_TARGET_DIR="$work/$1/target" cargo build --bin sirius-api-proxy \
      --config "patch.crates-io.webpki-roots.path=\"$work/$1/trust\""
  )
}

postgres() {
  step "start PostgreSQL on port $postgres_port"
  printf 'synthetic\n' > "$work/state/superuser"
  "$programs/initdb" --pgdata "$work/state/postgres" --username postgres --auth scram-sha-256 \
    --pwfile "$work/state/superuser" --encoding UTF8 --no-sync > /dev/null
  "$programs/pg_ctl" --pgdata "$work/state/postgres" --log "$work/state/postgres.log" --wait \
    --options "-c listen_addresses=127.0.0.1 -c port=$postgres_port -c unix_socket_directories= -c fsync=off" start > /dev/null
  trap '"$programs/pg_ctl" --pgdata "$work/state/postgres" --mode immediate stop > /dev/null' EXIT
  sql postgres << 'EOF'
CREATE USER mirror PASSWORD 'mirror-password';
CREATE USER registry PASSWORD 'registry-password';
CREATE USER clients PASSWORD 'clients-password';
CREATE DATABASE mirror OWNER mirror;
CREATE DATABASE registry OWNER registry;
CREATE DATABASE clients OWNER clients;
EOF
  # The tables of docs/CLIENT_AUTH.md.
  sql clients << 'EOF'
SET ROLE clients;
CREATE TABLE sirius_api_users (id TEXT PRIMARY KEY, credential TEXT NOT NULL, remark TEXT NOT NULL DEFAULT '');
CREATE TABLE sirius_api_user_regions (
  user_id TEXT NOT NULL REFERENCES sirius_api_users(id) ON DELETE CASCADE,
  region TEXT NOT NULL,
  PRIMARY KEY (user_id, region)
);
INSERT INTO sirius_api_users (id, credential) VALUES ('reader', 'reader-credential'), ('stranger', 'stranger-credential');
INSERT INTO sirius_api_user_regions VALUES ('reader', 'jp');
EOF
}
sql() { # <database>
  PGPASSWORD=synthetic "$programs/psql" --host 127.0.0.1 --port "$postgres_port" --username postgres \
    --dbname "$1" --quiet --no-psqlrc --set ON_ERROR_STOP=1
}

build old "$old_source"
build new "$new_source"
step "build the scenario"
cd "$new_source"
cargo build --locked --example upgrade-rehearsal
rm -rf "$work/state"
mkdir -p "$work/state/deployment/git"
postgres
step "rehearse"
"${CARGO_TARGET_DIR:-$new_source/target}/debug/examples/upgrade-rehearsal" \
  "$work/old/target/debug/sirius-api-proxy" "$old_source" \
  "$work/new/target/debug/sirius-api-proxy" "$new_source" \
  "$work/state/deployment" "$postgres_port" "$sdk_port"
step "passed; the logs and the state are in $work/state/deployment"
