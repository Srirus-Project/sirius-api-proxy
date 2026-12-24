# HTTPS listener

The service accepts an optional top-level `tls` block alongside `listen`:

```yaml
listen: 127.0.0.1:8443
tls:
  certificate_file: /etc/sirius/tls/fullchain.pem
  private_key_file: /etc/sirius/tls/key.pem
  handshake_timeout_ms: 10000
```

Omitting `tls` retains the plain HTTP listener, suitable behind a separately managed
reverse proxy. Enabling it makes that listener HTTPS only, and the
[second one](#a-second-listener-for-the-internal-routes) if there is one; it does not open another
HTTP port or redirect plaintext traffic. HTTP/1.1 and HTTP/2 are negotiated through
ALPN. The plain listener speaks HTTP/2 as well, to a client that starts with it
(prior knowledge); there is no `Upgrade` from HTTP/1.1. Existing API/job bearer authentication still applies; TLS does not grant access.

The API accepts this block in its single-region configuration or at the root of a
multi-region deployment. Nested regional `tls` settings are rejected because regions
share one listener. The updater accepts it in the job-service configuration passed
to `serve`, not in download or offline-export configurations.

Certificate chains and an unencrypted private key must be PEM. Files must be regular
files, each no larger than 128 KiB. Symlinks used by certificate renewal tools are
resolved when reading; the opened target is checked. On Unix, a private key must not
be writable by its group or accessible by others; 0600 and service-group 0640 are
accepted. Keep deployment keys outside the repository and release archives. On Windows,
use service-account ACLs; Unix mode-bit checks do not apply.

The loader verifies parsing and the certificate/key match before the listener is
bound or background jobs start. Errors do not include PEM contents or file paths.
The operator must supply a chain valid for clients' hostnames and trust stores;
loading is not a CA issuance or expiration audit. TLS uses Rustls's supported TLS 1.2
and 1.3 defaults. `handshake_timeout_ms` permits 100–60,000 ms, default 10,000.
A stalled handshake is closed without creating an HTTP request.

Certificates are loaded once. Restart after renewal; replacing files does not silently
change existing service state. There is no mutual TLS or custom cipher configuration in
this implementation.

## A second listener for the internal routes

Without further settings one address answers everything, and a reverse proxy has to keep the internal
routes away from the public. The optional `internal_listen` gives them an address of their own:

```yaml
listen: 0.0.0.0:9999
internal_listen: 127.0.0.1:9998
```

It belongs at the root of the file, beside `listen`: in a single-region file, in a multi-region file and
in the file of `registry-serve`.

| Routes | At `listen` | At `internal_listen` |
| --- | --- | --- |
| `/health`, and [`/health/regions`](HEALTH.md) with `access: public` | yes | yes |
| `/api/v1/...` | yes | no |
| `/internal/v1/...`: operators, accounts, the resource snapshot, update hints, [asset dispatch](ASSET_DISPATCH.md) | no | yes |
| [Peer queries](PEER_QUERIES.md), which are below `/internal/v1`, too | no | yes |
| [`/metrics`](METRICS.md), and `/health/regions` with `access: internal` | no | yes |

An address without a route answers status 404 as for any unknown path, whatever token a request has. The
tokens are the same as before: a second address replaces none of them.

- Both addresses are taken before a worker starts. When one of them is not free, the service ends with
  an error that names it.
- They must differ. The same address and port twice is refused, and so is `0.0.0.0` or `[::]` beside
  another address with the same port, because it has every address of the machine.
- The service does not judge whether the address is a private one: in a container `0.0.0.0` is right, and
  what counts is which ports the container publishes. Do not publish this one.
- `tls` is for both listeners, with the same certificate. The names by which internal callers know the
  service must be in it.
- Both write to the same [access log](ACCESS_LOG.md), and both close at the same time when the service
  [stops](#stopping).

### Changing a running deployment

After the restart nobody finds an internal route at the old address, so every caller has to change with
the service:

| Caller | What to change |
| --- | --- |
| Other nodes with this one in [`node_routing`](NODE_ROUTING.md) | `origin` of the target. Until then they get status 404, count the node as failed and ask the next one |
| Owners that announce Master data here | `origin` of the target in `master_notify`, or in `notify` of a registry. Until then the hints fail and are repeated, and the consumer still asks in its own interval |
| Prometheus and other monitors of `/metrics` and an internal `/health/regions` | Their target |
| Scripts of operators | The address for `/internal/v1` |
| The asset updater | See below |

Consumers of Master data (`master_sync`, and `owner.source` of a registry) and API clients use only public
routes and change nothing.

**An asset updater with `refresh_token_env` cannot use the second address yet.** It has one address for
this service, `game_api_root`. There it reads the snapshot from an internal route and, with
`refresh_token_env`, asks the public route `/api/v1/system` to renew the version. No single address of the
service has both routes any more. The updater first needs a setting for a second root address; until a
release has it, do one of these:

- leave `internal_listen` out;
- let the updater reach both listeners under one address through a reverse proxy inside your network,
  which passes `/internal/v1/` to `internal_listen` and the rest to `listen`;
- remove `refresh_token_env` and point `game_api_root` to `internal_listen`, if other calls keep the
  version of the region fresh.

An updater without `refresh_token_env` only uses the internal route. Point its `game_api_root` to
`internal_listen`.

The order:

1. Let the callers reach the new port: firewall, container network, certificate.
2. Introduce [tokens for one route](DEPLOYMENT_CHECKS.md#internal-tokens-for-one-route) before or after
   this step, not in the same one, so that a failure has one possible reason.
3. Set `internal_listen` and restart the service.
4. Change the callers above and restart them, the nodes of a region one after the other. A reverse proxy
   that passes `/internal/v1/` of the old address on avoids the gap.
5. Check that `/internal/v1/protocol` at the old address answers 404 with the internal token, and 200 at
   the new one. Then remove the rule for `/internal` from the public reverse proxy, if there was one.

To go back, remove the key, restart and point the callers to `listen` again, in this order: until the
restart `listen` answers 404 for them. 1.3.7 does not know the key and refuses a file that has it.

## When a connection ends

These rules hold for the API and for `registry-serve`, with and without `tls`. The values are
constants, not configuration: they only concern connections that nobody uses.

| Client | What happens |
| --- | --- |
| Does not finish the TLS handshake | Closed after `tls.handshake_timeout_ms` |
| Sends nothing, or only a part of the headers of a request | Closed 180 seconds after the connection or, on a connection that is used again, after the end of the answer before. This includes an HTTP/2 client that does not begin after the TLS handshake |
| HTTP/2, silent for 60 seconds | Gets a PING. Closed when it does not answer within 120 seconds. A client that answers may stay idle without a limit |
| Has vanished without closing | TCP keepalive: probed after 60 idle seconds, dropped after 6 unanswered probes, 10 seconds apart |

Keep the idle time of a reverse proxy or a client pool below 180 seconds, so that it closes a
connection before the service does. The usual 60 to 120 seconds are fine.

There is no limit for a whole request, for the work of a route or for sending an answer. Large
downloads take as long as they need, and a client that stops reading in the middle of one keeps its
connection until it goes on or leaves. If its machine is gone, the operating system finds out when it
gives up sending again, by default after about 15 minutes on Linux. An HTTP/2 client that does not
answer PING either loses its request after the limits above, so that the work for it ends, although
the connection can only be closed once it reads again or leaves.

When the operating system hands out no connection, usually because the process has no file descriptor
left, the service tries again every second. The application log has one error when this begins
(`event=listener_accept_failed`, `error_code=too_many_open_files` or `accept_failed`) and
`event=listener_accept_recovered` when it is over.

## Stopping

SIGTERM, which `docker stop` and service managers send, and SIGINT stop the service:

1. The port is closed at once, and the [internal one](#a-second-listener-for-the-internal-routes) with
   it. Connections without a request end, unfinished TLS handshakes as well.
2. The Master workers and the asset dispatcher are told to stop at the same time.
3. Requests that have begun are answered, without a limit. A client that has sent half of its headers
   or does not answer PING delays the end until the limit in the table above. One that does not read
   its answer delays it until it reads or leaves, or until somebody kills the process: `docker stop`
   does so after 10 seconds, `docker stop --time` changes that.
4. The program ends with status 0.

The signals are handled from the beginning of the start. One that arrives before the service listens
ends it with status 0 as soon as the start would be complete: no port is taken and no worker runs. If a
handler cannot be installed, the log has `error_code=signal_handler_unavailable` and the service runs
on; that is no request to stop.

The commands of the program, such as `master-sync`, do not handle the signals. Outside a container a
signal ends them at once. In a container a command is process 1, for which the kernel ignores a signal
that nobody handles: `docker stop` kills it after its waiting time, unless the container runs with
`--init`, where SIGTERM ends the command at once.

The updater retains its job cancellation/drain and durable queue behavior.

## Tests

Local tests exercise verified HTTPS with a test-only trust store, HTTP/2 with and without TLS, bearer
checks, peer-address extraction, plain-HTTP rejection on a TLS port, handshake timeout and active
request draining, also with two listeners. Negative tests reject malformed/mismatched/oversized keys, missing
files and unsafe Unix permissions. The limits above are tested with their real values on a simulated
clock, and `scripts/smoke-container.py` stops the image with `docker stop`. Synthetic fixture keys are
public test data only.
