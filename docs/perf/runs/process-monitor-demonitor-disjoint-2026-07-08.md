# Process Monitor and Demonitor Disjoint Access, 2026-07-08

## Question

Can the `gen_server` row move by removing table churn from the monitor and
demonitor half of OTP's request protocol?

OTP's `lib/stdlib/src/gen.erl::do_send_request/3` uses
`erlang:monitor(process, Process, [{alias, demonitor}])`, sends the request, and
then `wait_response/2` calls `erlang:demonitor(ReqId, [flush])` after an alias
reply. The emulator path in `erts/emulator/beam/bif.c::demonitor` deletes the
origin monitor from the current process and sends a demonitor signal to the
target. It does not remove and reinsert the current process in a process table.

DREAM's `ProcessTable::{monitor,demonitor}` already stores local processes under
a packed `LocalPidKey`, but the two-process local path still removed the
observer from the map, mutated the target, and inserted the observer again.

## Change

- `LocalPidMap` now exposes a two-key disjoint mutable lookup for distinct local
  pid keys.
- `ProcessTable::monitor` uses local keys directly and mutates observer and
  target through the disjoint lookup.
- `ProcessTable::demonitor` uses the same disjoint lookup for distinct resident
  local processes, keeps the existing observer-only cleanup for dead or remote
  targets, and handles self-monitor demonitor explicitly.
- A focused self-monitor demonitor test now verifies that both `monitors_out`
  and `monitors_in` are cleared.

## Focused A/B

Baseline was `/tmp/dreamvm-failrows-current`, the saved release binary before
this patch. Current was `/tmp/dreamvm-demonitor-after`, a release build of this
tree with frame pointers enabled.

```bash
scripts/perf-ab-interleaved.sh 7 \
  'gs_before=/tmp/dreamvm-failrows-current run crates/dreamvm-test-fixtures/fixtures/ping_pong_bench.beam ping_pong_bench:run/1 100000 --pa crates/dreamvm-test-fixtures/fixtures --pa crates/dreamvm-test-fixtures/fixtures/otp' \
  'gs_after=/tmp/dreamvm-demonitor-after run crates/dreamvm-test-fixtures/fixtures/ping_pong_bench.beam ping_pong_bench:run/1 100000 --pa crates/dreamvm-test-fixtures/fixtures --pa crates/dreamvm-test-fixtures/fixtures/otp'
```

| workload | before median | after median | samples |
| --- | ---: | ---: | --- |
| `ping_pong_bench:run/1 100000` | 796 ms | 784 ms | after max 804 ms vs before max 941 ms |
| `ping_pong_bench:run/1 300000` | 2375 ms | 2305 ms | 7 reps |
| `ping_pong_bench:run/1 1000` | 37 ms | 37 ms | status-sized control, neutral |

Hardware counters on `ping_pong_bench:run/1 100000`:

| counter | before | after | delta |
| --- | ---: | ---: | ---: |
| cycles:u | 3.952793B | 3.888825B | -1.6% |
| instructions:u | 11.504170B | 11.415046B | -0.8% |
| branches:u | 1.995140B | 1.983452B | -0.6% |
| branch-misses:u | 2.139M | 1.940M | -9.3% |

`ring:run/2 1000 50000` was a control, not the target. Its timing median moved
84 ms -> 79 ms, but counters were mixed: cycles rose 303.616M -> 308.723M while
instructions and branches were flat. Treat this change as a `gen_server`-path
win, not a ring fix.

## Integrated Status Run

```bash
REPS=11 scripts/perf-throughput.sh
```

The run was correctness-clean. DREAM floor was 17.81 ms.

| workload | D-raw ms | C-raw ms | D-cmp ms | C-cmp ms | ratio | status |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| ring | 21.74 | 117.87 | 3.93 | 1.57 | 2.51x | FAIL |
| sieve | 22.81 | 120.93 | 5.00 | 0.51 | 9.80x | FAIL |
| factorial | 249.53 | 763.34 | 231.72 | 635.16 | 0.36x | PASS |
| fib | 91.28 | 177.40 | 73.48 | 50.16 | 1.46x | PASS |
| gen_server | 34.03 | 118.79 | 16.22 | 1.74 | 9.31x | FAIL |
| mutual | 36.70 | 125.75 | 18.89 | 10.94 | 1.73x | FAIL |
| tailchain | 23.79 | 124.36 | 5.99 | 5.40 | 1.11x | PASS |
| callext | 50.94 | 150.22 | 33.13 | 28.31 | 1.17x | PASS |
| callext_bif | 51.02 | 149.52 | 33.21 | 32.34 | 1.03x | PASS |

## Interpretation

Keep the change. The status-sized `gen_server(1000)` row remains too small and
startup-subtraction sensitive to decide local changes, but the longer
`ping_pong_bench` timing and hardware counters show real work removal on the
OTP `gen:call` monitor and demonitor path.

This does not clear the row. The next `gen_server` work should move to boxed
message copy and receive candidate ownership, or to another measured
monitor/send/receive seam if a fresh profile shows one above the clone/drop
cluster.
