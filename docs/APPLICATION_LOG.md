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

Allowed fields are message/event/stage/region/job_id/status/error_code, progress counters
(completed/failed/total/bytes/cache_hits), listen/operation/attempt, the asset dispatch
profile/target (a destination digest prefix) and the node routing node/cooldown_ms/failover
(a configured node name, never its origin); node routing failures may also carry the peer's
HTTP `status` as a number. Upstream path health events
(`upstream_path_*`, `sdk_path_*`, see [REQUEST_POLICY.md](REQUEST_POLICY.md#upstream-path-health))
use only event/region/error_code/cooldown_ms and never name an account. Headers, bodies, URLs,
credentials, raw decoder errors and resource names are not recorded by application call sites.
This is a field/target policy, not a sanitizer for arbitrary secrets embedded in allowed fields;
keep future event messages static and use sanitized error codes. CLI error diagnostics and
per-resource export reports retain their existing, separate behavior.

Library embedders own their tracing subscriber; parsing a library configuration alone does
not install a process-global logger. The shipped command-line entry points initialize it.

For API deployments, place logging beside listen/tls/access_log at the deployment root.
A multi-region deployment rejects logging inside individual regions. `master-update` and
`master-sync` use the single-region configuration and `registry-serve` uses its own file.
Every other one-shot command (`master-import`, `master-git-commit`, `master-git-push`,
`master-git-adopt`, `master-db-import`, `master-db-migrate`, `asset-dispatch-*`,
`global-account`) and `--version` use default logging, even when it reads `SIRIUS_CONFIG_PATH`.
