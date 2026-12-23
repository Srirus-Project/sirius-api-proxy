#!/usr/bin/env bash
# Write SHA256SUMS-<tag>.txt next to the release archives of one flat directory and verify it there,
# the way a user does after downloading the files.
#   scripts/release-checksums.sh <directory> <tag> <number of archives>
set -euo pipefail
[ $# -eq 3 ] || { echo "usage: release-checksums.sh <directory> <tag> <number of archives>" >&2; exit 2; }
cd "$1"
sums="SHA256SUMS-$2.txt"
shopt -s nullglob
archives=(*.tar.gz *.zip)
if [ "${#archives[@]}" -ne "$3" ]; then
  echo "expected $3 release archives, found ${#archives[@]}: ${archives[*]}" >&2
  exit 1
fi
sha256sum "${archives[@]}" > "$sums"
sha256sum --check --strict "$sums"
