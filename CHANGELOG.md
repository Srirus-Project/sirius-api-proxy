# Changelog

## Unreleased

- The image is based on Alpine 3.25, which brings Git 2.56 and OpenSSH 10.6.

## 1.4.0

**An upgrade from 1.3.7 needs no change of the configuration and no clean-up of the stored state. The same
holds for the way back, as long as none of the four [new settings](#new-settings) is used.** Both were
rehearsed with `scripts/upgrade-rehearsal.sh`: a publisher, a registry and a consumer changed their
releases one after the other and kept their directories, databases, Redis and configuration files.

### Before the upgrade

- **Look up who issued the certificates of the endpoints.** The new root store drops 22 old roots. An
  endpoint whose chain ends in one of them becomes unreachable. The built-in store is used for the game
  API (JP, HK, EN and KR), an HTTPS upstream proxy, PostgreSQL and `rediss://`; check each of them. The
  CDN, SDK, peer, notification and dispatch clients use the system store.
  - Dropped: Atos TrustedRoot 2011; Certigna; certSIGN ROOT CA; COMODO Certification Authority;
    DigiCert Assured ID, Global and High Assurance EV Root CA; emSign ECC Root CA G3 and C3, emSign
    Root CA C1; FIRMAPROFESIONAL CA ROOT-A WEB; GTS Root R2; QuoVadis Root CA 2 and 3; Secure
    Global CA; SecureSign Root CA12; SecureTrust CA; SwissSign Gold CA G2; TeliaSonera Root CA v1;
    Trustwave Global, Global ECC P256 and Global ECC P384 Certification Authority.
- **Remove `PGHOSTADDR`.** PostgreSQL connections (Master mirror, registry reads, client tokens) whose
  `host` is a DNS name are refused while the environment variable `PGHOSTADDR` holds an IP address.
  SQLx 0.9.1 would connect to that address instead. Earlier versions ignored the variable. A `host`
  that is an IP address still replaces it.
- **Check the idle time of reverse proxies and client pools.** A connection without a request is closed
  after 180 seconds, see [connections](#connections-and-shutdown). The usual 60 to 120 seconds are fine.
- **Use account names that may appear in a log.** The events about the logins and the SDK sessions of game
  accounts now have `account`, the name from the configuration, and `new_player`. Player IDs, SDK users and
  credentials are not written.
- **Adapt what reads the logs and the status documents:**

  | What changes | Up to 1.3.7 | Now |
  | --- | --- | --- |
  | `target` of every event | Began with `sirius_api_proxy` | The crate and module, see [log targets](#log-targets). Select events by `event` and `error_code`, or match every target that begins with `sirius_` |
  | `error_code` of `Master update failed; keeping installed snapshot` | A sentence | A stable code such as `integrity` or `http_status`; `stage` names the step and `status` the HTTP status of the CDN |
  | `error_code` of `Master sync failed; installed snapshot retained` | `master_sync_failed` | The reason. `master_sync_failed` is in `event`, the step in `stage` |
  | `GET /internal/v1/master-data/updater` during a maintenance of the game | `status: failed` with `Master version or approved CDN credential is unavailable` | `status: maintenance` with `the game is under maintenance`. **An alert for `failed` is silent then** |
  | The log during a maintenance | A failed update in every interval | The `event` `master_update_maintenance_started`, a warning, and `master_update_maintenance_ended` |
  | `last_observation.result` of the asset dispatcher during a maintenance | `unavailable` and a warning in every cycle | `maintenance`, and the `event` `asset_observation_paused` and `asset_observation_resumed` |
  | An asset job that delivered a newer version | `outcome_mismatch`, a warning | `superseded`, level info, which needs no operator. It is counted in `entries.failed` and `failed_by_code`. **The same code at level warn needs one**: the game has returned to that version, and nothing delivers it before `profile_revision` is raised, see `docs/ASSET_DISPATCH.md` |
  | The target of `Master notification was not accepted` | `target_name`, which the log left out | `target` |
  | The last line on standard error of a command or a failed start | The name in the code, such as `Error: Master`, or `Error: Target` of `master-update` during a maintenance | The text of the error and its causes, such as `Error: the game is under maintenance`. The exit code is the same. `NotAdoptable`, `RemoteChanged` and `cn is reserved` are still in the text |

- **Look for new warnings after the start.** Apart from `PGHOSTADDR` nothing that was accepted before is
  refused now, but four things are no longer accepted without a word: `credential_unavailable`,
  `credential_reused` and `protocol_directory_replaced`, see
  [configuration](#configuration-and-credentials), and `asset_dispatch_origin_spelling`, see
  [asset dispatch](#asset-dispatch).

### Upgrade order

- Owners, registries, consumers, peers and the asset updater can be upgraded in any order and one at a
  time. The messages between them are those of 1.3.7. A state directory still belongs to one process, so
  stop the old one before the new one starts.
- Upgrade first and use the new settings later, so that a failure has one possible reason and the way back
  stays short.
- `internal_token_envs` and `internal_listen` change what other services have to send or where. Their
  orders are in `docs/DEPLOYMENT_CHECKS.md` and `docs/LISTENER_TLS.md`. An asset updater with
  `refresh_token_env` cannot use `internal_listen` before it has a setting for a second root address.

### Going back to 1.3.7

- **Remove `metrics`, `region_health`, `internal_token_envs` and `internal_listen` from the configuration
  first, also from that of a registry.** 1.3.7 refuses a file with a key that it does not know and does not
  start. The API names the key; `registry-serve` only says `invalid standalone registry configuration`.
  - Before you remove `internal_token_envs`, give the services with a narrow token the internal token
    again. It works all the time.
  - After you have removed `internal_listen` and restarted, point peers, producers, the asset updater,
    Prometheus and scripts to `listen` again. Not before: until the restart `listen` answers 404 for them.
- Nothing else has to be undone. 1.3.7 reads the snapshots, the ledger, the Git state, the SDK sessions,
  the cached answers and the tables that this version has written. It counts a delivery with the new code
  `superseded` as `other`.

### New settings

All of them are optional and have no default. Without them there is no new route and no other behaviour.

| Key | Where | Effect |
| --- | --- | --- |
| `metrics.token_env` | Root of every configuration | `GET /metrics` in the text format of Prometheus, with a token of its own that must differ from every other credential. `docs/METRICS.md` has all names, labels and some alerts |
| `region_health.access`: `public` or `internal` | Root of every configuration | `GET /health/regions`: whether every region can do its work, with reasons from a fixed list, the last success and the failures in a row of each worker. The status is always 200, and a monitor looks for `"status":"ok"` in the answer. The route alone alerts nobody, see `docs/HEALTH.md` |
| `internal_token_envs.resource_read`, `internal_token_envs.master_notify` | Beside `internal_token_env`; in a registry only the second one, in `owner` | Two tokens that open one route each: the resource snapshot, for an asset updater, and the announcement of a Master snapshot, for its owner. `internal_token_env` is still required and still opens everything. See `docs/DEPLOYMENT_CHECKS.md` |
| `internal_listen` | Root of every configuration | A second address for the internal routes, those for peers and for the asset dispatcher, `/metrics` and an internal `/health/regions`; `listen` then answers 404 for them. `/health` is at both. See `docs/LISTENER_TLS.md` |

No metric contains a player, an account or a URL. The names of peers and of consumers in `targets` are
labels, and an unknown error code of the game is `other`.

### Connections and shutdown

- Connections that nobody uses are closed. Up to 1.3.7 a client that vanished, or that never finished a
  request, kept its connection and a file descriptor until the service ended. This holds for the API and
  `registry-serve`; `docs/LISTENER_TLS.md` has the rules:
  - A client has 180 seconds for the headers of a request, counted from the start of the connection or
    from the end of the answer before.
  - An HTTP/2 client gets a PING after 60 silent seconds and has 120 seconds to answer.
  - TCP keepalive drops a client whose machine is gone after about two minutes.
  - Requests, routes and downloads still have no time limit.
- When the operating system hands out no connection, usually because no file descriptor is left, the
  service tries again every second and logs one error and one line when it is over. Before, it tried 20
  times a second and logged nothing.
- SIGTERM and SIGINT are handled from the beginning of the start. In a container, where the service is
  process 1, a `docker stop` during the start was ignored and ended in a kill after ten seconds; now
  the service ends with status 0 without taking its port. A signal handler that cannot be installed is
  logged; before, it ended the service, or stopped it as if somebody had asked.
- When the service stops it no longer waits for TLS handshakes that are not finished. As before,
  requests that have begun are answered without a limit.
- The bearer tokens of the public, internal, peer, dispatch and registry routes, and the credential in
  a client token (`client_auth`), are compared as SHA-256 digests in constant time, so the time of a
  refusal no longer depends on how much of the value was right. The accepted requests and the 401
  answer are the same as before.

### Calls to the game

- A response that did not come from a gRPC server, such as the error page of a proxy, is refused by its
  headers and its body is dropped. Before, a page that never ended held its account and its call until
  `upstream.timeout_ms` and then answered 504 `upstream_timeout`. A page above
  `upstream.max_response_bytes` did not count for the path; now it is a path fault like any other one.
  An error page that breaks off halfway answers `upstream_protocol` instead of `upstream_transport`,
  so `upstream.anonymous_attempts` no longer repeats the call.
- `POST /internal/v1/accounts/reload` keeps the game session of a Global account whose SDK user, access
  key, device and pinned player are the same as before. Up to 1.3.7 a reload ended the sessions of all
  accounts, and one that had logged in less than `login_min_interval_seconds` ago answered 503 until
  then. An account that was disabled, or whose identity the SDK refuses, still logs in anew. Restart the
  service to force new logins of accounts that work.
- While the game answers `CLIENT_UPDATE_REQUIRED`, Global accounts without a session answer 503
  `account_unavailable` without a login, which the game would refuse, and without counting an attempt.
  The next successful call of the region ends that, normally the Version call after
  `upstream.version_max_age_seconds`. Accounts with a session and the SDK keepalive are not affected.
- `GET /internal/v1/protocol` and `POST /internal/v1/protocol/reload` answer `unknown_definitions`: fields
  and enum numbers that the game has sent since the active bundle was loaded and that the bundle does
  not define, at most 64, without values. The application log names each one once. An empty list means
  that nothing was seen, not that the bundle is up to date: see `docs/PROTO_RELOAD.md`.

### Master data

- The Master updater takes the version, the asset version, the CDN root and its credential from the
  answer to its own VERSION call. Before, it read them from what the service had seen last, so another
  request that the game refused at the same moment made the update fail until the next interval.
- The Master updater no longer loads a version again in every interval when its files are missing or broken
  on the CDN. From the second failure in a row on the wait doubles from `master_update.interval_seconds`
  to 30 minutes, or to the interval if that is longer. The game is asked as often as before and anything
  new is tried at once; `retry_at` in the status document and `cooldown_ms` in the log name the wait.
  Maintenance, a changed version and an unreachable CDN do not count, and `master-update` never waits.
- The status documents of the Master updater, of the synchronization and of the Git and PostgreSQL
  publication also have `last_checked_at`, `last_success_at`, `consecutive_failures` and `last_error`
  with `step`, `code` and `at`; `maintenance_since` is there during a maintenance. A running or failed
  pass keeps the last success. All former keys are unchanged. The codes tell apart what was one text
  before: an unknown field, a wrong hash, a wrong key, a busy writer and a full disk. All of them are in
  `docs/MASTER_NETWORK.md`. `GET /internal/v1/master-data/updater` and `/notifications` of a registry
  have the same keys, and the first one has `publication` for the publication alone.
- A registry with an `owner` publishes the snapshot that it has installed also while its source is
  unreachable. Up to 1.3.7 a failed synchronization ended the pass, so a snapshot that PostgreSQL had
  refused once stayed unpublished until the source was back. Consumers are notified of what went out.
  The status stays `failed` with `owner_sync_failed` as long as the source is down.
- The owner repeats a failed publication after 60 seconds, then after twice the wait and so on up to 30
  minutes, but never later than its interval. Such a pass asks the source, too. Before, the next attempt
  came after the whole interval, which can be a day.
- When both the synchronization and the publication of an owner fail, the log has `Registry owner update
  failed; published data retained` twice, with both `error_code`s and the new field `stage`. An empty
  registry whose source is down does that at every attempt.
- Git publication does not push when there is nothing to push. While the content is unchanged and the
  remote branch, as read at the start of the attempt, is already at the local commit, a cycle of
  `master_git` asks the remote once instead of three times. The receipt is the same as before. A commit
  that an earlier push did not deliver and a branch that is missing on the remote are still pushed. **A
  credential that has lost its write permission is therefore noticed only at the next real push.**
- Master Git commands also set `maintenance.auto=false`. Since Git 2.54 `gc.auto=0` no longer stops
  the maintenance after a fetch: a background process repacked the state repository outside the
  command deadline and the owner lock.
- Notices to consumers (`master_notify`, and `notify` of a registry) go to up to four targets at a time.
  Before, a target that did not answer held up all targets behind it for its whole request timeout. A
  target can now see a notice while another one is still being told, and their order is not fixed.
- A publication to PostgreSQL runs the statements that create the `sirius_master_*` tables only while a
  table, an index or a history column of 1.3.0 is missing. Before, each one repeated them, and `CREATE
  INDEX IF NOT EXISTS` locked the documents and the history against other writers and `VACUUM` until
  the publication ended. The tables themselves are the same.
- `master-db-migrate` sends publication times cut to microseconds. On Linux the time has nanoseconds
  and PostgreSQL rounded them, so a migrated event could be one microsecond later than in the file
  history. Rows already migrated and the migration receipts stay valid.
- `sirius-api-proxy master-update` has an error of its own when the game is under maintenance, and names
  the kind of a failed verification or storage. Before, it was `Error: Target` and `Error: Master`.

### Asset dispatch

- The dispatcher drops deliveries that a new version has overtaken; see "Outdated deliveries" in
  `docs/ASSET_DISPATCH.md`.
  - A delivery that no updater has accepted leaves the ledger when the game has another version for the
    same target. Before, it was submitted all the same, ran a second job for the new version and ended as
    `outcome_mismatch`. If the game returns to the old version, that version is dispatched again. Several
    versions that wait in a ledger of 1.3.7 are reduced to the current one by the first observation.
  - When an accepted job delivers a newer version than the one it was submitted for, its entry ends with
    the new failure code `superseded`.
- An updater that writes a job or publication ID in another form than lower case with hyphens gets the
  failure code `invalid_job_response`. Before, such an answer stopped the dispatch worker with
  `asset_outbox_storage`. The Sirius asset updater writes the expected form.
- The dispatch worker warns at the start (`error_code` `asset_dispatch_origin_spelling`) about a target
  whose `origin` has spaces around it, tabs, line breaks, a backslash or more than 2,048 characters. It
  is still accepted and keeps its delivery identities. Peers, the Master owner and notification
  targets refuse such a spelling, as before.
- A state of the ledger that the dispatcher has written also survives a power failure. Before, only its
  content was made durable, not its place in the directory. The same holds for the SDK session files and
  the marker of the Git state directory. Each write waits for the disk once more on Linux and macOS.

### Configuration and credentials

- A configuration that cannot be used is told completely and at once, for the service, `registry-serve`
  and the commands that read a file. What is accepted is the same as before.
  - A file that cannot be read, text that is no YAML, an unknown or wrong setting and a value out of range
    have different texts, with the line and the column where there is one. Before, a missing file was
    an `invalid application log configuration`.
  - Every setting with a problem has a line with its path, such as
    `regions.hk.upstream.timeout_ms: must be 100 to 300000`, and an event of its own in the application
    log: `error_code` `invalid_configuration` with the new field `setting`.
  - Every environment variable that is not set, empty or unusable is named, all of them at once. Its
    content is never shown, and neither is a name that does not look like one: letters, digits and
    underscores.
  - The text of a configuration is judged before any secret is read, so one with several faults can name
    another of them first than before.
  - A protocol bundle that cannot be used is told with its region, its file and the reason. Before, it
    was `Error: ProtocolDefinition` for all of them.
- New warnings at the start:
  - `credential_unavailable`: a variable in `cdn_credential_env` or `resource_snapshot.username_env` is
    not set, empty or unusable. The service runs without it, as before, until something needs it.
  - `protocol_directory_replaced`: a region other than JP names the default bundle of JP. It still uses
    its own default bundle instead.
  - `credential_reused`: two settings hold the same secret, which one leak would give away for both.
    Combinations that were refused before still are, and for `registry-serve` those were all but two
    consumers. These are only reported:

    | Credential | The same as |
    | --- | --- |
    | `cdn_credential_env` | A public or internal token |
    | The credential of a game account | A public or internal token, the token of an asset updater, a CDN credential |
    | `proxy_authorization_env` of `upstream` or `master_update.network` | Everything but another proxy, the metrics token and what a consumer, Git, the Master database or `client_auth` of the region has |
    | `username_env`, `key_hex_env` and `iv_hex_env` of `master_update` | The same and a proxy, but a key may be equal to an IV |
    | The signing key and the database password of `client_auth` | The credential of a consumer or of Git, and everything of another region but its counterpart. The signing key also the password of the Master database |
    | The password in `master_git.remote.proxy_url_env` | Everything but another proxy, the metrics token and the password of the Master database |
    | `global_login.sdk_app_key_env`, the password in `response_cache.url_env`, `username_env` and `proxy_authorization_env` of `resource_snapshot` | Everything but its counterpart in another section or region and the metrics token |

### Application log

- Events say what they belong to. Events of a request have `request_id`, `route` and `region`, also when
  the access log is off. Events of a worker have `worker` and `region`, so two regions that fail at the
  same time can be told apart. With the access log, both logs and the header `x-request-id` have the same
  ID. A program that expects exactly the old fields has to accept the new ones: `account`, `new_player`,
  `definition`, `number`, `wire_type`, `setting`, `stage`, `worker` and those of a request. An incomplete
  notification has an `error_code` as well. See `docs/APPLICATION_LOG.md`.
- New events:

  | Name | Level | It means |
  | --- | --- | --- |
  | `listener_accept_failed`, `listener_accept_recovered` | error, info | The operating system hands out no connection, and it does again |
  | `stop_requested` | info | SIGTERM or SIGINT arrived |
  | `signal_handler_unavailable` | error | SIGTERM or SIGINT would end the service at once |
  | `response_cache_unavailable`, `response_cache_recovered` | warn, info | Redis fails, and it works again. Before, an outage was silent. Calls go on without the cache as before |
  | `protocol_unknown_field`, `protocol_unknown_enum_value` | warn | The game sent something that the protocol bundle does not define |
  | `master_update_maintenance_started`, `master_update_maintenance_ended` | warn, info | The Master updater waits for the end of a maintenance |
  | `master_update_held` | info | A Master version that failed repeatedly waits for its next attempt |
  | `asset_observation_paused`, `asset_observation_resumed` | info | The same for the asset dispatcher |
  | `asset_dispatch_replaced` | info | An outdated delivery was dropped |
  | `internal_token_narrow` | info | A token of `internal_token_envs` is in use |

- `registry-serve` that ends with an error writes the event `operation_failed` (`error_code`, level error,
  `Sirius API Proxy stopped with an error`) as the service does. Before, only standard error had it.

### Log targets

Messages, codes and fields that are not named above are the same.

| Up to 1.3.7 | Now | Events |
| --- | --- | --- |
| `sirius_api_proxy` | `sirius_api_proxy::cli::service` | `Sirius API Proxy listening`, `Sirius Master registry listening` |
| | `sirius_api_proxy::cli` | `operation_failed` |
| `sirius_api_proxy::region` | `sirius_api_proxy::config::deprecated_alias` | `deprecated_region_alias` |
| `sirius_api_proxy::client` | `sirius_game::version` | Version refresh, `MASTER_VERSION_MISMATCH`, `CLIENT_UPDATE_REQUIRED` |
| | `sirius_game::path` | State of the upstream and the SDK path |
| | `sirius_game::login::revalidate`, `sirius_game::login::player_login`, `sirius_game::keepalive` | Global logins and SDK sessions |
| `sirius_api_proxy::resources` | `sirius_game::catalog` | Catalog hash of the resource snapshot |
| `sirius_api_proxy::sdk_session` | `sirius_global_sdk::session_file` | `sdk_session_*` |
| `sirius_api_proxy::node_routing` | `sirius_routing::router` | `node_*` |
| `sirius_api_proxy::asset_dispatch` | `sirius_dispatch::worker` | Asset dispatch |
| | `sirius_dispatch::worker::submit` | `asset_dispatch_busy` |
| `sirius_api_proxy::master_admission` | `sirius_master::admission` | `master_read_busy` |
| `sirius_api_proxy::master_registry` | `sirius_master::retention` | `master_retention_failed`, `master_retention_cleanup_failed` |
| `sirius_api_proxy::master_update` | `sirius_master_pipeline::update::worker` | Master updater |
| `sirius_api_proxy::master_sync` | `sirius_master_pipeline::sync::worker` | Synchronization from an owner |
| `sirius_api_proxy::master_git_worker` | `sirius_master_pipeline::git_stage` | Git publication |
| `sirius_api_proxy::master_database_worker` | `sirius_master_pipeline::database_stage` | Database publication |
| `sirius_api_proxy::master_notify` | `sirius_master_pipeline::notify::worker`, `sirius_master_pipeline::notify::targets` | Notices to consumers |
| `sirius_api_proxy::registry_owner` | `sirius_registry::owner` | `owner_sync_failed`, `local_verification_failed`, `database_publish_failed` |
| `sirius_api_proxy::registry_service` | `sirius_registry::notifier` | `served_state_unavailable`, `delivery_incomplete` |

### Source, image and release

- The source is a Cargo workspace: the library crates live in `crates/`, the package, library, program
  and image keep their names. Release archives and the image are built from the same package as before.
  The move changes no route, answer, configuration key, message between services, stored file or
  database table. `docs/ARCHITECTURE.md` describes the crates.
- The listener no longer uses `axum-server`. Its protocols, TLS settings and answers are the same.
- The image is compiled with Rust 1.100. The oldest supported compiler stays 1.96 and has a CI job of
  its own.
- The program in the Docker image allocates memory with mimalloc instead of the allocator of musl. The event
  ranking gets about twice the requests a second with 32 clients, and a request at a moderate load needs less
  than half the CPU time. It needs more memory: 1.5 MiB more after the start, 7 MiB more at rest after a load,
  and a peak of 61 MiB instead of 29 under load. Other builds are unchanged. zlib-rs for gzip was measured
  too and is not used; the numbers are in `docs/MEASUREMENTS.md`.
- The Alpine packages of the image (`ca-certificates`, `git`, `openssh-keygen`, `tzdata`) are installed
  again for every image that CI tests and publishes, instead of coming from the build cache. The smoke
  test prints their versions. For a local image use `docker build --pull --no-cache-filter runtime .`.
- A version tag publishes the Docker image and the GitHub release only after every CI job has passed
  on the tagged commit and every archive has been tested. Before, the image did not wait for the
  Windows and macOS tests.
- The GitHub release shows the section of this changelog. A tag with a `-` becomes a pre-release and is
  never marked as the latest release.
- `SHA256SUMS-<tag>.txt` lists plain file names, so `sha256sum --check` works in the directory with the
  downloaded archives. Before, it contained the directories of the build.
- The image is published by hand with the input `publish_image` of the Release workflow, which waits
  for CI as well. The Docker workflow has no manual start any more.

### Dependencies

- Security updates of the locked dependencies. No configuration or protocol changes. An advisory
  check of `Cargo.lock` now reports only that `chrono` is unmaintained (RUSTSEC-2026-0543), for
  which no fixed release exists.
  - Certificate checks: `webpki-roots`, `webpki-root-certs` and `rustls-webpki` no longer trust the
    emSign intermediates whose private key is public (RUSTSEC-2026-0381, -0382, -0383). rustls also
    rejects handshake messages sent at the wrong encryption level (RUSTSEC-2026-0285) and gets the
    fixes for RUSTSEC-2026-0346, -0348 and -0349.
  - HTTP/2: a client could make the listener queue empty DATA frames without limit, before any
    token check (RUSTSEC-2026-0258). Such a connection is now closed. A response that is dropped
    while its request is still open returns its share of the connection window at once.
  - JSON: nested raw values could overflow the stack and end the process (RUSTSEC-2026-0650).
  - Without a known way to reach them in this service: tokio, url, zstd, rustix and ctutils, and
    quinn and SQLite, which are in the lock file but not compiled.
- The other locked dependencies move to their newest releases that support Rust 1.96 and are at
  least a week old, among them redis 1.8.5, sqlx 0.9.1 and tar 0.4.47. rustls stays at 0.23.47:
  0.23.48 changes the preferred key exchange groups and deprecates the crypto provider in use.

## 1.3.7

- Master manifests may carry `releaseVersion` (`1.3.0.300`), which the game sends since client 1.3.
  The strict manifest parser rejected the new field, so every region failed with "Master validation
  or storage failed" as soon as its `client_version` was raised. The value is validated, kept in the
  stored and published source manifest, and optional. Like `resource_version` it is provenance and
  not part of `content_sha256`: older manifests, snapshots and content hashes are unchanged. Other
  unknown fields are still rejected.
  - A `master_sync` consumer on 1.3.6 or older refuses manifests that carry the field. Upgrade
    consumers before or together with the owner.
- The protocol bundles are unchanged. JP 1.3.0 and Global 1.3.1 only add fields to the operations the
  proxy uses.

## 1.3.6

- Global protocol 1.0.3 is the default for HK/EN/KR (`protocol/global/1.0.3`, native codecs). It
  is the same eleven-RPC subset as 1.0.1, extracted from the official Global 1.0.3 Android client,
  and only adds definitions, the same ones JP gained in 1.0.4: `Announcement.platform`
  (`AnnouncementPlatform`), the costume fields of `PlayerData` and `Notification` (new
  `entity/character_costume.proto`) and `ResourceType.RESOURCE_TYPE_CHARACTER_UNLOCKED_COSTUME`.
  Before, these fields were dropped. `PlayerLogin`, `GetServerList` and the other messages are
  unchanged. `protocol/global/1.0.1` stays for a restart-based rollback; a running service on
  1.0.3 cannot hot-reload back to 1.0.1.
- HK/EN/KR resource snapshots from the default bundle report `protocol_version` 1.0.3. Asset
  updater profiles must set `protocol_version: 1.0.3` together with the proxy switch.
- The examples use the current client versions: JP 1.0.5 and Global 1.0.3. The JP 1.0.5 client
  embeds the same protocol as 1.0.4 (its string literal table is identical), so JP stays on
  `protocol/sirius/1.0.4`.

## 1.3.5

- Global SDK keepalive. Each `cache.login` extends the SDK `access_key` to 30 days after the call,
  and the SDK has no refresh token. A region whose game session stays up, or an idle deployment,
  never sends `cache.login`, so the key could lapse.
  - Each region with Global accounts now checks once an hour (first check one hour after
    startup). It revalidates identities whose last successful `cache.login` is
    `global_login.sdk_keepalive_seconds` old (default 20 days; 1..28 days).
  - Regions sharing an identity revalidate it once. The keepalive keeps the game session,
    respects the login interval and daily cap, and skips refused or disabled identities and
    identities never revalidated by the deployment.
- The persisted SDK session keeps the time of the last `cache.login` even after its `id_token`
  expires or a `TOKEN_*` signal drops it, so the keepalive works across restarts.
- Account status adds `sdk_validated_at`, the identity's last successful `cache.login`.

## 1.3.4

- Global accounts: the SDK `app_ver` parameter follows the region's `client_version` instead of
  the fixed `1.0.1`. The official client sends its APK version name, so after the 1.0.2 update
  the proxy kept presenting an outdated SDK client. The other SDK parameters, the signature and
  the headers are unchanged in the Global 1.0.3 APK.
- `global-account bootstrap` requires `--client-version` and rejects an invalid one before
  anything is sent.
- Documented that the SDK's server configuration disables guest login for players
  (`config_tourist_login_switch: 0`) and that guest identities have been refused since 2026-10-01.

## 1.3.3

- Global accounts: the regions of a deployment share one SDK session per identity.
  - Before, each region ran its own `cache.login` for the same identity, and again after every
    restart: three SDK logins within a second per restart. On 2026-10-01 production identities
    were blocked by the SDK's risk control (code 900200).
  - Now `cache.login` runs once per identity and the other regions reuse the result while the
    `id_token` is valid (JWT `exp` minus 5 minutes) and no `TOKEN_*` signal marked it stale.
- An SDK refusal (`SDK_REFUSED`, and now also `SDK_CAPTCHA`) is shared too. Every region
  disables the account without sending anything, and the identity is not retried for
  `global_login.sdk_refusal_retry_seconds` (default 86400; 3600..2592000), across account
  reloads too.
- A request that waited for another region's `cache.login` does not repeat it when it failed;
  it answers 503 `upstream_unavailable`. A `TOKEN_*` signal about an `id_token` that another
  region has already replaced no longer invalidates the new one.
  - Before, a reload retried at once. A reload still starts a new session when the identity
    file holds another access key.
- New optional `global_login.state_directory` keeps each identity's SDK session and refusal
  across restarts.
  - Files are private and atomic, and never hold the access key. A restart within the `id_token`
    lifetime sends no SDK request; a restart under a refusal sends nothing.
  - `global-account verify` and the service share it safely. They serialize `cache.login` with a
    lock file and keep each other's newer refusal.
  - Every region of a deployment must name the same directory.
- Account status adds `sdk_session` (`none`, `valid`, `stale`, `expired`, `refused`).
  `global-account verify` reports `sdk_cache_login: reused` when it reused a persisted session.

## 1.3.2

- JP protocol 1.0.4 is the default (`protocol/sirius/1.0.4`, native codecs). It is the same
  ten-RPC subset as 1.0.3, extracted from the official 1.0.4 client, and only adds definitions:
  `Announcement.platform` (`AnnouncementPlatform`), the costume fields of `PlayerData` and
  `Notification` (new `entity/character_costume.proto`) and
  `ResourceType.RESOURCE_TYPE_CHARACTER_UNLOCKED_COSTUME`. Before, a 1.3.1 service dropped these
  fields. The JP examples use `client_version: 1.0.4`, which the JP server now requires.
  `protocol/sirius/1.0.3` stays for a restart-based rollback; a running service on 1.0.4 cannot
  hot-reload back to 1.0.3 (that would remove fields).
- The reduced test baseline `tests/fixtures/proxy-descriptors.pb` is regenerated for 1.0.4 from
  the client's embedded descriptors with the same reduction that reproduces the 1.0.3 baseline
  byte for byte.
- JP resource snapshots now report `protocol_version` and `client_version` 1.0.4. A JP asset
  updater profile must set both to 1.0.4 (the updater's JP default is still 1.0.3).
- Live-verified with a JP 1.0.4 guest account (2026-10-01): Whoami, own player data, profile,
  event/song/challenge rankings, and the JP `PLAYER_NOT_FOUND` → 404 mapping from 1.3.0.

## 1.3.1

- Global accounts: an `SDK_REFUSED` login now reports the SDK's numeric refusal code as
  `last_sdk_code` in the account status and as `sdk_code` in the warning, so an operator can tell
  why the SDK refused an identity. Previously only `SDK_REFUSED` was visible.

## 1.3.0

The remaining batches of the second comparison with the original (Haruki-Sekai-API `9a53714`), adapted
rather than copied: upstream robustness, Master publication and storage operations, smaller
improvements and hardening. Includes everything in 1.2.4.

- Node routing: authenticated public reads (profile, event ranking and deck, music and challenge
  ranking) now fail over to the next node when a peer answers HTTP 400, 401, 404, 405, 413, 415
  or 422, which executors 1.2.0 and later send only before dispatch (wrong peer token, route or
  region not served, rolling-upgrade contract skew). Such answers still count as target
  failures and cool the node down; other statuses stay terminal. No wire, configuration or
  error-code change.
- `node_target_failed`, `node_cooldown_started` and `node_probe_failed` carry the peer's HTTP
  `status` when it answered one.
- Development: the ignored `perf_stages` test prints per-stage latency (min, median, p90) for
  native versus dynamic decoding and encoding on every JP and Global route, the Master import
  stages (SHA-256, Rijndael, gunzip, JSON parse and validation, snapshot install), Master and
  registry reads, and memory response-cache serialization. It runs only on request
  (`cargo test --release --locked perf_stages -- --ignored --nocapture --test-threads=1`),
  asserts no timings and changes no runtime behavior or configuration.
- Master table reads (`/master-data/tables/{name}`, `snapshots/{id}/tables/{name}/{hash}`,
  `database/by-hash/{hash}/tables/{name}` and the standalone registry's table route) are admitted
  through 16 process-wide permits, held until the connection has taken the last 64 KiB piece of
  a 200 body (a client that does not read keeps its permit). After waiting 5 s in FIFO order
  they answer 503 `master_unavailable`; 304s and errors release at once, Content-Length is kept,
  and manifests, history and bundles are unaffected. No configuration.
- Master tables are validated as JSON without building an in-memory document (the same
  accepted and rejected inputs, recursion limit, UTF-8 and number checks), which lowers
  per-read memory and CPU on registry, pinned, bundle, import and database table reads.
- Unchanged CDN and sync polls no longer reparse tables whose byte length and SHA-256 match the
  snapshot index (`tables.json`), which is written only after the tables were validated;
  legacy 1.1 snapshots without an index are still parsed, and serving reads still validate.
- New Master Git commits end with a second paragraph holding one trailer,
  `Sirius-Content-SHA256: <content_sha256>`, the scoped content identity served at
  `by-hash/{content_sha256}/manifest`. The subject, tree, manifest, receipt and adoption are
  unchanged, existing commits are not rewritten, and identical content still reuses the previous
  commit, so a reused commit may carry another identity's trailer or none. The trailer is
  informational: Sirius never reads it, and it is not proof of content. Tooling that compares
  the full message (`%B`) byte-for-byte with 1.2.x sees the extra paragraph; `%s` is unaffected.
- Optional negotiated response compression: root `http_compression: {enabled: true}` (single
  file, multi-region root only, standalone registry) encodes status 200 `application/json`
  bodies of at least 1024 bytes with gzip or zstd (fastest level) on the public API and the
  registry's public Master routes, with a weak ETag and `Vary: Accept-Encoding`. `/health`,
  internal, peer and asset dispatch admin routes, error bodies, 304s and bundles stay identity;
  request bodies are never decoded. Absent or disabled, responses are byte-identical to 1.2.x.
  Outbound SDK, CDN, peer, dispatch and sync requests still send no `Accept-Encoding`.
- `json_client_errors` now also drops `Content-Encoding` when it replaces a non-JSON error body.
- `GET /api/v1/master-data` and `/master-data/tables/{name}` (and their regional paths) now
  return a strong content ETag (the SHA-256 of the exact bytes; for a table it equals the pinned
  table ETag) with `Cache-Control: private, no-cache`, and answer `If-None-Match` with an empty
  304 only after the region and index integrity checks, so corruption still answers 503.
  Additive: a client that sends `If-None-Match: *` or a matching validator now gets 304 where
  it used to get 200.
- JP `profile` lookups answering gRPC 2 or 7 with `x-sirius-error-code: PLAYER_NOT_FOUND` now
  return 404 `not_found` and leave the account alone, as Global has since 1.2.2. They used to
  answer 502, and on gRPC 7 the JP account was disabled. The evidence is static (the iOS 1.0.3
  client), not a live test; JP `event_deck`, other statuses and `PLAYER_NOT_EXISTS` are
  unchanged. A JP executor now emits the terminal peer kind `not_found`, which callers parse
  since 1.2.2; no wire-format change.
- `/health` (single-profile, multi-region and registry servers) adds `uptime_secs`: whole
  seconds since the process entered `main()`, on a monotonic clock, reset on restart. The key is
  additive and `/health` stays liveness only, with no readiness, account or upstream data.
- Identical concurrent Version, server-list and announcement reads share one upstream call
  (and one peer POST under node routing), even with the response cache disabled; the outcome,
  errors and timeouts included, answers every joined request, each within its own deadline.
  Rankings join only with `upstream.coalesce_public_reads: true`. Profiles, decks, private data
  and named-account calls never do. API and peer wire format are unchanged.
- The per-region lock that serialized every call without an account under `session_lock: true`
  is replaced by `upstream.anonymous_max_inflight` (default 4, capped by `max_inflight`), so a
  slow Version no longer holds back announcement reads. This changes live traffic: up to four
  anonymous RPCs now overlap. `anonymous_max_inflight: 1` restores the 1.2.x serialization.
- Path outages no longer cool accounts. Transport, protocol, deadline and bare gRPC 14 failures
  stay an account's only while that account alone fails; once a second account or an anonymous
  call fails in the same run, the run's charges are withdrawn and, at
  `account_pool.failure_threshold`, the region's path opens: new calls get 503
  `upstream_unavailable` (instead of 504/502 per request) before any upstream contact or Global
  login, peers answer `unavailable_before_dispatch`, and one probe per min(`cooldown_seconds`,
  5 s) closes it again. Cache hits are still served.
- Global SDK transport and malformed-response failures no longer cool the account; they open a
  separate SDK path the same way. `GET /internal/v1/accounts` adds `path` and, on Global,
  `sdk_path`. No configuration or wire change.
- A dead or blackholed game connection is detected by HTTP/2 PING within about interval +
  acknowledgement timeout (15 s by default) while a call is open on it: the call fails as 502
  `upstream_transport` instead of 504 `upstream_timeout` at the deadline, and the next call
  reconnects. Idle connections are not pinged. New keys `upstream.http2_keepalive_interval_ms`
  (0 disables) and `upstream.http2_keepalive_timeout_ms`; profiles with `timeout_ms` below 4000
  keep the 1.2.x behavior unless a key is set. API and peer wire format are unchanged.
- `x-master-version` no longer stays at the first observed value for the life of the process: a
  call first refreshes it by a Version call once it is older than the new
  `upstream.version_max_age_seconds` (600, 60..86400; other calls do not wait, the refresh uses at
  most half the remaining deadline, a failure keeps the old header for 30 s), and after a response
  carried `MASTER_VERSION_MISMATCH`, in which case the next call waits for one Version call sent
  without the rejected header. The failed call is not replayed.
- `MASTER_VERSION_MISMATCH` and `CLIENT_UPDATE_REQUIRED` no longer count against JP or Global
  accounts, whatever their gRPC status (7/16 used to disable the account; on Global 16 dropped the
  session), including on the JP identity check before private data, and are never retried as
  anonymous reads. Both codes are in the JP 1.0.3 and Global 1.0.1 clients; their gRPC status and
  whether the game enforces a fresh version are unverified, and the design depends on neither.
  API and peer wire format are unchanged.
- Response-cache hits (fresh, or stale inside `stale_while_revalidate_ms`) no longer queue behind
  `upstream.max_inflight`, the protocol reload barrier or account selection: they take no permit,
  do not count in `active_calls` and never touch account or path health. Misses, maintenance,
  calls that must bootstrap the Master version and peer queries with another schema hash are
  admitted as before.
- With every account cooling or disabled, a region with a stale window now answers a query from
  an entry still retained for any pool account instead of 503 `account_unavailable` (peers:
  instead of `unavailable_before_dispatch`), without refreshing it. With a window of 0 nothing
  changes. No configuration or wire change.
- New one-shot `master-git-adopt GIT_STATE_DIRECTORY REMOTE_URL` recovers Master Git
  publication stuck on `remote_history` after lost local state or a manual remote commit such
  as a README: it fast-forwards the local managed branch to the remote head when the newest
  `Sirius Master` commit among the last 64 is a publication of the profile's scope and layout,
  and refuses divergence (`RemoteChanged`) or unrecognized history (new static error
  `NotAdoptable`). It never pushes; the next publication continues on the adopted head, and
  manually added files leave the next tree. Publication, configuration and the worker are
  unchanged (the worker never adopts).
- `master_git.timeout_seconds` (default 120, range 10–600) sets the single time budget for all
  Git commands of one publication or adoption attempt, previously fixed at 120 s.
  `SIRIUS_MASTER_GIT_TIMEOUT_SECONDS` overrides it for one `master-git-commit`, `-push` or
  `-adopt` run. HTTP(S) Git transfers now also abort after 30 s below 1000 bytes/s. The Git
  status endpoint reserves the static error code `timeout_config` for an invalid budget, which
  configuration validation already rejects. Omitting the field keeps 1.2.x behavior.
- PostgreSQL Master history keeps each event's `version`, `resource_version`, `file_count` and
  `total_size`, also after the snapshot is pruned, and now reports its `published_at`. File
  history entries add `resource_version`. All fields are additive; events written before 1.3.0 or
  by a 1.2.x writer report null metadata and are not backfilled.
- The first 1.3 publication or migration adds the history columns once (an exclusive lock on the
  history table for that transaction; the role must own it). 1.2.x readers and writers keep
  working against the upgraded table, and migration receipts written by 1.2.x still replay.
- PostgreSQL Master reads (`/api/v1/master-data/database/*` and registry `backend: postgres`)
  have their own deadline, `connection.read_timeout_seconds` (1–600, default
  min(`timeout_seconds`, 30)), which also sets the read connections' server statement/lock
  timeouts; waiting for a read connection gives up after 5 s. Reads that previously waited up to
  `timeout_seconds` (default 120) now answer 503 `master_unavailable` sooner; set
  `read_timeout_seconds` to keep the old budget. Publication, import and migration keep
  `timeout_seconds`. No circuit breaker or file fallback is added.
- New `GET /internal/v1/asset-dispatch/status` (regional: `/internal/v1/{region}/...`, internal
  bearer) reports the asset dispatch worker's phase (`pending`, `observing`, `reconciling`,
  `idle`, `stopped` with `stop_reason`), the last observation and reconciliation outcomes,
  working-ledger counts including busy retries, and failures by known code (others as `other`).
  It always answers 200 without the 16-command queue, so a busy worker is distinguishable from a
  stopped one where the entry routes answer 503. No configuration is added; existing routes,
  the list's constant `status: "ready"`, the ledger and log events are unchanged.
- Optional file snapshot retention: `master_retention.keep_snapshots` (2..10000, with
  `master_update` or `master_sync`) and registry `owner.retention` keep the newest installations
  along the committed chain and remove older ones after each settled update or sync pass (also
  unchanged ones; at most 64 per pass, oldest first). The boundary is recorded in
  `retention.json`; staging, orphan and legacy directories are never touched. Off by default:
  nothing is deleted and no output changes unless configured.
- Master history (and `master-db-migrate` receipts) gain `retention_boundary`, present only when
  true, and stop there; pruned snapshots, tables, content identities and bundles answer 404.
  Update and sync results gain `pruned_snapshots` when retention is configured. Downgrade
  warning: after a pass has pruned, 1.2.x history, by-hash lookup and `master-db-migrate` fail on
  the missing directories (current reads, updates and sync are unaffected).
- The Docker builder compiles dependencies in a separate cargo-chef 0.1.78 layer (installed
  pinned and `--locked`), so source-only changes, version bumps and other `VERSION` build
  arguments skip the dependency compile. The runtime stage, image contents and paths are
  unchanged. The build context is now a whitelist (Cargo files, `build.rs`, `src`, `protocol`,
  `LICENSE*`), and the Docker workflow also runs for pull requests that change `build.rs`.

## 1.2.4

Behavior restored from a second comparison with the original (Haruki-Sekai-API `9a53714`),
adapted rather than copied.

- Maintenance answers 503. A failed game call whose response carries `UNDER_MAINTENANCE` now
  returns HTTP 503 with code `maintenance` (it was 502), is not retried, does not count against
  the account (JP accounts previously cooled down on gRPC 14 with that code) and is not a node
  fault. Peers keep the wire format: a 1.2.4 caller maps the executor's gRPC status plus
  `observation.maintenance` to 503, a 1.2.3 caller still answers 502.
- Error bodies add a stable `code` and, for game failures, `grpc_status`:
  `{"error": "...", "code": "...", "grpc_status": 2}`. The `error` text of `not_found` and
  `account_unavailable` no longer claims "environment not found" / "not configured". Framework
  rejections (malformed path, query or body, unknown route, wrong method, oversized or wrongly
  typed body) are now JSON of the same shape instead of plain text or an empty body, and never
  echo the input. Status codes are unchanged. See the code table in the README.
- Master CDN downloads retry: `master_update.network` defaults to 3 attempts (was 1) with the
  unchanged 250 ms doubling backoff, including when the block is only partly written. The
  `resource_snapshot` `.hash` request keeps one attempt. `attempts: 1` restores the old behavior.
- Asset dispatch classifies the updater's answer to a submission instead of recording every
  failed POST as `submission_ambiguous`: 429/503 (busy) resubmit with the same Idempotency-Key at
  the next cycle until the 10th busy answer (`submission_refused`); 400/404/405/413/415/422, 401/403 and 409
  fail at once as `submission_rejected`, `submission_unauthorized` and `idempotency_conflict`.
  These are not adoptable; fix the configuration and raise `profile_revision`. Transport errors
  and other 5xx remain ambiguous. Dispatch warnings carry `region`, `profile`, `target` (a
  destination digest prefix), `stage` and the HTTP `status`.
- Node routing logs health transitions once each (`node_cooldown_started`, `node_probe_failed`,
  `node_recovered`, `node_unavailable`, `node_router_ready`) with the node name and error code;
  target failures are logged at debug with `failover`.
- The Docker image includes `ssh-keygen`, so `master_git.signing.format: ssh` works in the
  official container (it failed every signed commit before). The container smoke test signs and
  verifies a commit offline.

## 1.2.3

- The Docker image includes `git`. `master_git` commits and pushes Master repositories by running
  the git executable, which the 1.2.0–1.2.2 images did not contain, so Master publication failed
  in the official container. The container smoke test now runs `git --version`.

## 1.2.2

- Global `profile` and `event_deck` lookups: `PLAYER_NOT_FOUND` names the looked-up player, so
  the proxy answers 404 and keeps the account session. 1.2.1 treated it as the account's own
  player: every unknown or other-region profile ID dropped the session (a new PlayerLogin, subject
  to `login_min_interval_seconds`), two in a row disabled the account, and the answer was 502.
  Other codes on these lookups (for example `TOKEN_*`) still apply to the account.
- Peer queries add the terminal failure kind `not_found` (no failover, no node cooldown).
  Pre-1.2.2 routing callers cannot parse it; upgrade callers before or with their executors.
- Live-verified on HK/EN/KR (2026-09-27): announcements, song ranking and profile lookup, now
  reported as `live_verified` in `/api/v1/regions`. A profile ID from another Global region
  answers like an unknown one: the servers do not share players, although one SDK guest identity
  gets its own player on each server.

## 1.2.1

- Global (HK/EN/KR) player accounts. An account references a private SDK guest identity file
  (`global_identity_file`, schema 1, mode 0600) and a `global_login` policy. The first
  authenticated request logs in under the account's session lock: SDK `cache.login` (signed like
  the Android SDK, official `l11`/`l12`/`l13-sdk-login-intl.biligame.net` HTTPS origins only, no
  redirects or retries) then `PlayerLoginService/PlayerLogin` (area 6, channel 2001, brand 5).
  The credential stays in memory. `TOKEN_*`/`PLAYER_NOT_*`/`CONCURRENT_DEVICE` drop the session,
  `BAN_*` and SDK CAPTCHA/refusals disable the account, `AEGIS_*` cools it down; logins are bounded
  by `login_min_interval_seconds` and `max_logins_per_day`. Failed requests are never replayed.
- Global offers the JP operations: profile by profile ID, event ranking and deck, song and
  challenge rankings, announcements, player data and account identity. Authenticated Global calls
  add `x-player-bid` and `x-resource-version`. Whoami is never sent on Global (production rejects
  it); the account identity is the PlayerLogin result. Login and player data are live-verified;
  the other reads are implemented but not yet exercised live. `/api/v1/regions` reports
  per-operation `operations` status and `capability: global_proxy`.
- New one-shot commands: `global-account bootstrap` (creates one SDK guest only with
  `--create-sdk-guest`, refuses to repeat an attempt) and `global-account verify` (one
  `cache.login` and one PlayerLogin for a configured account).
- `protocol/global/1.0.1` is now the client's own descriptor subset for these RPCs plus
  `PlayerLogin` (47 files), without Whoami. `ServerInfo` field 8 is validated by number; the client
  names it `areaID`, and `/api/v1/servers` keeps publishing `areaId`. The previous two-RPC bundle
  cannot be hot-reloaded into the new one, and 1.2.1 refuses to start with it
  (`Error: ProtocolDefinition`): a Global `protocol_directory` outside the release package must be
  replaced with the package's `protocol/global/1.0.1` before restarting.
- Global account status adds `session_state`, `last_login_at`, `logins_24h` and
  `last_error_code`. Response cache account scopes for Global use the account name and SDK uid,
  never the rotating credential. JP accounts and cache keys are unchanged.
- Upgrade note: Global profiles now reject static game credentials (`player_id_env`,
  `credentials_file`); Global authenticated operations answer 503 instead of 501 when no
  account is configured.
- Global (HK/EN/KR) resource snapshots, opt-in with `resource_snapshot`. `resource_version` is
  the Global VersionResponse field 2 `resourceVersion`; `x-asset-version: unknown` is ignored.
  `platform_hash` is the base catalog's `{default_cdn_root}/asset/{platform}/catalog_{version}.hash`,
  fetched with one bounded GET (256 bytes, no redirects). The result, including failures, is
  memoized per root and version for `catalog_hash_ttl_seconds`.
  `resource_snapshot.cdn_authorization` is `none` (verified for the Global resource CDN) or
  `basic`, validated like `master_update.cdn_authorization`. It is rejected for JP. A
  server-announced different root is never followed.
- Global snapshots use schema 3 with explicit `catalog_layout` (`global`), `catalog_url`,
  `bundle_base_url` and `cdn_authorization`; anonymous snapshots have an empty
  `credential_ref`. JP snapshots stay schema 2 without these fields.
- Upgrade note: updaters before 1.2.1 reject schema-3 snapshots. Upgrade the updater before
  enabling `resource_snapshot`. JP pairs are unaffected.
- The Traditional Chinese region is renamed from `tw` to `hk`, the identifier the game uses (CDN
  `/prod/hk_…`, `l12-prod-hk-…` endpoints, server list). `Region::Hk` serializes as `hk` in
  `/api/v1/regions`, `/api/v1/hk` and `/internal/v1/hk` routes (including `regional_paths`),
  scopes, manifests, content identity, receipts, Git commit messages, hints, notifications, sync,
  asset updater jobs, errors and logs. The area ID stays 2. `docs/examples/tw.yaml` is now
  `docs/examples/hk.yaml`.
- Deprecated: `tw` is accepted only as a configuration/CLI alias of `hk` (`region`, multi-region
  map keys, `scope.region` of `registry-serve`/`master-db-*`, `master-import --region`), with one
  `deprecated_region_alias` warning at startup. A `regions` map with both keys is rejected. Paths
  and wire formats never accept it (`/api/v1/tw` is 404).
- Upgrade note: snapshot receipts and Git state markers recorded as `tw` are read as `hk` (the
  marker is rewritten); `content_sha256` of such snapshots changes with the scope. PostgreSQL
  Master rows, `client_auth` grant rows and asset dispatch state keyed by the old name are not
  migrated. Upgrade peers, registries and consumers of this region together. See
  `docs/REGIONS.md#the-hk-identifier`.
- Master Git publication gains `master_git.layout: indented_root`: every table re-indented
  (whitespace only, tokens preserved) at the repository root plus `version.json` with
  `dataVersion` and `assetVersion`. `native` remains the default and its tree is unchanged.
- `master_git.branch` selects the published branch (default `master-data`), for example `main`.
- Master snapshots record the asset version from the same game VERSION response as the Master
  version (JP: the `x-asset-version` header). Manifests expose it as optional `resource_version`,
  excluded from `content_sha256`; owner-to-consumer sync carries it. A snapshot without it is
  reinstalled once when the game reports one for the same Master version.
  `master-import ... --resource-version VERSION` records it for local imports.
- `indented_root` publication without recorded provenance fails with
  `asset_version_unavailable`, leaving refs unchanged.
- Upgrade note: consumers reject unknown manifest fields, so upgrade consumers and registries
  before owners that record provenance.
- The Master pipeline is enabled for HK, EN and KR: `master_directory`, `master_update`,
  `master-import`, registry routes, `master_sync`, `master_notify`, `master_git`,
  `master_database` and `registry-serve`. CN stays rejected. Global downloads use the same
  `{CdnRoot}/master/{version}/…` layout and Master key/IV as JP. The asset version comes from the
  Global VersionResponse `resourceVersion`.
- `master_update.cdn_authorization`: `basic` (default, required for JP) or `none`. `none` sends no
  Authorization header. It is accepted only for HK/EN/KR, without `username_env`, and when
  `default_cdn_root` has no credential reference. It never follows a server-announced root. Global
  profiles no longer need a CDN credential reference. `master_update.username_env` is required
  only for `basic`.
- Snapshot receipts and the Master status record `region`. Receipts without one are legacy JP
  snapshots, so JP content hashes and Git trees are unchanged. Reads, registry and history,
  sync, Git and database publication, and new installations reject a snapshot recorded for
  another region. `master-import ... --region hk|en|kr` records a Global import.
- The standalone registry's `regional_paths` uses the scope's region (`/api/v1/{region}`,
  `/internal/v1/{region}`) instead of always `/jp`. Multi-region deployments reject shared Master
  directories, shared Git state directories and shared Git remotes across regions.
  `GET /api/v1/regions` adds a `master_data` flag.
- `docs/examples/{hk,en,kr}.yaml` and the multi-region example use the verified server-list CDN
  roots instead of placeholders, and ship commented Master blocks.
  `docs/examples/master-publisher.yaml` shows JP/HK/EN/KR `master_update` plus `indented_root`
  Git publication.

## 1.2.0

Restores the reusable service capabilities of the original Haruki API for Sirius. Sekai-specific
models, Ent code, CP/Nuverse login and unverified Global login are not restored; see
`docs/CONFIG_AUDIT.md` for the field-by-field audit and `docs/RESTORATION_1_2.md` for the ledger.

- Multi-region deployments with per-region protocol, credentials and isolated state; v1.1
  single-region configuration remains valid and CN stays reserved.
- Account pool with per-account session locking, health/cooldown and live credential reload.
- Scoped response cache with optional Redis backend and stale-while-revalidate; private data
  never enters public cache entries.
- Upstream proxies, deadlines, bounded retries, listener TLS, application and access logs,
  trusted forwarding and remote node routing with priorities and failover.
- Master registry: verified manifests, pinned tables, history, content-hash lookup, snapshot
  tar bundles, owner/consumer synchronization and update notifications.
- Optional PostgreSQL Master mirror (exact JSON bytes plus JSONB), history migration and
  configurable read pool; optional Git publication with signing, proxies and background retry,
  including Windows process-tree containment.
- Standalone `registry-serve` without game configuration: file or PostgreSQL backends,
  owner pull, local publication and outbound consumer notifications.
- Optional per-client API tokens (`client_auth`) with PostgreSQL users and region grants,
  failing closed unlike the original open mode.
- Durable asset-updater job dispatch with idempotent submission and completion tracking.
- All configuration structures reject unknown fields; every shipped example is parse-tested.

## 1.1.0

- Add explicit JP/TW/EN/KR identities and reserve CN without enabling unverified networking.
- Separate region, platform and environment; reject mismatched known service endpoints.
- Document capability boundaries and paired-service upgrade requirements in `docs/REGIONS.md`.
- Generate independent native JP and Global protobuf codecs, retaining compatible dynamic reload.
- Add authenticated region capability and Global server-discovery routes; expose resource version observations.
- Emit region-bearing schema-2 snapshots and select the requested platform hash.
- Refuse Global operations outside the verified discovery/version protocol rather than using JP messages.


## 1.0.0

- Add a default-on `session_lock` configuration switch for upstream RPC serialization.
- Initial public-release candidate for BanG Dream! Our Notes.
- Replace the pre-release Viola codename with Sirius configuration filenames,
  SIRIUS_* environment variables and container user names. Old names are not aliases.
- Retain the appropriate Haruki derived-from attribution and MIT notices.
- Include runtime files, configuration examples, documentation and licenses in release archives.
- Keep real credentials, downloaded content and private research out of public artifacts.

See README.md for supported features, validated scope and current limitations.
