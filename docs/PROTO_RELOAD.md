# Protocol compilation and hot reload

## Native and dynamic codecs

The build script of `sirius-protocol` and the running program share the source snapshot compiler
in `crates/sirius-protocol/src/source.rs`. protox compiles the bundle, prost-build generates
concrete Rust messages and pbjson-build generates Protobuf JSON codecs. Allowlisted dispatch is
compiled into the executable; generated files stay in Cargo OUT_DIR. No external protoc is
required.

At startup and reload, an exact semantic fingerprint match selects `native`; otherwise
compatible definitions select `dynamic` through prost-reflect. The fingerprint includes the
protocol label and compiled descriptors, not filesystem paths or comments. Adding fields
switches to dynamic so they are not silently lost by generated types. Rebuild and deploy
with the updated bundle to restore native dispatch. Hot reload does not compile Rust or
load executable code. Transport remains binary Protobuf over HTTP/2 gRPC in both modes.

Unknown enum numbers can require a dynamic JSON fallback within a native generation because
pbjson cannot represent them. The fallback uses the same pinned schema and validates the
input; binary decode errors still fail. `codec: native` describes the preferred path, not a
promise that every input avoids reflection.

### Measuring codec cost

The ignored `perf_stages` test decodes the same payload for every exposed JP and Global route with
the native bundle and with a dynamic twin of the same pool, after checking that both produce equal
JSON. Top-level lists are widened to 100 entries, so rankings and announcements carry realistic list
lengths. It also times encoding, Master import stages, Master and registry reads and memory
response-cache serialization. It prints min, median and p90 per stage and never asserts timings:

```sh
cargo test --release --locked perf_stages -- --ignored --nocapture --test-threads=1
```

Use a release build; a debug build prints a warning and its numbers are not representative.
The first release build is slow (thin LTO, one codegen unit). Numbers depend on the host, so only a
comparison of builds on the same host says something; [MEASUREMENTS.md](MEASUREMENTS.md) has one.

## Bundle layout

```text
protocol/sirius/1.0.4/
  bundle.json                 # {"version":"1.0.4"}
  proto/
    app/...
    entity/...
    google/protobuf/descriptor.proto
```

`protocol_directory` is relative to the process working directory unless absolute. Release
archives and Docker images include the bundle. All imports must resolve inside its snapshot.
Missing/invalid definitions fail startup; a failed reload preserves the active definitions.
`bundle.json` does not change client_version, endpoint or authentication settings.
The reduced test descriptor is an independent baseline and is never a runtime input.

## Activation

Write a complete candidate bundle before requesting reload. No filesystem watcher, upload
endpoint or caller-controlled directory selection is provided.

```sh
curl --fail-with-body -H "Authorization: Bearer $SIRIUS_INTERNAL_TOKEN" \
  http://127.0.0.1:9999/internal/v1/protocol
curl --fail-with-body -X POST -H "Authorization: Bearer $SIRIUS_INTERNAL_TOKEN" \
  http://127.0.0.1:9999/internal/v1/protocol/reload
```

Responses expose version, sha256, generation, loaded_at, files, source, codec, native_sha256 and
[unknown_definitions](#answers-newer-than-the-bundle).
Unchanged content retains its generation. Compilation/compatibility failures return 422.
The public API token cannot reload definitions. Compilation runs off the asynchronous executor;
activation waits for current logical requests, keeping Version/Whoami/business calls on one
schema. Reloads serialize so an older candidate cannot overwrite a newer activation.

For deployment, use immutable bundle directories and atomically replace a `current` root
symlink before reload. The root link is resolved once; internal symlinks are rejected.
The compiler operates on captured source bytes, with limits of 512 proto files, 4 MiB per file,
32 MiB total and depth 16. Changing a YAML path requires restart; switching the configured
root link does not. Docker deployments can mount an external bundle at the configured path.

## Answers newer than the bundle

After an update the game may send fields and enum numbers that the active bundle does not define. A
response then lacks the field and shows the bare number, and nothing fails. `unknown_definitions`
names what has been seen of that since the active bundle was loaded:

```json
[
  {"kind": "field", "definition": "entity.PlayerData", "number": 63, "wire_type": "length_delimited"},
  {"kind": "enum_value", "definition": "entity.ResourceType", "number": 21}
]
```

`wire_type` is `varint`, `fixed64`, `length_delimited`, `fixed32` or `group`. Each entry is also logged
once as `protocol_unknown_field` or `protocol_unknown_enum_value`. Values are neither kept nor logged,
because they may be data of a player. The list holds at most 64 entries, belongs to this node and
starts anew when another bundle becomes active; unchanged content keeps it.

An empty list means that **nothing has been seen**, not that the bundle is up to date. With
`codec: native` a service decodes the first answer of each route for this a second time, and then one
answer of that route an hour, so what only some answers contain can be missed. With `codec: dynamic`
every answer is looked through. Routes that nobody calls tell nothing. A response never changes or
fails because of the search.

## Compatibility and rollback

Existing RPC signatures, authentication annotations and unary behavior must remain unchanged.
Existing reachable fields must retain numbers, names, JSON names, types, cardinality, presence,
oneof, packing and defaults; existing enum values must remain compatible. Compatible fields
and enum values may be added. New required fields, deleted fields and changed authentication
are rejected. Additional services do not automatically become HTTP routes.

This is conservative compatibility validation, not a general protocol migration engine.
A schema that added fields cannot hot-reload backward to a schema missing those fields;
stop the service and deploy the validated old executable/bundle pair for that rollback.
Activation invalidates Master version observations, including their freshness and a pending
mismatch, and marks old resource snapshots stale. The next account query bootstraps Version
again. A new protocol label must be supported and
independently validated by the asset updater; editing a label alone does not add game support.

Tests compare the independent descriptor baseline with all source/native RPCs, including
nested responses, large integers, enum behavior and optional presence. Local HTTP/2 fixtures
cover generation pinning, compatible reload, failed reload rollback, idempotence, token scopes,
resource invalidation and atomic directory switching. Dependency closure checks prohibit
unused game RPCs/types and custom options other than skip_authentication.

## Protocol families

JP manifests may omit `family` (default `jp`). Global manifests must specify
`{"version":"1.0.3","family":"global"}`. The selected region fixes the family; startup
and reload reject mismatches. Each family has an independently generated native fingerprint.
Changing family or region requires a separately configured instance, not a hot reload.
The Global route allowlist is Version, GetServerList, the JP read RPCs except Whoami, and the
internal PlayerLogin. Compatibility checks cover PlayerLogin as well as the public routes.
