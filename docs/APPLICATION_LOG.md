# Application logging

The executable initializes one process-wide logger from the top-level `logging` configuration.
HTTP access logging remains independently configured by `access_log`.

```yaml
logging:
  level: info
  format: json
  output:
    type: file
    path: ./logs/application.log
    rotation: daily
    max_files: 7
  queue_capacity: 4096
```

Without this section, application events use info-level text on stderr. `level` accepts
`off`, `error`, `warn`, `info`, `debug` and `trace`. `format` is `text` or `json`.
Output is `{type: stderr}`, `{type: stdout}`, or a file as shown above. Stdout output is
explicitly opt-in because it interleaves logs with CLI JSON/command output; prefer stderr
or files for scripting. Existing CLI usage/error diagnostics and failures before logger
initialization can still appear directly on stderr, outside this event format.

File output appends, rotates at UTC hourly/daily boundaries or uses `rotation: never`, and
retains at most `max_files` (1–3650) matching its filename prefix. Use separate filenames
for application and access logs. An invalid or unwritable configured sink fails startup
before the server binds or workers start. Relative paths use the process working directory.

The nonblocking queue allows 1–65536 records, default 4096. A full queue drops records instead
of blocking requests; the next event reports cumulative `queue_dropped_records`. The guard
flushes on normal process exit after worker shutdown. Abrupt process termination can lose
queued events. Rotation/retention and bounded asynchronous writes reuse the access-log sink.

JSON events contain UTC `timestamp`, `level`, `target`, `queue_dropped_records`, and `fields`.
Text events use the same fields encoded as escaped JSON after a timestamp/level prefix, so
newlines in field values cannot forge extra log lines. Field strings are capped at 1024 bytes
on a UTF-8 boundary. Only application targets are enabled, even at debug/trace; dependency
HTTP/TLS/debug payload logging is disabled. `RUST_LOG` is not an alternate configuration path.

`target` is the Rust module that wrote the event. Its first part is the crate: `sirius_api_proxy` for
the program itself, `sirius_game`, `sirius_dispatch`, `sirius_master_pipeline` and so on for the crates
in `crates/` (with `_` for `-`). An event moves to another target when its code moves to another crate;
up to 1.3.7 every target began with `sirius_api_proxy`. A log query should therefore select events by
the fields `event` and `error_code`, or match every target that begins with `sirius_`.

## Fields

`fields` contains these and no others. Which of them an event has depends on the event.

| Field | Content |
| --- | --- |
| `message` | What happened, as a fixed text; for a setting, what is wrong with it |
| `event` | A stable name for the event, for queries |
| `error_code` | A stable name for the failure, or a code that the game, the SDK or a peer sent |
| `setting` | The path of a setting in the configuration, such as `regions.hk.api_token_env` |
| `region` | `jp`, `hk`, `en` or `kr` |
| `request_id` | The request that the event belongs to; see [Context](#context) |
| `route` | The template of its route, such as `/api/v1/players/by-profile-id/{profile_id}` |
| `worker` | The worker that the event belongs to; see [Context](#context) |
| `account` | The name of a game account in the configuration |
| `new_player` | Whether a login created the player, as `true` or `false` |
| `sdk_code` | The number that the SDK of the game answered with |
| `node` | The name of a node in the configuration, never its origin |
| `cooldown_ms` | How long a node, a path to the game or a failing Master version is left alone |
| `failover` | Whether the next node is asked after a failure |
| `status` | An HTTP status, for example that of a peer or of the CDN, as a number |
| `definition` | The message or enum type of the game that has something unknown |
| `number` | The number of the unknown field or enum value |
| `wire_type` | How an unknown field was encoded, for example `length_delimited` |
| `profile` | The profile of an asset dispatch |
| `target` | The start of the digest of a dispatch destination, or the name of a notification target |
| `stage` | The step of an asset dispatch, of a Master update or synchronization, or of the owner of a registry |
| `listen` | The address that the service listens on. With `internal_listen` there is a line for each of the two |
| `total` | A number of things, such as the configured nodes |
| `operation` | Permitted, not written at present |
| `completed` | Permitted, not written at present |
| `failed` | Permitted, not written at present |
| `bytes` | Permitted, not written at present |
| `cache_hits` | Permitted, not written at present |
| `attempt` | Permitted, not written at present |
| `job_id` | Permitted, not written at present |

**The names of accounts are in the log.** `account` is the `name` that the configuration gives to a
game account, in the events about its logins and its SDK session. Choose names that may appear in a log,
not an email address or a player ID. The ID of the player, the SDK user, credentials and device data are
never written. Up to 1.3.7 these events had no account, because the field was not permitted.

Upstream path health events (`upstream_path_*`, `sdk_path_*`, see
[REQUEST_POLICY.md](REQUEST_POLICY.md#upstream-path-health)) name no account. Headers, bodies, URLs,
credentials, raw decoder errors and resource names are not recorded by application call sites.
This is a field/target policy, not a sanitizer for arbitrary secrets embedded in allowed fields;
keep future event messages static and use sanitized error codes. CLI error diagnostics and
per-resource export reports retain their existing, separate behavior.

An event about a setting (`setting`) is the exception to static messages. Its text can name other
settings, the permitted range, a directory for the protocol and an environment variable, if the name
looks like one: letters, digits and underscores. It never has the value of the setting or the content of
the variable. These events have the following `error_code`:

| `error_code` | Meaning |
| --- | --- |
| `invalid_configuration` | The setting or its variable cannot be used. Every such setting has an event, then the program ends with `operation_failed` |
| `credential_unavailable` | A variable for the CDN is not set, empty or unusable. The service runs until something needs it |
| `credential_reused` | The variables of two settings hold the same credential, so a leak of one is a leak of both |
| `protocol_directory_replaced` | The setting names the default bundle of JP for another region, which uses its own |

One event is no fault: `internal_token_narrow` at the start names each setting whose token
[opens one internal route alone](DEPLOYMENT_CHECKS.md#internal-tokens-for-one-route).

A CDN root is a URL, so an event about the credential of one has `cdn_credential_env` as the end of its
path and does not say which root it is.

What the game answers although the protocol bundle does not define it (`protocol_unknown_*`, see
[PROTO_RELOAD.md](PROTO_RELOAD.md#answers-newer-than-the-bundle)) is named with `definition` (a message
or enum type), `number` and `wire_type`, and never with a value.

A field that is not in the table would be left out without a trace. `tests/log_fields.rs` therefore
fails when an event or a span of the program uses another name, and when a field is missing here.

## Context

What the program does for a request or in a worker, it does in a span. A span writes no line of its own;
its fields are added to every event inside it, at every `level`. When an event has a field of the same
name itself, its own value is written.

- **Requests.** Every request gets a UUID, which its events have as `request_id` together with `route`.
  This does not need the access log. With it, both logs and the response header `x-request-id` have the
  same UUID; see [ACCESS_LOG.md](ACCESS_LOG.md). A value that the caller sends is not used. A stale
  cache entry is refreshed after its request was answered, and those events still have its
  `request_id`. A path that no route takes has the route `<unmatched>`.
- **Regions.** Events of the routes of a region have `region`, as do those about its parts when the
  service starts. With `registry-serve` the routes have the region of its scope.
- **Workers.** Events of a worker have `worker` and `region`, so two regions that fail at the same time
  can be told apart. In the service a worker has the name of its section in the configuration:
  `master_update`, `master_sync`, `master_notify`, `master_git`, `master_database` and
  `asset_dispatch`, and `sdk_keepalive` for the check of the Global SDK sessions. `registry-serve` has
  `registry_owner` and `registry_notify`.

```json
{"timestamp":"2026-12-01T08:00:00.000Z","level":"WARN","target":"sirius_master_pipeline::sync::worker","queue_dropped_records":0,"fields":{"error_code":"request_failed","event":"master_sync_failed","message":"Master sync failed; installed snapshot retained","region":"hk","stage":"manifest","worker":"master_sync"}}
```

One-shot commands have no such context.

## Where it applies

Library embedders own their tracing subscriber; parsing a library configuration alone does
not install a process-global logger. The shipped command-line entry points initialize it.

For API deployments, place logging beside listen/tls/access_log at the deployment root.
A multi-region deployment rejects logging inside individual regions. `master-update` and
`master-sync` use the single-region configuration and `registry-serve` uses its own file.
Every other one-shot command (`master-import`, `master-git-commit`, `master-git-push`,
`master-git-adopt`, `master-db-import`, `master-db-migrate`, `asset-dispatch-*`,
`global-account`) and `--version` use default logging, even when it reads `SIRIUS_CONFIG_PATH`.
