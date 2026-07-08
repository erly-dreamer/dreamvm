# Scheduler Current-Pid Receive and Local Send, 2026-07-08

## Question

After the standalone receive-marker branch was rejected, can the larger
current-process join still move the process-heavy FAIL rows?

The OTP comparison points in the same direction:

- Receive opcodes in `erts/emulator/beam/emu/msg_instrs.tab` operate on `c_p`.
  `i_loop_rec`, `remove_message`, and the receive-marker opcodes do not rediscover
  the running process through the process table.
- Local `Pid ! Msg` in `erts/emulator/beam/bif.c::do_send` looks up the target
  process once, then calls `erts_send_message` in `erl_message.c`.
- `gen:call` in `lib/stdlib/src/gen.erl` uses monitor, send, receive, and
  demonitor around the reply reference, so repeated current-process mailbox work
  is directly on the `gen_server` row.

## Change

The retained DREAM change does two things:

- The scheduler computes a cached `LocalPidKey` for the running process and
  passes it through `ProcessBifCtx`.
- Receive hot paths use that key for current-process table access: ingest,
  peek, save-pointer movement, token consume, timer cancellation, wait timeout,
  and signal drain.
- `op_send` has a guarded resident local-pid USER send fast lane. It only handles
  same-scheduler local pids when there is no cross-scheduler routing, no inbox
  directory, no sender seq-trace token, no BEAM send tracing, and no io-reply
  waiter on the target. Every other case falls through to `deliver_send`.

The standalone marker implementation remains rejected. Markers only become worth
revisiting if their reserve path can use the current-process state directly.

## Focused A/B

Baseline was the saved pre-change release binary. Current was a release build
of this tree with frame pointers enabled.

```bash
scripts/perf-ab-interleaved.sh 11 \
  'ring_before=/tmp/dreamvm-current-pidkey-before run crates/dreamvm-test-fixtures/fixtures/ring.beam ring:run/2 1000 50000' \
  'ring_after=/tmp/dreamvm-current-pidkey-after run crates/dreamvm-test-fixtures/fixtures/ring.beam ring:run/2 1000 50000' \
  'gs_before=/tmp/dreamvm-current-pidkey-before run crates/dreamvm-test-fixtures/fixtures/ping_pong_bench.beam ping_pong_bench:run/1 1000 --pa crates/dreamvm-test-fixtures/fixtures --pa crates/dreamvm-test-fixtures/fixtures/otp' \
  'gs_after=/tmp/dreamvm-current-pidkey-after run crates/dreamvm-test-fixtures/fixtures/ping_pong_bench.beam ping_pong_bench:run/1 1000 --pa crates/dreamvm-test-fixtures/fixtures --pa crates/dreamvm-test-fixtures/fixtures/otp'
```

| workload | before median | after median | samples |
| --- | ---: | ---: | --- |
| `ring:run/2 1000 50000` | 71 ms | 72 ms | after min 66 ms vs before min 68 ms |
| `ping_pong_bench:run/1 1000` | 37 ms | 36 ms | after min 25 ms vs before min 26 ms |

Longer `gen_server`-style ping-pong:

| workload | before median | after median | samples |
| --- | ---: | ---: | --- |
| `ping_pong_bench:run/1 100000` | 805 ms | 805 ms | after min 786 ms vs before min 794 ms |

The hardware counters are the decision signal on this busy box.

| workload | counter | before | after | delta |
| --- | --- | ---: | ---: | ---: |
| `ping_pong_bench:run/1 100000` | cycles:u | 3.943980B | 3.921725B | -0.6% |
| `ping_pong_bench:run/1 100000` | instructions:u | 11.500035B | 11.502503B | +0.0% |
| `ping_pong_bench:run/1 100000` | branches:u | 1.994066B | 1.994665B | +0.0% |
| `ping_pong_bench:run/1 100000` | branch-misses:u | 1.928M | 2.051M | +6.4% |
| `ring:run/2 1000 50000` | cycles:u | 310.342M | 307.467M | -0.9% |
| `ring:run/2 1000 50000` | instructions:u | 824.824M | 811.916M | -1.6% |
| `ring:run/2 1000 50000` | branches:u | 140.143M | 138.424M | -1.2% |
| `ring:run/2 1000 50000` | branch-misses:u | 440.1k | 449.6k | +2.2% |

## Integrated Status Run

```bash
REPS=11 scripts/perf-throughput.sh
```

The run was correctness-clean. DREAM floor was 16.91 ms.

| workload | D-raw ms | C-raw ms | D-cmp ms | C-cmp ms | ratio | status |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| ring | 23.78 | 118.13 | 6.87 | 1.71 | 4.03x | FAIL |
| sieve | 22.60 | 124.31 | 5.70 | 0.51 | 11.19x | FAIL |
| factorial | 246.93 | 766.41 | 230.02 | 633.62 | 0.36x | PASS |
| fib | 92.85 | 165.15 | 75.95 | 50.52 | 1.50x | FAIL |
| gen_server | 26.83 | 118.40 | 9.93 | 1.71 | 5.81x | FAIL |
| mutual | 38.16 | 128.45 | 21.25 | 11.18 | 1.90x | FAIL |
| tailchain | 22.13 | 127.19 | 5.22 | 5.36 | 0.97x | PASS |
| callext | 56.20 | 149.90 | 39.29 | 28.72 | 1.37x | PASS |
| callext_bif | 54.65 | 160.29 | 37.74 | 32.79 | 1.15x | PASS |

## Interpretation

Keep the current-pid receive plumbing and guarded resident local-pid send lane.
They move the process-heavy rows in the right direction by counters, and they
match OTP's current-process shape. This is not sufficient to clear the remaining
FAIL rows.

Next work should split by row:

- `gen_server`: target message copy and reply tuple allocation, not receive
  markers by themselves.
- `ring`: continue process/scheduler mailbox work, especially the spawn/send
  envelope and wake path.
- `sieve`: needs a whole native list-loop proof. The isolated list/rem admission
  branch was rejected.
- `fib` and `mutual`: remain close to the bar in focused runs, but the integrated
  status row is still noisy. Use focused counters before picking another
  generated-code change.
