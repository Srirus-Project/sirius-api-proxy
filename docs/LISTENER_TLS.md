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
reverse proxy. Enabling it makes that listener HTTPS only; it does not open a second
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

1. The port is closed at once. Connections without a request end, unfinished TLS handshakes as well.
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
request draining. Negative tests reject malformed/mismatched/oversized keys, missing
files and unsafe Unix permissions. The limits above are tested with their real values on a simulated
clock, and `scripts/smoke-container.py` stops the image with `docker stop`. Synthetic fixture keys are
public test data only.
