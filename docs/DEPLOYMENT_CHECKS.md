# Deployment checks

Use a release archive or Docker image built from the intended commit. Do not copy only the
API executable: `protocol/` is required at runtime. Start with an existing account only when
account-dependent queries are needed; registration is not part of this service.

1. Copy `sirius-api-config.example.yaml` to `sirius-api-config.yaml`. Supply distinct
   `SIRIUS_API_TOKEN` and `SIRIUS_INTERNAL_TOKEN` secrets. Use an absolute protocol path
   when running outside the archive root. `SIRIUS_CONFIG_PATH` selects another config.
2. For Docker, set listen to `0.0.0.0:9999`, mount configuration read-only and persist the
   writable Master directory if used. Place external HTTP access behind your reverse proxy.
3. Start with Master background updates disabled. Check `/health`, then authenticate to
   `/internal/v1/protocol` and confirm the intended label/fingerprint and native codec.
   Check that public tokens cannot call internal routes and unauthenticated API calls fail.
4. Provide `SIRIUS_PLAYER_ID` and `SIRIUS_PLAYER_CREDENTIAL` together, enable their config
   references and verify `/internal/v1/account` before using account-dependent queries.
5. Enable Master service with `master_directory`. An offline import requires encrypted
   manifest/table files plus `SIRIUS_MASTER_KEY_HEX` and `SIRIUS_MASTER_IV_HEX`.
   Remote updates also require the configured CDN username/password. Run `master-update`
   once, check the table index and sample tables, then enable the periodic updater if desired.
6. Check `/api/v1/system` for actual availability, not merely HTTP 200. An internal resource
   snapshot must exist and have `stale: false` before the asset updater can use it.
7. Configure [`region_health`](HEALTH.md) and let a monitoring system look for `"status":"ok"` in
   `/health/regions`. `/health` stays good while a game update stops the whole service, and nobody
   is told about it. Check that the alert reaches somebody.
8. The internal routes must not be reachable from outside. Block `/internal/`, `/metrics` and an internal
   `/health/regions` in the reverse proxy, or move them to an
   [address of their own](LISTENER_TLS.md#a-second-listener-for-the-internal-routes) that is not
   published. An asset updater with `refresh_token_env` needs a second root address before it can use
   that one, as described there.

Master updates verify the manifest, every table and the final version before publication.
Failures preserve the previous CURRENT; unchanged validated versions are not redownloaded
(their tables are checked against the snapshot index, or parsed again for legacy snapshots).
CDN requests have 10-second connection and 60-second total timeouts. Each update has a
600-second deadline. Background intervals range from 60 to 86400 seconds and do not overlap.
`/internal/v1/master-data/updater` describes the last check, not continuous upstream health.

Record only versions, timestamps, route names, status codes and sanitized failures. Keep tokens,
credentials, private player responses, game files and downloaded data outside the repository
and image build context. Credential rotation requires updating secrets and restarting.

The current JP baseline covers identity, public/non-friend profiles, announcements, song
rankings, Master updates and codec switching. Established-friendship, event and challenge
business responses still need valid live data; do not invent IDs to claim those checks passed.

All snapshot files and the CURRENT pointer are flushed before publication. Unix additionally
flushes parent directory handles; Windows retains atomic publication without a POSIX directory-fsync step.

## Upgrade and rollback

A new release starts with the configuration, the directories, the databases and the Redis of the one
before. `CHANGELOG.md` says what to look at first, what behaves differently and which settings are new.

1. Read "Before the upgrade" and "Upgrade order" in the section of the new version. Keep the archive or
   the image of the old one.
2. Stop the old process before the new one starts, because a state directory belongs to one process.
   Services that work together can change one after the other in any order, unless the changelog names
   one.
3. Look at the warnings after the start, at `/internal/v1/protocol`, at the status of the
   [Master workers](MASTER_NETWORK.md#status-of-the-master-workers) and of the
   [asset dispatcher](ASSET_DISPATCH.md#worker-status), and run one query with an account.
4. Use new settings only when the release stays.

**Before you go back, remove every setting that the old release does not know.** Releases refuse a file
with an unknown key and do not start. After 1.3.7 these are new:

| Remove | From | And change back |
| --- | --- | --- |
| `metrics` | The root of the file, also of a registry | |
| `region_health` | The root of the file, also of a registry | |
| `internal_token_envs` | Every region; `owner` of a registry | First, the services with such a token get the internal one again. It works all the time |
| `internal_listen` | The root of the file, also of a registry | After the restart, everybody in [this table](LISTENER_TLS.md#changing-a-running-deployment) uses the address of `listen` again. Until the restart it answers 404 for them |

1.3.7 names the key in its error, but `registry-serve` only says `invalid standalone registry
configuration`. When none of them is in the file there is nothing to do: neither the configuration nor
the stored state has to be changed for 1.3.7. This was rehearsed with a build of 1.3.7 before the release
([RELEASING.md](RELEASING.md#upgrade-rehearsal)).

## Internal tokens for one route

The token of `internal_token_env` opens every internal route of its region, also those with the identity
and the data of the game accounts. Two of the routes are there for another service, which needs nothing
else. Each of the two can have a token of its own:

```yaml
internal_token_env: SIRIUS_INTERNAL_TOKEN # still required, and still opens every internal route
internal_token_envs:
  resource_read: SIRIUS_RESOURCE_READ_TOKEN
  master_notify: SIRIUS_MASTER_NOTIFY_TOKEN
```

| Key | The only route that it opens, below `/internal/v1` or `/internal/v1/{region}` | For whom |
| --- | --- | --- |
| `resource_read` | `GET /resources/snapshot` | An asset updater, as its `internal_token_env` |
| `master_notify` | `POST /master-data/sync` | An owner of Master data, as the `token_env` of a target of `master_notify` or of `notify` |

The section stands beside `internal_token_env`: in every region of a multi-region file, and in the
`owner` of a [registry](REGISTRY_SERVICE.md#optional-owner-pull-and-publication), which only has
`master_notify`. Both keys are optional. Without them nothing changes.

- Each holds 1 to 4096 visible ASCII characters without spaces, and must differ from every other
  credential in the configuration, also from the other one of the two. Otherwise the service does not
  start.
- Regions may share a token for the same purpose, as they may share the internal token. It then opens
  the route of each of them. Use one per region unless the same service calls all of them.
- At the start the log has a line with the `event` `internal_token_narrow` and the `setting` for each of
  them, without the token.

Change a running deployment in this order. Neither the updater nor the owner needs a new version:

1. Add the key and its variable to the service with the route and restart it. The internal token still
   works for everybody.
2. Give the updater, or the owner, the new token in place of the internal one and restart it. Check that
   its next pass succeeds.
3. When no other service has the internal token any more, replace it, so that the copies that were
   handed out are worth nothing.
