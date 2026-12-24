# Requests to the game and the SDK

`jp.txt` and `global.txt` hold every request the service sends for one fixed list of calls: JP, and
EN for the Global family. They are the reference of `crates/sirius-game/src/tests/game_wire.rs`,
which runs the calls against local servers. The native and the dynamic codec share one transcript per
family. Accounts, device and versions are made up; nothing was recorded from the real services.

A block `==` names a call and lists its requests in the order in which they were sent: method, URI
and HTTP version, all headers sorted by name, and size and SHA-256 of the body. These values differ
between two runs and are replaced, but only while they have the expected form:

| Shown as | Replaced | Expected |
| --- | --- | --- |
| `<server>` | address in the URI or `host` | the local server that got the request |
| `<new UUID>` | `x-request-id` | version 4, not used by another request |
| `<remaining>m` | `grpc-timeout` | milliseconds, a quarter of the call's deadline up to all of it |
| `sirius-api-proxy/<version>` | version in `user-agent` | version of the tested crate; the name is literal |

The program gives its name and version to the client. `src/config/tests/game_settings.rs` checks that
they are `sirius-api-proxy` and the version of the package.

The body hash of an SDK form is taken with `timestamp=<now>` and `sign=<signature>` in place of the
two values that follow the clock, after checking that the time is current and the signature belongs
to the form.

A changed transcript is a change to what the game servers see, and a wrong header can cost a Global
account. Moving or rewriting code must not change one. For an intended change, run
`cargo test -p sirius-game game_wire`: the failure shows the first difference and the new transcript
between `--- transcript` and `--- end`. Review it, copy it here and describe it in the changelog.
