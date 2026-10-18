# PID route lookups per lease cycle, 2026-10-18

Fix D1 of the [slot-exit reduction design](slot-exit-reduction-design.md): a
run lease proves its directory identity completely when it is taken and when it
is restored, and checks its retained arrival cell in between. Before, every
projection of an armed lease, every address proof and the staged-arrival probe
each paid a shard-locked route lookup.

## Change

- `prevalidate_extracted_with_runtime` resolves the route once; its key carries
  the directory generation, so the generation lookup and the second route
  resolution are gone.
- A `RunLease` keeps the route observation that admitted it. Dequeue and
  `lease_exact` retain the observation their address proof made; any other lease
  takes the complete proof on its first projection and keeps that one. Later
  projections requalify the slot-local coordinates and re-decode only the
  retained arrival cell (`ResolvedPidRoute::revalidate_current`).
  `has_current_staged_arrival` asks the same cell.
- `ResidentStore::lease_exact` replaces observe, pending-owner-exit and
  `lease_pid` in `drive_native_local_call` and the exact arm of
  `drive_selected_beam`: one observation serves all three.

The cell check is complete because an arrival cell leaves `Active` through
`Moving`, `Closing` and `Dead` before the directory can retire or replace its
entry, and a `Dead` entry is installed only after the cell state is `Dead`.
`an_armed_lease_sees_a_directory_close_through_its_retained_route` pins the
close case.

## Method

- Counts: `Scheduler::test_route_resolutions` (the directory's successful
  resolutions) as the difference between a short and a long run of one loop.
  `slot_route_lookups` drives `erlang:yield/0` under a two-scheduler set (routes
  exist only with more than one scheduler); the native law in
  `dreamvm-jit-cranelift` drives `jit_callext_native_drv:run/1`, whose
  `hot/1` makes four generated external calls per iteration.
- Instructions: `scripts/perf-rigs/op-cost-instructions.py` for the remote call
  rows and `perf stat -e instructions:u` over `slot_exit_probe:run(yield, N)` at
  two values of N for the yield row. `--release` `dreamvm-cli`, default
  features, one separate target directory. Before is the tree after the
  yielding slice change, so this record isolates D1.

## Results

| Row | Before | After |
|---|---:|---:|
| route resolutions per `erlang:yield/0` round trip | 6 | 2 |
| route resolutions per generated external call | 7.9 | 1 |
| `remote_self`, instructions per call | 42,387 | 28,192 |
| `remote_peer`, instructions per call | 42,594 | 28,248 |
| `erlang:yield/0` round trip, instructions | 36,868 | 34,606 |

Two resolutions per yield is the floor of the design: one at acquisition and
one at restore. The native-call rows that remain above a local call (9.5k) are
the two lease cycles per external call that ADR 0053 requires, which fix D2
would remove.
