# Sources and attribution

This project is derived from [Team-Haruki/Haruki-Sekai-API](https://github.com/Team-Haruki/Haruki-Sekai-API).
The service structure and engineering practices were adapted for BanG Dream! Our Notes;
unrelated Sekai business logic and upstream Git history are not distributed.
The Haruki MIT copyright and permission notice remain in [LICENSE](../LICENSE).

Game binaries, downloaded resources, real keys, account credentials and private research
are excluded from this repository and its release archives. Synthetic fixtures document
their origin. This project is not affiliated with or endorsed by the game's publishers.

The standard Protobuf descriptor dependency retains Google's BSD notice in
[LICENSE-protobuf](../LICENSE-protobuf), sourced from the upstream protobuf project.

The program in the container image allocates with [mimalloc](https://github.com/microsoft/mimalloc) through its
[Rust wrapper](https://github.com/purpleprotocol/mimalloc_rust); [LICENSE-mimalloc](../LICENSE-mimalloc) has both
MIT notices. Other builds do not contain it.
