# Ordinary allocation-provider density qualification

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
no completed population estimate. That campaign fails and cannot
authorize the C1 resource gate. No guard, oracle or cap is relaxed.

## Correction and completed qualification

Source and executable inspection identifies an inline optional match-spec
control owner in every process, including idle workers with no active
match-spec operation. Its complete cold state now uses fallible lazy boxed
storage. Admission reserves before generation advancement or publication;
failure preserves the original source, roots and trace state. Root visitation,
stage transitions and final retirement retain the same owner contract.

Affected interpreter and CLI tests, including original real-BEAM match-spec
and Dialyzer fixtures, pass after the correction. Interpreter clippy and
workspace formatting also pass. The earlier full serialized preflight passes
all required stages; these affected checks qualify the subsequent private
storage correction without repeating unaffected suites.

The first corrected campaign supplies a valid 10,000-worker DREAM observation
of 70.702 KiB/worker, but its large leg is invalidated by host memory pressure
(full PSI fraction 0.017410 exceeds 0.010000). It supplies no accepted
100,000-worker estimate. Scoped `POSIX_FADV_DONTNEED` advice on compiled
dependency files reclaims cache pages before the retry, without deleting build
files or dropping the global cache. Source, executable and guards stay fixed.

The retry completes every adjacent matched pair. All child observations pass
readiness, single-scheduler topology, exact process conservation, memory,
pressure, swap and cleanup checks; all matched blocks pass their whole-block
health checks. Source and executable identities are unchanged throughout,
and the worktree remains clean during measurement. Raw evidence remains
outside Git.

| Workers | Repetition | Runtime order | DREAM PSS KiB/worker | OTP PSS KiB/worker |
| ---: | ---: | --- | ---: | ---: |
| 10,000 | 1 | dream, otp | 72.47640 | 2.81120 |
| 100,000 | 1 | otp, dream | 71.94036 | 2.59536 |
| 10,000 | 2 | otp, dream | 72.65680 | 2.81120 |
| 100,000 | 2 | dream, otp | 71.99920 | 2.59524 |
| 10,000 | 3 | dream, otp | 72.67240 | 2.81000 |
| 100,000 | 3 | otp, dream | 72.00048 | 2.59524 |

RSS and PSS marginals agree in each pair. DREAM medians are 72.65680 and
71.99920 KiB/worker at the small and large populations, respectively. These
remain above the preceding campaign's 64.63080 and 64.06696 KiB/worker and
well above OTP. No comparative memory-performance claim follows.

The completed ordinary-product campaign closes the unchanged 8 GiB physical
population cap. Existing integrated ownership and lifetime laws separately
cover conservative simultaneous allocation, finite backlog release, live-root
decrease without backing growth, and final release after owner death.
Together they qualify the file 02 resource boundary. This does not establish
exact instantaneous RSS peaks, comparative shrink ratios or general backlog
policy; further policy work remains governed by ADR 0051.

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
