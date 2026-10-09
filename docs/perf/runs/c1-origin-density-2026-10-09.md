# Ordinary allocation-provider density check

The existing guarded process-density harness runs the committed
`spawn_idle.beam` on the ordinary default dev CLI and pinned OTP 29.0.5.
The executable includes the qualified allocation provider and the completed
C1 authority cuts. Source and executable identities remain unchanged during
the run. Raw output and identity records stay outside Git.

The campaign retains the existing single-scheduler topology, readiness,
process-conservation, pressure, swap, cleanup and 8 GiB memory guards. It
requests the existing alternating repetitions at 10,000 and 100,000 workers.

| Completed workers | DREAM marginal PSS KiB/worker | OTP marginal PSS KiB/worker |
| ---: | ---: | ---: |
| 10,000 | 88.6800 | 2.8108 |

RSS and PSS marginals agree in this valid pair. The DREAM startup baseline
changes little relative to the [preceding authority campaign](c1-authority-density-2026-10-07.md),
while marginal retention grows by about 24 KiB per parked worker. This is a
material population-proportional increase, not a new startup floor.

The first 100,000-worker DREAM attempt stops when the next bounded increment
projects child RSS at 8192.7 MiB, above the unchanged 8192 MiB cap. It supplies
no completed population estimate. The campaign remains failed and cannot
authorize the C1 resource gate. No guard, oracle or cap is relaxed.

The next diagnosis must distinguish live runtime blocks, observer-index
retention and allocator retention. The current observations do not identify
which mechanism causes the increase. They do not establish an exact peak,
shrink ratio or general backlog envelope.

## Replay

Serialize the ordinary CLI build and campaign with other Cargo and runtime
work. Use the main checkout's configured on-disk target and scratch paths.

```sh
cargo build -p dreamvm-cli
python3 scripts/perf-process-density.py \
  --dream-bin /home/devuser/dream-main-disk/debug/dreamvm \
  --erl /home/devuser/.local/share/mise/installs/erlang/29.0.5/bin/erl \
  --counts 10000,100000 --repetitions 3 --memory-cap-mib 8192 \
  --output /home/devuser/dream-main-disk/tmp/c1-origin-density.json
```
