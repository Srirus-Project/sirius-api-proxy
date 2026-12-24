# Health of the regions

`GET /health` says that the process lives. It does not say that the service can do its work: when the
game asks for a new client version, the process is fine and every call fails. `GET /health/regions`
tells that. The route exists only when the configuration has the section `region_health`; without it the
path is not found, as in 1.3.7.

```yaml
region_health:
  access: public # or internal
```

The section belongs at the root of the file, beside `listen` and `metrics`. A single-region file, a
multi-region file and the file of `registry-serve` have it. A process has one answer for all its regions,
so a region of a multi-region file must not have the section. A service that only publishes Master data
is started from a single-region file and has it as well.

| `access` | Who may ask |
| --- | --- |
| `public` | Everybody, as with `/health` |
| `internal` | Whoever has the internal token of one of the regions, or that of the `owner` of a registry. Everybody else gets status 401 with `{"error":"authentication required","code":"unauthorized"}`. A registry without an `owner` has no such token and is refused at the start |

With [`internal_listen`](LISTENER_TLS.md#a-second-listener-for-the-internal-routes) a `public` route is at both
addresses and an `internal` one only at the second.

There is no default, because the answer tells when a region was last in use and what it struggles with.
It consists of numbers, times and the words below. It never contains the name of an account, a player, an
address, a version or a token.

**The route alone alerts nobody.** Somebody has to [ask it regularly](#monitoring) and to pass a bad
answer on.

## The answer

The status is always 200, also for a region that is degraded, and the answer has `Cache-Control: no-store`.
Nothing is sent to the game or to another service for it.

```json
{
  "status": "degraded",
  "regions": {
    "hk": {
      "state": "not_observed",
      "reasons": [],
      "maintenance": false,
      "last_success_at": null,
      "workers": {}
    },
    "jp": {
      "state": "degraded",
      "reasons": ["client_update_required", "master_update_failing"],
      "maintenance": false,
      "last_success_at": "2026-12-09T03:12:45Z",
      "workers": {
        "master_update": {
          "consecutive_failures": 4,
          "last_success_at": "2026-12-09T02:58:10Z"
        }
      }
    }
  }
}
```

`status` is `degraded` when one of the regions is, otherwise `ok`.

| `state` of a region | Meaning |
| --- | --- |
| `ok` | Something was tried since the start, and none of the `reasons` holds. Whether it worked is in `last_success_at`: right after a restart the first failures do not degrade a region yet |
| `degraded` | At least one of the `reasons` holds |
| `not_observed` | Nobody has asked the game for anything since the start, and no worker has ended a pass. That is no fault: a region without traffic stays so |

| Reason | It holds |
| --- | --- |
| `client_update_required` | From the answer of the game that the configured client version is too old, until it answers a call without an error |
| `no_available_account` | While the region has accounts and all of them are cooling or disabled ([accounts](ACCOUNTS.md)) |
| `game_path_open`, `sdk_path_open` | While the [path to the game or to the SDK is open](REQUEST_POLICY.md#upstream-path-health), until a call gets through again |
| `cdn_credential_unapproved` | While the game names another credential for its CDN, or another CDN, than the configured one. Only for a region that has a credential, which means that a variable of `cdn_credential_env` is set, and not before an answer has named one of the two |
| `master_update_failing`, `master_sync_failing` | After three failed passes in a row of `master_update` or `master_sync`, or of the synchronization of a registry, until one succeeds |
| `master_publication_failing` | The same for `master_git`, for `master_database` and for the publication of a registry |
| `asset_dispatch_failing` | After three failed cycles in a row of the [asset dispatcher](ASSET_DISPATCH.md), while a delivery has failed for good, or when the worker has stopped on an error |

- `maintenance` is true while the game answers that it is under maintenance. This is announced and ends
  by itself, so it is shown and is no reason to be degraded.
- `last_success_at` of a region is the last call to the game with an answer that could be used, in a
  registry the last publication. Failures and answers during a maintenance do not change it. It is null
  after a restart until the next success.
- `workers` has the configured workers of the region: `master_update`, `master_sync`, `master_git`,
  `master_database`, `asset_dispatch` and, in a registry with an `owner`, `master_sync` and
  `master_publication`. `consecutive_failures` counts since the last success, and `last_success_at` is
  the end of that pass. One that finds nothing new is a success. This time, too, is null after a restart
  until a pass succeeds, also when a snapshot is installed. Since when it has been there is in the metric
  `sirius_master_last_success_timestamp_seconds` then ([METRICS.md](METRICS.md#master-data)).
- A registry without an `owner` serves what others put there. Its region is always `not_observed`.
- After an update of the game its answers can be such that the protocol bundle cannot read them. The game
  and the path to it work then, so none of the reasons about them holds. `last_success_at` of the region
  stays where it was while the calls fail, `master_update` fails where it is configured, and
  `sirius_game_requests_total` counts the calls with the `result` `upstream_protocol`.

What exactly is wrong is in the routes with the internal token and in the application log: accounts and
paths in `/internal/v1/accounts`, the Master workers in `/internal/v1/master-data/updater`
([status](MASTER_NETWORK.md#status-of-the-master-workers)), the deliveries in
`/internal/v1/asset-dispatch/status`. The [metrics](METRICS.md) have the same facts over time.

## Monitoring

Use a monitor that looks for a text in the answer. `"status":"ok"` is in it exactly once when nothing is
degraded, and not at all otherwise: the regions have a `state`, not a `status`. So an alert for a missing
text also fires when the service does not answer, or answers without the section `region_health`.

With a script:

```sh
curl --silent --max-time 10 https://sirius.example.invalid/health/regions |
  grep --quiet --fixed-strings '"status":"ok"' || echo "a region is degraded or the service is down"
```

With Uptime Kuma use a monitor of the type "HTTP(s) - Keyword" and the keyword `"status":"ok"`. With the
blackbox exporter of Prometheus use a module such as this one:

```yaml
modules:
  sirius_regions:
    prober: http
    http:
      fail_if_body_not_matches_regexp: ['"status":"ok"']
```

With `access: internal` add the header `Authorization: Bearer <internal token>`. An internal token opens
all internal routes, so give it only to a monitor inside your own network, or choose `public`.

1.3.7 refuses a file with the section `region_health`; remove it before you
[go back](DEPLOYMENT_CHECKS.md#upgrade-and-rollback).

Do not use this route as the health check of a container, of a service manager or of a load balancer.
A restart helps against none of the reasons, and one degraded region would take the others away.
`/health` is for that: it is unchanged, and it does not know any region.
