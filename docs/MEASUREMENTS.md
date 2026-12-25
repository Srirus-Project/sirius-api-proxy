# Measurements

What was measured to decide about the build, with the numbers, so that nobody has to guess whether it was
tried. A measurement of the protocol codecs is in [PROTO_RELOAD.md](PROTO_RELOAD.md).

## Memory allocator and gzip code of the image

Measured in December 2026 after 1.3.7. The image allocates with mimalloc 0.1.52 in an economical setting,
which the Dockerfile sets, and keeps the gzip code of `miniz_oxide`; zlib-rs 0.6.10 is not used. Builds that
do not use musl keep the allocator of their system.

- mimalloc saves a lot of CPU time and costs memory. In the economical setting it halves the latency and
  needs 1.5 MiB more after the start, 7 MiB more at rest after a load and twice the peak. That is little for
  the servers this runs on, so the speed decided. With its defaults the peak is eight times that of musl.
  None of nine other combinations of its versions 2 and 3 with their options, which were measured in one
  round each, came close to the memory of musl.
- zlib-rs has no proven gain. At 40 requests a second it changes nothing outside the noise. A Master table
  with gzip takes 7 % less CPU time for one client, but it is 30 % larger. With many clients the
  differences are smaller than the noise.

| Four rounds, the higher of the two middle values | musl allocator | mimalloc | mimalloc, economical | zlib-rs |
| --- | --- | --- | --- | --- |
| Mixed requests, 40 a second: CPU time of one | 2.68 ms | 0.84 ms | 1.07 ms | 2.75 ms |
| The same: latency, median and 99th percentile | 2.7 and 13.9 ms | 1.2 and 3.6 ms | 1.5 and 4.8 ms | 2.9 and 13.6 ms |
| Event ranking, 1 client | 671 a second | 1,259 | 986 | 700 |
| Event ranking, 32 clients | 705 a second | 2,050 | 1,505 | 742 |
| Master table of 240 KiB, 8 clients | 1,270 a second | 6,087 | 5,622 | 1,324 |
| The table with gzip, 1 client: CPU time of one | 2.04 ms | 1.18 ms | 1.15 ms | 1.90 ms |
| The table with gzip: size | 36.3 kB | 36.3 kB | 36.3 kB | 47.1 kB |
| Resident memory after the start | 12.0 MiB | 32.2 MiB | 13.5 MiB | 12.1 MiB |
| Resident memory, peak under load | 29.0 MiB | 231.6 MiB | 60.6 MiB | 29.3 MiB |
| Resident memory at rest after the load | 15.5 MiB | 74.6 MiB | 22.5 MiB | 15.8 MiB |
| Resident memory at rest after a Master sync | 13.7 MiB | 72.2 MiB | 21.3 MiB | 13.9 MiB |

Measured with release builds from the base image of the Dockerfile. The service had four processors
of a shared server with transparent huge pages switched on, a local game server without TLS and 11
MiB of synthetic Master data. All variants also had TCP_NODELAY set on the connection to the game,
which the program does not do: without it a delay of about 40 ms hides the time of a single ranking
request to the local game server. Two runs of the same musl program differed by up to 17 % in CPU
time at 40 requests a second and by about 40 % with eight clients without a pause. "Economical" is
`MIMALLOC_ARENA_EAGER_COMMIT=0`, `MIMALLOC_ALLOW_THP=0` and `MIMALLOC_PURGE_DELAY=0`. In
`perf_stages`, which uses one thread, the native and dynamic codecs took 45 % less time with
mimalloc, 25 % less in the economical setting and the same with zlib-rs; the decoding of a Master
file took 5 % less, 5 % more and 10 % less.
