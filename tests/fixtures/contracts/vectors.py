#!/usr/bin/env python3
"""Computes the identity vectors of `vectors.json` without any code of the service.

    python3 -B tests/fixtures/contracts/vectors.py          # compares, exit 1 on a difference
    python3 -B tests/fixtures/contracts/vectors.py --write  # writes vectors.json

Each function restates one stored or exchanged identity from its written definition. The Rust
tests read the literals, so an accidental change of either side is a failing test. Read the
README beside this file before writing new values. Standard library only.
"""

import hashlib
import json
import sys
from pathlib import Path

from proto_descriptors import descriptor_set

HERE = Path(__file__).resolve().parent
REPOSITORY = HERE.parents[2]
STORE = HERE / "master-store"
SCOPE = {"region": "jp", "environment": "contract", "platform": "iOS"}


def sha256(data):
    return hashlib.sha256(data.encode() if isinstance(data, str) else data).hexdigest()


def compact(value, sort=False):
    """JSON as the service writes it: no spaces, UTF-8, keys in declaration or sorted order."""
    return json.dumps(value, separators=(",", ":"), ensure_ascii=False, sort_keys=sort)


def dispatch_identity():
    """`sirius-` and the hash of `[1, identity]`; fields in declaration order."""
    identity = {
        "destination_sha256": sha256("https://assets.example/"),
        "request": {"region": "jp", "profile": "full", "operation": "update"},
        "profile_revision": "2026-01",
        "environment": "release",
        "platform": "iOS",
        "resource_version": "1.3.1",
        "platform_hash": "0123456789abcdef0123456789abcdef",
        "require_full_catalog": True,
        "require_full_export": True,
        "require_publication": False,
    }
    return {"identity": identity, "key": dispatch_key(identity)}


def dispatch_key(identity):
    return "sirius-" + sha256(compact([1, identity]))


def protocol_bundle(directory):
    """Family, version and the encoded descriptors, separated by NUL bytes."""
    bundle = json.loads((REPOSITORY / directory / "bundle.json").read_text(encoding="utf-8"))
    family = bundle.get("family", "jp")
    prefix = f"{family}\0{bundle['version']}\0".encode()
    return {
        "directory": directory,
        "family": family,
        "version": bundle["version"],
        "sha256": sha256(prefix + descriptor_set(REPOSITORY / directory / "proto")),
    }


def snapshot_chain():
    """Newest first, along the predecessor records."""
    snapshot = (STORE / "CURRENT").read_text()
    while snapshot:
        directory = STORE / snapshot
        record = directory / "publication.json"
        publication = json.loads(record.read_text()) if record.exists() else {}
        yield directory, publication.get("published_at")
        snapshot = publication.get("previous_snapshot")


def tables(directory):
    return [
        {"name": path.name, "size": path.stat().st_size, "sha256": sha256(path.read_bytes())}
        for path in sorted(directory.glob("Master*.json"))
        if path.name != "MasterManifest.json"
    ]


def content_hash(directory):
    """Scope, tables and their encrypted sources. `releaseVersion` and the asset version are
    provenance and must not take part."""
    source = json.loads((directory / "MasterManifest.json").read_text())
    files = sorted(source["files"], key=lambda entry: entry["name"])
    identity = {
        "schema_version": 1,
        "scope": SCOPE,
        "source_manifest": {"version": source["version"], "files": files},
        "files": tables(directory),
    }
    return sha256(compact(identity, sort=True))


def content_hashes():
    snapshots = {directory.name: content_hash(directory) for directory, _ in snapshot_chain()}
    return {"scope": SCOPE, "snapshots": snapshots}


def migration_plan():
    """The 1.2 serialization of the history; `retention_boundary` only when it is set."""
    entries = []
    for directory, published_at in snapshot_chain():
        files = tables(directory)
        entries.append({
            "snapshot": directory.name,
            "version": json.loads((directory / "MasterManifest.json").read_text())["version"],
            "content_sha256": content_hash(directory),
            "published_at": published_at,
            "file_count": len(files),
            "total_size": sum(entry["size"] for entry in files),
        })
    plan = {
        "schema_version": 1,
        "scope": SCOPE,
        "head": entries[0]["snapshot"],
        "entries": entries,
        "has_more": False,
        "next_before": None,
        "legacy_boundary": True,
    }
    pruned = {**plan, "retention_boundary": True}
    return {
        "scope": SCOPE,
        "sha256": sha256(compact(plan)),
        "sha256_with_retention_boundary": sha256(compact(pruned)),
    }


def sdk_session():
    """Both hashes keep their first eight bytes."""
    uid, access_key = "10000001", "synthetic-access-key"
    fingerprint = sha256(access_key)[:16]
    name = sha256(f"{uid}\n{fingerprint}")[:16]
    return {
        "uid": uid,
        "access_key": access_key,
        "access_key_fingerprint": fingerprint,
        "file": f"sdk-session-{name}.json",
    }


def vectors():
    return {
        "dispatch_identity": dispatch_identity(),
        "protocol_bundles": [
            protocol_bundle("protocol/sirius/1.0.4"),
            protocol_bundle("protocol/global/1.0.3"),
        ],
        "content_hash": content_hashes(),
        "migration_plan": migration_plan(),
        "sdk_session": sdk_session(),
    }


def main():
    path = HERE / "vectors.json"
    computed = vectors()
    if sys.argv[1:] == ["--write"]:
        text = json.dumps(computed, indent=2, ensure_ascii=False) + "\n"
        path.write_text(text, encoding="utf-8", newline="\n")
    elif sys.argv[1:]:
        sys.exit(__doc__)
    elif json.loads(path.read_text(encoding="utf-8")) != computed:
        sys.exit("vectors.json does not hold the computed values")


if __name__ == "__main__":
    main()
