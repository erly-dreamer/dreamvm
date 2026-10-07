# C1 authority density evidence (2026-10-07)

Machine-readable measurement artifacts stay outside Git. The observations
and replay instructions are recorded here.

The ordinary default debug CLI runs the existing committed `spawn_idle.beam`
with the unchanged guarded density harness. Three adjacent alternating pairs
at 10,000 and 100,000 workers use the existing 8 GiB cap, single scheduler
configuration, readiness and process-conservation checks, pressure and swap
bounds, deadlines, and cleanup checks. All matched pairs and runtime attempts
are valid; no partial blocks or observations remain. PSS and RSS marginals
agree in every observation.

The source checkout is clean and both source and executable remain unchanged
throughout the campaign. The raw execution metadata records the exact source
revision, ordinary CLI build command, feature composition, and before/after
binary identity. Binary SHA256:
`2b5f0676b26b49ce65023c4f011c2f649d13b5956abed24e57229c7b684b7e04`.

Evidence is retained as deterministic gzip of the original
campaign (local artifact),
execution metadata (local artifact),
and scoped cache reclamation (local artifact).
Reclamation advises eviction of regular compiled dependency artifacts without
deleting files or dropping the global cache. The campaign explicitly selects
the installed OTP 29.0.5 executable and records its reported full version and
hashes. Its tool-selection label is `explicit-override-unpinned`, reflecting
the explicit `--erl` argument rather than automatic tool discovery; the
reported version matches the workspace pin.

## Paired observations

| Workers | Repetition | Runtime order | DREAM KiB/worker | OTP KiB/worker |
| ---: | ---: | --- | ---: | ---: |
| 10,000 | 1 | dream, otp | 64.63080 | 2.80960 |
| 100,000 | 1 | otp, dream | 64.14448 | 2.59540 |
| 10,000 | 2 | otp, dream | 64.61240 | 2.81000 |
| 100,000 | 2 | dream, otp | 64.06696 | 2.59540 |
| 10,000 | 3 | dream, otp | 64.64920 | 2.81000 |
| 100,000 | 3 | otp, dream | 64.05572 | 2.59536 |

## Comparison and limits

| Workers | Current DREAM median | Current OTP median | October 7 owner-exit DREAM | October 6 DREAM |
| ---: | ---: | ---: | ---: | ---: |
| 10,000 | 64.63080 | 2.81000 | 64.60040 | 64.33400 |
| 100,000 | 64.06696 | 2.59540 | 64.12656 | 62.10620 |

All values are KiB per worker. Historical values come from the
[owner-exit campaign](c1-owner-exit-density-2026-10-07.md) and
[October 6 campaign](c1-idle-process-density-2026-10-06.md).
These descriptive observations establish neither statistical significance nor
an acceptance margin. The remaining historical difference is not causally
attributed. Historical source/binary qualification limits remain those stated
in the owner-exit report; a source comparator is not proven provenance for the
older measured executable. This packet alone does not close resource acceptance
or replace the remaining integrated production checks.

The separate real inbox lifetime tests pass both backlog/monitor retention and
nested-map/Fragment/binary-manifest lifetime through ordinary full GC, alive
live-root shrink, detached output, and final owner death. Existing focused Miri
collection evidence also passes. These establish ownership and requested/usable
allocation laws described in [the GC scope](../../crates/dreamvm-gc.md), not
aggregate RSS, a population floor, or a shrink ratio.

A separate qualified parked-worker observation proves the current ordinary
local worker has `startup_cleanup=None`. The earlier retained-ticket prediction
confused local admission with the routed birth receipt; the
[owner-exit report correction](c1-owner-exit-density-2026-10-07.md#correction-to-the-birth-ticket-attribution)
records the exact source path, executable binding and diagnostic limits.
Nominal ticket size is not retained memory on this worker and does not explain
the historical density difference. Resource acceptance remains open.

The same frozen executable's original parked task also has
`lexical_semantic_workspace=None`. Its optional pointer occupies eight nominal
bytes; the absent workspace payload would occupy 616 nominal bytes. This
worker retains neither that box nor its high-water scratch backing. The
observation rules out this particular retained workspace as the explanation
for the historical difference; it does not establish other workers' storage.

A bounded geometry observation binds the same parked Task allocation.
Independent DWARF reports its size as 33,304 bytes with alignment eight;
GDB's Rust rendering omits padding and is not a requested-layout measurement.
The shipped jemalloc `experimental.utilization.query` reports a 45,056-byte
large extent for that allocation and a 20,480-byte slab containing four regions
for the cleanup backing. Extent size is not usable allocation size: the
implementation can include cache-oblivious page padding. Neither observation
establishes historical allocation geometry or explains the density difference.

## Replay

Serialize builds and runtimes before replay. Use the ordinary CLI default
build and the same guarded campaign command with the explicit installed OTP
29.0.5 path:

```sh
export CARGO_TARGET_DIR=/home/devuser/dream-main-disk
export TMPDIR=/home/devuser/dream-main-disk/tmp
cargo build -p dreamvm-cli
python3 scripts/perf-process-density.py \
  --dream-bin /home/devuser/dream-main-disk/debug/dreamvm \
  --erl /home/devuser/.local/share/mise/installs/erlang/29.0.5/bin/erl \
  --counts 10000,100000 --repetitions 3 --memory-cap-mib 8192 \
  --output /home/devuser/dream-main-disk/tmp/c1-final-current-density/campaign.json
```

Run from the workspace root. The raw metadata binds this completed execution;
a later replay must retain its own source, executable, and guard qualification.
