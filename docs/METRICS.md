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
- Counters begin at 0 when the process starts.

Nothing is collected without the section, and one-shot commands collect nothing.

## Metrics

| Name | Type | Labels | Meaning |
| --- | --- | --- | --- |
| `sirius_build_info` | Gauge | `service`, `version` | Always 1. `service` is `sirius-api-proxy` or `sirius-master-registry`, the same as in `/health` |

## Going back to an older version

Up to 1.3.7 a configuration with the section `metrics` is refused. Remove it before you start such a
version again.
