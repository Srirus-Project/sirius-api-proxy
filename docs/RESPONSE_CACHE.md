# Response cache

Caching is opt-in per region and disabled by default. Only public announcement
list/detail and event/song/challenge ranking responses are eligible. Profile queries,
decks, identity, private player data, server discovery and Version always execute
normally, although identical concurrent Version, server-list and announcement calls still
share one RPC ([shared in-flight reads](REQUEST_POLICY.md#shared-in-flight-reads)).
Service-account `myRank`/`myScore` fields are removed before ranking values
enter storage. Errors and maintenance responses are never inserted.

```yaml
response_cache:
  backend: memory
  ttl_ms: 1000
  stale_while_revalidate_ms: 0 # opt in with a bounded nonzero window
  route_ttl_ms:
    announcements: 30000
    announcement: 30000
    event_rankings: 500
    song_rankings: 1000
    challenge_rankings: 1000
  max_entries: 1024
  max_bytes: 33554432
  max_entry_bytes: 1048576
```

Memory storage enforces both entry count and serialized-byte budgets; oversized
entries are skipped and stored entries can be evicted. Eviction order is
lexicographic by digest, not LRU. Freshness and hard retention expiry are checked before serving.
By default expired responses are not returned; a configured stale window permits bounded stale
responses as described below. Failed responses are never stored.

```yaml
response_cache:
  backend: redis
  url_env: SIRIUS_JP_CACHE_REDIS_URL
  namespace: sirius_public
  ttl_ms: 1000
  stale_while_revalidate_ms: 0 # opt in with a bounded nonzero window
  max_entry_bytes: 1048576
  operation_timeout_ms: 100
```

The environment variable holds a `redis://` or verified-TLS `rediss://` connection
URL, including credentials/database when needed. Never commit its actual value.
Namespaces accept letters, digits, underscores and hyphens. Redis URLs with query
or fragment are rejected. Startup validates configuration without requiring Redis
to be online. Calls treat a Redis error as a miss or skip the write; no raw Redis
error/URL is sent to API clients or logged. The [metrics](METRICS.md#response-cache) count
errors apart from misses. The application log names an outage once, with the first command that
fails (`event` `response_cache_unavailable`, `error_code` `redis_unavailable`, a warning), and once
more when commands work again after 30 seconds without a failure (`response_cache_recovered`). Cache operations consume the logical request's
remaining deadline in addition to their own short operation timeout. Each lookup/write
is further capped at one quarter of the remaining request budget so an unavailable
cache cannot consume the entire budget before the game call. Account health is based
on the game response, independently of cache insertion.

Redis entries use a server TTL plus an embedded expiry timestamp. Reads request at
most `max_entry_bytes + 1` bytes and reject oversized/invalid content, including
externally written entries. Global Redis capacity/eviction is configured by its
operator; unlike the memory backend, this block does not impose a database-wide
entry count. Cache storage should have access controls appropriate to public game
query results. Do not point it at an unrelated application's Redis namespace.

## Identity and invalidation

Keys are SHA-256 digests covering cache schema, region, environment, platform,
upstream origin, client version, protocol fingerprint/generation, observed Master
version, route, request JSON and account identity/credential digest/generation.
No raw game credential is part of a Redis key or cached value. Two accounts with
the same public query do not share entries; only the
[quarantine fallback](#hits-before-admission) reads (never writes) another pool account's entry.
Different regions/protocols/upstreams cannot collide through a common URL or namespace.

Account/protocol reload changes generations before subsequent calls can access
entries. Changed credentials and protocol fingerprints also change keys across
process restarts. Entries from previous scopes expire naturally without flushing
an operator's shared database. A cache hit does not count as an upstream health
success and cannot re-enable a quarantined account. Known maintenance bypasses hits. Hits
are served while the region's [upstream path is open](REQUEST_POLICY.md#upstream-path-health):
lookups come before path admission, and since 1.3.0 also before regional admission (below).

## Hits before admission

Since 1.3.0 the lookup runs before regional admission (`upstream.max_inflight`), the protocol
reload barrier, [shared in-flight reads](REQUEST_POLICY.md#shared-in-flight-reads) and account
leasing. A fresh entry, or a stale one inside the window, answers from there: the request takes
no admission permit and never waits for one, is not counted in an account's `active_calls` and
reports nothing to account or path health. The key is the one the call would use once admitted;
an authenticated ranking uses the account that selection would lease at that moment, without
leasing it. A miss continues through admission as before, where the same key is not read again
(the fill-lock recheck still catches a concurrent fill); if selection then picks a different
account, that account's key is read normally.

The early lookup is skipped, and the request is answered after admission exactly as before,
for named-account calls and background refreshes, during known maintenance, when the call must
first bootstrap the Master version or the game has reported the header in use as stale, and for
a peer query whose schema hash differs from the executor's (it still gets `identity_mismatch`).
An age-only version refresh does not skip it: callers that do not wait for that refresh use the
current key too. The lookup uses at most a quarter of the remaining deadline; one that does not
finish in time is repeated after admission.

When every account is cooling down or disabled and `stale_while_revalidate_ms` is above 0, the
lookup reads the same public query under each pool account's scope, in rotation order, and
answers with the first entry still retained, fresh or stale. This fallback never schedules a
refresh and never re-enables an account. On Redis it uses pipelines of at most four bounded
GETRANGE reads (never MGET, which has no per-value bound), each within `operation_timeout_ms`,
and the whole probe stays within a quarter of the remaining deadline. With a window of 0, or once
every entry is hard-expired, the region answers 503 `account_unavailable` (peers
`unavailable_before_dispatch`) as in 1.2.x.

Lookups before admission are bounded by these budgets rather than by `max_inflight`. The memory
backend parses an entry outside its lock, so concurrent hits do not serialize on it.

TTL accepts 1..300000 ms. Memory accepts 1..100000 entries, a 1 KiB..1 GiB total
budget and a 256-byte..8 MiB entry cap no larger than the total. Redis entry caps
have the same bounds and operation timeout accepts 1..2000 ms. Unknown options fail
startup. HTTP caching headers/browser caches are separate from this server cache.

## Per-route policy and concurrent fills

Both backends accept the optional `route_ttl_ms` map shown above. These five names
are the entire allowlist; private/profile/deck routes cannot be added through config.
Each override accepts 0..300000 ms; 0 bypasses both lookup and insertion for that
route. Omitted routes inherit the backend's `ttl_ms`. Effective TTL is part of the
cache key, so processes with different policies cannot reuse a longer-lived entry
from a common Redis namespace. The selected TTL controls freshness; Redis PX expiry includes the optional stale window.
Both freshness TTL and stale window are part of the digest. Restart to change configuration.

Concurrent misses for a key are coalesced within a region/process. The winner fills
the cache; waiters check it again before executing. Waiting remains inside each
request's original deadline. Failed fills do not populate the cache, and cancelling
a winner releases its lock so another request can proceed. A fixed set of 64 lock
stripes bounds coordination memory; digest collisions can serialize unrelated fills.
Fresh hits do not wait for a fill lock or for admission. This is not a distributed Redis lease.

Anonymous routes (announcement list/detail) are also coalesced before the cache is consulted,
independently of it, so identical concurrent requests share one RPC even with `backend:
disabled` or a route TTL of 0; rankings do so only with `upstream.coalesce_public_reads`
(see [shared in-flight reads](REQUEST_POLICY.md#shared-in-flight-reads)). The fill lock still
coordinates background stale-while-revalidate refreshes, which never join a shared execution,
with concurrent misses.

## Stale-while-revalidate

Both backends accept `stale_while_revalidate_ms`, default 0 (disabled), range 0..300000.
Between freshness expiry and TTL plus this window, return the cached public response immediately,
before admission, and attempt one background refresh per key/process. Hard-expired entries are misses and wait for
normal request processing. Route TTL 0 still bypasses caching entirely. Changing the window changes
cache identity. Old records without a retention timestamp retain their original freshness expiry.

Refresh reservations and cache-fill coordination use separate bounded sets of 64 striped locks.
A background task acquires normal request admission before waiting for a fill lock, preventing a
queued refresh from blocking admitted cache misses. Stripe collisions can suppress unrelated
refresh attempts until a later request. Multiple processes do not share a refresh lease, even on
Redis. Cache hits do not wait for the account session lock; actual upstream refreshes still obey
session serialization, global request admission, request deadlines, retry and account-health rules.

The refresh pins the originating account by name and rechecks its complete cache scope after
admission and session-lock acquisition. Changed credentials, protocol or Master generations or
maintenance invalidate the scheduled work instead of refreshing another scope. Ranking-relative
fields are stripped on stale reads as well as writes. No private/profile/deck caching is enabled.
Successful refresh replaces the entry with a new TTL/window; failures leave its original hard
expiry unchanged. Later stale requests may try again under normal account-health limits. A server
outage can therefore be masked only within the explicitly configured window; the same window
bounds how long retained entries answer while every account is quarantined
([hits before admission](#hits-before-admission)). Background work is
bounded by the normal request deadline and is disposable on process shutdown; it is not a durable
job. Cache responses keep the existing JSON contract and do not add a freshness metadata field.
