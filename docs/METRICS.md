# Metrics

`GET /metrics` answers with the metrics of the process in the text format of Prometheus. The route
exists only when the configuration has the section `metrics`; without it the path is not found, as in
1.3.7.

```yaml
metrics:
  token_env: SIRIUS_METRICS_TOKEN
```

The section belongs at the root of the file, beside `listen` and `access_log`, and all three services
have it: a single-region file, a multi-region file and the file of `registry-serve`. A process has one
address and one set of metrics for all its regions, so a region of a multi-region file must not have
the section. `token_env` names the environment variable with the token. It is required, and unknown
keys are refused.

## Access

A scrape needs exactly one header `Authorization: Bearer <token>`. Without it, with another token or
with two such headers the answer is status 401 with
`{"error":"authentication required","code":"unauthorized"}`, and nothing is collected.

The token is for the metrics alone:

- It has 1 to 4096 visible ASCII characters without spaces.
- It opens no other route, and neither the API token nor an internal or a peer token opens this one.
- It must differ from every other credential in the configuration: the tokens of the service, those
  that it sends to other services, those of the game, the CDN, Git, databases and caches, and the
  signing key for clients. Otherwise the service does not start.

Give the monitoring system this token and nothing else, and keep the route inside your own network. A
reverse proxy that publishes the API should not pass `/metrics` on. The answer contains the names of
regions and similar names from the configuration, and it tells how much a service is used.

```yaml
scrape_configs:
  - job_name: sirius
    scrape_interval: 30s
    authorization:
      type: Bearer
      credentials_file: /etc/prometheus/sirius-metrics-token
    static_configs:
      - targets: ["sirius.example.invalid:9999"]
```

The answer has the type `text/plain; version=0.0.4; charset=utf-8` and `Cache-Control: no-store`. It is
never [compressed](HTTP_COMPRESSION.md).

## Conventions

- Every name begins with `sirius_` and ends with its unit or with `_total` for a counter.
- A label has few possible values: the name of a region, a worker, a route template, or a value from a
  fixed list. Player IDs, account names, URLs, paths and tokens are never labels.
- A histogram has fixed buckets, so it can be added up over several instances.
- A metric whose name ends with `_info` always has the value 1. Its labels say what is the case now,
  such as a version. When that changes, the old series is no longer in the answer.
- Values that change without an event, such as an age, are read when they are scraped.
- Counters begin at 0 when the process starts. Those of rare events are in the answer from then on.
  Any other series appears with its first event, so `increase()` does not see that one.
- `result` is `ok` or tells what went wrong. An error of this service has the `code` of its JSON answer
  there, such as `upstream_timeout` or `account_unavailable`.

Nothing is collected without the section, and one-shot commands collect nothing.

## Metrics

| Name | Type | Labels | Meaning |
| --- | --- | --- | --- |
| `sirius_build_info` | Gauge | `service`, `version` | Always 1. `service` is `sirius-api-proxy` or `sirius-master-registry`, the same as in `/health` |

### Requests to the game

| Name | Type | Labels | Meaning |
| --- | --- | --- | --- |
| `sirius_game_requests_total` | Counter | `region`, `kind`, `result` | Requests that were sent to the game and have ended, each repetition on its own |
| `sirius_game_request_duration_seconds` | Histogram | `region`, `kind` | From the start of a request to its whole answer, or to its failure |
| `sirius_game_error_codes_total` | Counter | `region`, `kind`, `code` | Answers of the game with an application code |
| `sirius_upstream_path_state` | Gauge | `region`, `path` | 0: calls are sent. 1: the [path is open](REQUEST_POLICY.md#upstream-path-health) and they are refused. 2: the next call is a probe, or one is running |
| `sirius_upstream_path_transitions_total` | Counter | `region`, `path`, `transition` | Each opening of a path (`opened`), failed probe (`probe_failed`) and recovery (`recovered`) |

- `kind` is `version` (the versions of the game), `anonymous` (another read without an account),
  `authenticated` (a read with an account) or `player_login`.
- `result` is `cancelled` when the caller went away before the answer. Such a request has no duration.
  A player that was looked up and does not exist is `not_found`.
- `code` is `UNDER_MAINTENANCE`, `MASTER_VERSION_MISMATCH`, `CLIENT_UPDATE_REQUIRED`,
  `CONCURRENT_DEVICE`, or `AEGIS`, `BAN`, `TOKEN` or `PLAYER_NOT` for all codes that begin with it and
  `_`. Every other code of the game is `other`; the metric never contains its text.
- `path` is `game` or `sdk`. Only regions with Global accounts have the second one.

### Accounts and logins

| Name | Type | Labels | Meaning |
| --- | --- | --- | --- |
| `sirius_game_accounts` | Gauge | `region`, `state` | Accounts in each state. A region without accounts does not have it |
| `sirius_game_account_suspensions_total` | Counter | `region`, `state` | How often an account got into the state `cooling` or `disabled` |
| `sirius_sdk_logins_total` | Counter | `region`, `purpose`, `result` | `cache.login` requests to the SDK of a Global region |
| `sirius_sdk_login_duration_seconds` | Histogram | `region` | How long they took |

- `state` is `ready`, `login_needed` (the next call logs in first), `cooling` or `disabled`; see
  [ACCOUNTS.md](ACCOUNTS.md). No metric names an account. `GET /internal/v1/accounts` does.
- `purpose` is `call` or `keepalive`. The command `global-account verify` collects nothing, like every
  one-shot command.
- The `result` of an SDK login is `ok`, `cancelled` or a code as in the application log:
  `SDK_TRANSPORT`, `SDK_PROTOCOL`, `SDK_REFUSED`, `SDK_CAPTCHA`, `SDK_IDENTITY` or `SDK_CONFIG`.
- The PlayerLogin that follows is a request to the game with the `kind` `player_login`.

### Waiting

| Name | Type | Labels | Meaning |
| --- | --- | --- | --- |
| `sirius_game_lock_waiters` | Gauge | `region`, `lock` | Calls that wait now |
| `sirius_game_lock_wait_seconds` | Histogram | `region`, `lock` | How long a call waited, also when the lock was free or the call gave up |

| `lock` | What a call waits for |
| --- | --- |
| `admission` | One of the `upstream.max_inflight` places of the region |
| `cache_fill` | Another call that fetches the same public answer for the [response cache](RESPONSE_CACHE.md) |
| `account` | The other calls of the account, with `session_lock` |
| `anonymous_slot` | One of the `upstream.anonymous_max_inflight` places for calls without an account |
| `sdk_login` | Another `cache.login` of the same identity, also of another region or process |

### Response cache

A region with `response_cache` has these. `route` is the name of the route in `route_ttl_ms`.

| Name | Type | Labels | Meaning |
| --- | --- | --- | --- |
| `sirius_cache_lookups_total` | Counter | `region`, `route`, `result` | Lookups by what they found |
| `sirius_cache_writes_total` | Counter | `region`, `route`, `result` | Answers of the game: `stored`, `too_large` (above `max_entry_bytes`) or `error` |

The `result` of a lookup is `hit`, `stale` (answered with an old entry and refreshed), `miss`, `filled`
(a miss at first, but another call had fetched the answer in the meantime) or `error`. An `error` is a
Redis server that refused the command or did not answer in time. The call then goes on as after a miss.
A lookup that its call gives up because its time is short is not counted.

### Nodes

A region with [node routing](NODE_ROUTING.md) has these. `node` is a name from the configuration, or
`local`.

| Name | Type | Labels | Meaning |
| --- | --- | --- | --- |
| `sirius_node_requests_total` | Counter | `region`, `node`, `result` | Queries that a node was asked |
| `sirius_node_request_duration_seconds` | Histogram | `region`, `node` | How long the node took |
| `sirius_node_failovers_total` | Counter | `region`, `node` | Queries that went on to another node after this one had failed |
| `sirius_node_state` | Gauge | `region`, `node` | 0: queries go to the node. 1: it cools down. 2: the next query is a probe, or one is running |
| `sirius_node_transitions_total` | Counter | `region`, `node`, `transition` | Each cooldown (`cooldown_started`), failed probe (`probe_failed`) and recovery (`recovered`) |

### Callers of this service

| Name | Type | Labels | Meaning |
| --- | --- | --- | --- |
| `sirius_bearer_checks_total` | Counter | `route`, `result` | Checks of a bearer token: `ok` or `unauthorized`. `route` is the template of the route |
| `sirius_client_token_checks_total` | Counter | `region`, `result` | Checks of an `X-Sirius-Token`: `ok`, `unauthorized`, `forbidden` (no grant for the region) or `auth_unavailable` (the user database does not answer) |

A request with both kinds of tokens, with several `X-Sirius-Token` or one that is no text, or with a
client token in a region without `client_auth` is refused without a check and is in neither of the two.
The access log has it.

### Buckets

The histograms above have the upper bounds 0.001, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1, 2.5, 5, 10 and
30 seconds.

## Alerts

These are a start. The thresholds depend on how much a region is used.

| Condition | Meaning |
| --- | --- |
| `max_over_time(sirius_upstream_path_state[5m]) > 0` | The game or its SDK does not answer |
| `sirius_game_accounts{state="disabled"} > 0` | An operator has to look at an account |
| `sirius_game_accounts{state="ready"} + ignoring(state) sirius_game_accounts{state="login_needed"} == 0` | A region has no account left |
| `sum by (region) (rate(sirius_cache_lookups_total{result="error"}[5m])) > 0` | Redis does not work, so every call goes to the game |
| `sirius_node_state > 0` | A node cools down |
| `sirius_game_lock_waiters > 10` | Calls queue up |

## Going back to an older version

Up to 1.3.7 a configuration with the section `metrics` is refused. Remove it before you start such a
version again.
