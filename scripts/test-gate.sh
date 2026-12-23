#!/usr/bin/env bash
# Test gate of this checkout. CI runs the same steps, one by one.
#   scripts/test-gate.sh [step...]    without arguments: every step, in this order
#     fmt check clippy test    format, build, lints and the tests that need nothing else
#     msrv                     build with the rust-version of Cargo.toml, which rustup installs
#     services                 the ignored tests that need PostgreSQL, Redis and GnuPG
#     tooling                  the tests of the scripts in this directory, and the contract vectors
# Step "services" expects an empty PostgreSQL 17 on 127.0.0.1 with the user "postgres" and the
# database "sirius_test". The tests create and change tables there, so never forward that port to a
# real server. They start their own Redis and GnuPG. Missing services are errors, not skips.
#   SIRIUS_TEST_POSTGRES_PORT, SIRIUS_TEST_POSTGRES_PASSWORD    required
#   SIRIUS_TEST_REDIS_SERVER, SIRIUS_TEST_GPG_PROGRAM           default: the programs in PATH
# test-gate.compose.yaml supplies all of this in containers.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

all_steps=(fmt check clippy test msrv services tooling)
# The ignored tests of the current suite, without the manual measurement. A lower number means that
# a filter or an attribute has silently taken some out.
min_service_tests=21

fail() {
  echo "test-gate: $*" >&2
  exit 1
}

program() {
  command -v "$1" || fail "step services needs $1"
}

run_services() {
  local port=${SIRIUS_TEST_POSTGRES_PORT:-} log passed
  [ -n "$port" ] || fail "step services needs SIRIUS_TEST_POSTGRES_PORT"
  [ -n "${SIRIUS_TEST_POSTGRES_PASSWORD:-}" ] || fail "step services needs SIRIUS_TEST_POSTGRES_PASSWORD"
  SIRIUS_TEST_REDIS_SERVER=${SIRIUS_TEST_REDIS_SERVER:-$(program redis-server)}
  SIRIUS_TEST_GPG_PROGRAM=${SIRIUS_TEST_GPG_PROGRAM:-$(program gpg)}
  export SIRIUS_TEST_REDIS_SERVER SIRIUS_TEST_GPG_PROGRAM
  (: < "/dev/tcp/127.0.0.1/$port") 2> /dev/null || fail "no PostgreSQL on 127.0.0.1:$port"
  log=$(mktemp)
  # shellcheck disable=SC2064 # the path is fixed now
  trap "rm -f '$log'" EXIT
  # perf_stages is a manual measurement of a release build, see docs/PROTO_RELOAD.md.
  cargo test --locked --workspace -- --ignored --test-threads=1 --skip perf_stages 2>&1 | tee "$log"
  passed=$(sed -nE 's/^test result: .* ([0-9]+) passed;.*/\1/p' "$log" | awk '{ n += $1 } END { print n + 0 }')
  [ "$passed" -ge "$min_service_tests" ] || fail "$passed service tests ran, expected at least $min_service_tests"
  echo "test-gate: $passed service tests passed"
}

run_msrv() {
  local version
  version=$(sed -nE 's/^rust-version = "([0-9.]+)"$/\1/p' Cargo.toml)
  [ -n "$version" ] || fail "no rust-version in Cargo.toml"
  rustup toolchain install "$version" --profile minimal --no-self-update
  cargo "+$version" check --locked --workspace
}

run_step() {
  echo "test-gate: step $1"
  case $1 in
    fmt) cargo fmt --all -- --check ;;
    check) cargo check --locked --workspace --all-targets ;;
    clippy) cargo clippy --locked --workspace --all-targets --all-features -- -D warnings ;;
    test) cargo test --locked --workspace ;;
    msrv) run_msrv ;;
    services) run_services ;;
    tooling)
      python3 -m unittest discover --start-directory scripts/tests
      python3 -B tests/fixtures/contracts/vectors.py
      ;;
  esac
}

[ $# -gt 0 ] || set -- "${all_steps[@]}"
for step in "$@"; do
  [[ " ${all_steps[*]} " == *" $step "* ]] || fail "unknown step '$step', known steps: ${all_steps[*]}"
done
for step in "$@"; do
  run_step "$step"
done
