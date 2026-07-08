# Runtime BIF dispatch guard, 2026-07-08

## Question

After the scheduler continuation predicate gates, the focused
`ping_pong_bench:run/1 100000` profile still showed process-row dispatch work
before the actual process BIF body:

| Symbol | Self |
| --- | ---: |
| `Dispatcher::try_intercept_runtime_bif` | 1.61% |
| `Vec<T>::from_iter` | 0.88% and 0.65% |
| `BifTable::lookup` | 0.85% |
| `ProcessBifTable::lookup` | 0.79% |

The direct `call_ext` sites already carry cached process-BIF indices, but the
ordered dispatch chain still tried the runtime-BIF intercept before reaching
process-BIF dispatch. For ordinary process BIFs such as `self`, `monitor`, and
`demonitor`, that meant cloning the X-register arguments into a fresh Vec just
to discover that the call was not a runtime-state BIF.

Can the runtime intercept cheaply reject non-runtime MFAs before cloning args,
while preserving every existing `erlang` and `erts_internal` runtime
intercept?

## Change

Add `runtime_bif_may_intercept(module, function, arity)` and check it before
the argument Vec is built in `try_intercept_runtime_bif`.

The guard admits the current runtime-intercept surface:

- `erlang` aliases that must bypass preloaded stub bodies.
- `erlang` code-loading and module-info runtime BIFs.
- atom conversion, `system_info`, `memory`, `statistics`, `match_spec_test`,
  and `halt`.
- the scheduler-state `erts_internal` runtime BIFs.

Everything else falls through directly to the existing static-BIF,
process-BIF, HO-BIF, ETS, or user-module path.

## Wall Time

Interleaved release A/B against the pre-change binary at
`/tmp/dreamvm-before-runtime-guard`; current was `target/release/dreamvm`.

| Row | Build | Mean | Range |
| --- | --- | ---: | ---: |
| `ping_pong_bench:run/1 100000` | before | 792.4 ms | 775.6-828.3 ms |
| `ping_pong_bench:run/1 100000` | after | 777.9 ms | 758.7-790.6 ms |
| `ring:run/2 1000 50000` | before | 68.0 ms | 64.2-75.4 ms |
| `ring:run/2 1000 50000` | after | 68.7 ms | 66.1-73.8 ms |
| `rec_mutual:mf/1 36` | before | 143.8 ms | 138.9-158.9 ms |
| `rec_mutual:mf/1 36` | after | 148.2 ms | 141.7-163.9 ms |

The wall-time signal is mainly a `gen_server` win. The short `ring` and
`mutual` rows are noisy in wall time, so the keep/reject decision used hardware
counters.

## Hardware Counters

`perf stat -r 5 -e cycles,instructions,branches,branch-misses,task-clock`.

| Row | Build | Cycles | Instructions | Branches | Branch misses | Task clock |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `ping_pong_bench:run/1 100000` | before | 3.8617B | 10.8933B | 1.9661B | 2.4146M | 790.67 ms |
| `ping_pong_bench:run/1 100000` | after | 3.8077B | 10.7808B | 1.9416B | 2.3864M | 786.71 ms |
| `ring:run/2 1000 50000` | before | 304.739M | 771.323M | 137.599M | 448.6K | 79.19 ms |
| `ring:run/2 1000 50000` | after | 305.282M | 770.919M | 137.506M | 443.5K | 75.04 ms |
| `rec_mutual:mf/1 36` | before | 696.438M | 3.1990B | 604.690M | 1.9208M | 146.90 ms |
| `rec_mutual:mf/1 36` | after | 684.353M | 3.1990B | 604.703M | 1.8422M | 141.06 ms |

The `gen_server` row moved coherently: cycles, retired instructions, branches,
branch misses, and task clock all fell. Ring is effectively neutral with
slightly lower retired work. Mutual cycles and branch misses fell, while retired
instructions were flat.

## Profile Check

Fresh `ping_pong_bench:run/1 100000` after the change no longer shows
`try_intercept_runtime_bif` or the argument-Vec construction rows in the visible
top set. The remaining hot rows are the real process path:
`Dispatcher::run_slot`, scheduler continuation, `Term::clone`/drop,
`op_loop_rec`, `demonitor`, `monitor_setup`, `self`, `op_wait_timeout`, and
process table access.

## Rejected Adjacent Probe

A follow-up replaced the trace pending-queue emptiness checks with thread-local
`Cell<bool>` flags. It made the short `ring` counters slightly better, but it
eroded the cleaner `gen_server` result: runtime-guard-only gen-server cycles
were 3.8077B, while the trace-cell candidate measured 3.8337B cycles with flat
instructions and worse branch misses. The trace-cell patch was reverted.

## Full Status Snapshot

Two full `perf-throughput.sh` status reruns were correctness-clean but noisy on
this busy host. The second run (`REPS=11 WARMUP=1`) produced:

| Workload | D-cmp ms | C-cmp ms | Ratio | Status |
| --- | ---: | ---: | ---: | --- |
| ring | 8.96 | 1.79 | 5.00x | FAIL |
| sieve | 5.89 | 0.55 | 10.78x | FAIL |
| factorial | 233.60 | 638.41 | 0.37x | PASS |
| fib | 72.95 | 49.59 | 1.47x | PASS |
| gen_server | 13.41 | 1.73 | 7.77x | FAIL |
| mutual | 21.98 | 11.08 | 1.98x | FAIL |
| tailchain | 6.82 | 5.37 | 1.27x | PASS |
| callext | 36.57 | 28.78 | 1.27x | PASS |
| callext_bif | 33.88 | 32.62 | 1.04x | PASS |

The full table should not be read as a clean A/B regression signal for
`sieve`, `ring`, or `gen_server`: their C-BEAM compute baselines are sub-2 ms
and DREAM's startup subtraction is moving by several milliseconds on this box.
Use the focused wall-time and hardware-counter rows above for the dispatch
guard decision.

## Decision

Keep.

This removes a real dispatch-chain cost from ordinary process BIFs without
changing the process-BIF, static-BIF, or runtime-BIF semantics. It is not enough
to close `gen_server`, but it moves the right row and narrows the remaining
process work to the actual monitor/send/receive path.

## Validation

- `cargo fmt --all --check`
- `cargo test -p dreamvm-interp runtime_bif_guard_only_admits_runtime_intercepts --lib`
- `cargo check -p dreamvm-interp`
- `cargo build --release -p dreamvm-cli`
- focused `hyperfine` A/B
- focused `perf stat` A/B
- `DREAM_BIN=/home/devuser/projects/dreamvm/target/release/dreamvm REPS=11 WARMUP=1 scripts/perf-throughput.sh`
