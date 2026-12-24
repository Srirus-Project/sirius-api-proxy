# Master CDN request policy

Master downloads have an independent HTTP client; `upstream` controls game gRPC traffic only.
The optional `master_update.network` section applies to both the manifest and encrypted tables:

```yaml
master_update:
  username_env: SIRIUS_CDN_USERNAME
  key_hex_env: SIRIUS_MASTER_KEY_HEX
  iv_hex_env: SIRIUS_MASTER_IV_HEX
  interval_seconds: 300
  network:
    connect_timeout_ms: 10000
    request_timeout_ms: 60000
    update_timeout_seconds: 600
    attempts: 3
    retry_delay_ms: 250
    max_retry_delay_ms: 5000
    # proxy_url_env: SIRIUS_MASTER_PROXY_URL
    # proxy_authorization_env: SIRIUS_MASTER_PROXY_AUTHORIZATION
```

`cdn_authorization` (default `basic`) is independent of the network policy. `basic` requires
`username_env` and a credential for the CDN root. `none` sends no Authorization header and is
limited to HK/EN/KR (see [region support](REGIONS.md#cdn-authorization)).

The shown values are the defaults. Since 1.2.4 a Master update makes 3 attempts per request
(250/500 ms backoff), like the original updater's Master downloads; 1.2.0–1.2.3 made one
attempt.
Omitted fields keep these Master defaults even when the block is partly written; set
`attempts: 1` to restore the old behavior. The `.hash` request of `resource_snapshot.network`
still defaults to one attempt and 250 ms.
Connection and request timeouts allow 100–300000 ms. Request timeout includes the response body.
The whole-update deadline allows 1–3600 seconds and includes waiting for another update's lock,
version checks, all downloads and retry backoffs. A queued call that expires before acquiring the
lock does not overwrite the active update's status. Existing cancellation/publication rules remain:
there is no await between final version/credential comparison and switching CURRENT.

`attempts` is 1–8, including the first attempt. Only transport failures, HTTP 429 and HTTP 5xx
retry. Backoff doubles from `retry_delay_ms` (1–10000), capped at `max_retry_delay_ms`
(at least the initial delay and at most 30000). No jitter or Retry-After interpretation is added.
Each retry starts the file from byte zero, retaining existing size bounds. Authentication failures,
redirects, manifest/decryption/hash/JSON validation failures and changed version/CDN credentials
remain terminal. Failed updates preserve the installed snapshot. The policy never retries game
registration/login/account mutations; game RPCs retain their own request policy.

Proxy configuration uses explicit environment references. The URL must be an HTTP or HTTPS
origin without embedded credentials, path, query or fragment. The authorization variable holds
the full Proxy-Authorization value; it is optional and requires the URL reference. Bad/missing
values fail construction before network calls with a fixed, non-sensitive error.

Omission means direct connections. Ambient HTTP_PROXY/HTTPS_PROXY/ALL_PROXY/NO_PROXY and
OS proxy discovery are disabled; deployments previously relying on those variables must explicitly
reference the desired URL variable. A configured proxy has no automatic direct fallback. Standard
proxy and origin TLS verification and the no-redirect policy remain enabled. HTTPS origins use
CONNECT; HTTP forward requests expose their origin headers to the proxy. The production CDN
policy still requires approved HTTPS roots and, with `basic`, scoped Basic credentials, separate
from game session and API/internal bearer credentials. An HTTP 407 response is terminal; a rejected CONNECT
may appear as a transport failure and retry within the configured bound.

This configuration also applies to the one-shot `master-update` command and each region's own
background updater. It does not configure asset-updater downloads or S3 publication.

## Status of the Master workers

Three internal routes show what the Master workers of a region do. They only read; none starts a pass.

| Route | Worker |
| --- | --- |
| `GET /internal/v1/master-data/updater` | The updater or, with `mode: sync`, the synchronization from an owner |
| `GET /internal/v1/master-data/git` | [Git publication](MASTER_REGISTRY.md) |
| `GET /internal/v1/master-data/database` | [PostgreSQL publication](MASTER_DATABASE.md) |

`status` is one of:

| `status` | Meaning |
| --- | --- |
| `disabled`, `pending` | The region has no such worker, or it has not started yet. There are no other keys |
| `running` | A pass is at work |
| `ready` | The last pass succeeded, also when there was nothing new |
| `failed` | The last pass failed; the next one is the retry |
| `maintenance` | The game is under maintenance (updater only) |
| `stopped` | The service is ending (Git and PostgreSQL only) |

Beside the keys of its worker, every document of a worker that has started says:

| Key | Meaning |
| --- | --- |
| `last_checked_at` | When the last pass ended, whatever its result |
| `last_success_at` | When the last successful pass ended. A running or failed pass keeps it |
| `consecutive_failures` | Failed passes since then |
| `last_error` | `step`, `code` and time (`at`) of the last failure, or null. A success keeps it, so compare `at` with `last_success_at` |
| `maintenance_since` | The first pass that found the maintenance. It stays until the game announces a version again, also when a pass fails in between. Absent when there is none |
| `retry_at` | Not before this time is the announced version tried again, see [below](#versions-that-keep-failing). Absent when it is not held back |

All of it is kept in memory and starts again with the process. `step` is where a pass stopped, also at
its deadline: `lock` (waiting for the write lock of the directory), `version` (asking the game),
`manifest`, `download`, `decode` (decrypting and verifying the tables) or `publish`. Git and PostgreSQL
have only `publish`. `code` never contains a path, an address or a part of an answer. Git and PostgreSQL
show it as `error_code`, too; the codes of the updater and the synchronization are:

| `code` | Meaning |
| --- | --- |
| `target_unavailable` | The game could not be reached, refused the call or announced no usable version, or no credential fits the announced CDN |
| `request_failed` | The CDN could not be reached, or the owner gave no usable answer |
| `http_status` | The CDN refused; `error` has the HTTP status |
| `timeout` | The deadline of the whole pass is over |
| `source_changed` | The version, the CDN or the content of the owner changed during the pass |
| `invalid_format` | A manifest or a table is not what this release knows, such as an unknown field |
| `integrity` | Size or hash of a table are not those of the manifest, or the manifest of the owner is not one of this region, environment and platform |
| `decryption` | The table does not open with `key_hex_env` and `iv_hex_env` |
| `size_limit` | A file is larger than allowed |
| `writer_busy` | Another process writes to `master_directory` |
| `storage` | Reading or writing `master_directory` failed, for example because the disk is full |
| `not_found`, `invalid_key`, `configuration`, `internal` | Not expected in a running worker |

Maintenance is not a failure. The updater asks for the version in its interval as before, contacts no CDN,
keeps the installed snapshot and counts nothing. The log has one `master_update_maintenance_started` and
one `master_update_maintenance_ended`, however long it takes. A pass that fails before the game has
announced a version, for example because the game cannot be reached or another process writes, is a
failure and does not end the maintenance. `Master update failed` has the code as
`error_code`, the step as `stage` and an HTTP `status` of the CDN if there is one; `master_sync_failed`
has the first two.

## Versions that keep failing

A version whose files are missing or broken on the CDN is not loaded again in every interval. After the
second failure in a row its next attempt comes after twice `interval_seconds`, then after four times and
so on, up to 30 minutes. With an interval of 30 minutes or more nothing changes.

- The game is still asked in every interval. A new version, asset version, CDN root or password is tried
  at once.
- Only what the CDN has for the version counts: an HTTP status other than 429 and 5xx, and the codes
  `invalid_format`, `integrity`, `decryption` and `size_limit`. A CDN that cannot be reached, a deadline,
  a version that changed during the update, maintenance and failures of the local storage do not.
- A pass that holds the version back reports `failed` with `retry_at`. It leaves `consecutive_failures`
  and `last_error` as they are, and the log has a `master_update_held`. The failure before it has the wait
  as `cooldown_ms`.
- The one-shot command `master-update` never waits, and a restart forgets the failures.

A CDN that gets the files after the game announced their version can therefore be noticed up to 30
minutes later than before, if it takes longer than two intervals.
