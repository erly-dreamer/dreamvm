# Scheduler continuation ambient context, 2026-07-08

## Question

After same-process continuation landed, recursive JIT compute rows still showed
the scheduler helper as the shared second row. The fresh `fib` profile also had
VM-scoped thread-local cleanup in the visible set, including inet inbox cleanup
and native callback handle drop.

Can `run()` and `run_entry()` keep VM-scoped ambient scheduler state installed
across a same-pid continuation burst, while preserving per-dispatch pid
attribution and preserving public `run_one()` one-slot semantics?

## Change

- Keep the pid-bearing `async_bif::set_current_slot` and
  `async_bif::clear_current_slot` bracket per dispatch.
- Add a scheduler-local ambient guard for VM-scoped state:
  - native callback handle
  - `dreamvm_bif_erlang` VM registries
  - socket delivery registry
  - resource owner registry
  - inet async inbox
- In public `run_one()`, install and clear that state exactly once per slot.
- In the continuation helper used by `run()` and `run_entry()`, install the
  state once and clear it when the helper returns. Early return paths clear by
  guard drop.
- Make `InetAsyncInbox::is_empty()` read the queued-count atomic instead of
  taking the inbox mutex, so the same-process continuation predicate remains a
  lock-free no-work gate.

## Wall Time

Interleaved release A/B against the committed same-process continuation binary
at `/tmp/dreamvm-after-commit-current`. Current is
`/tmp/dreamvm-after-ambient-context`.

| Row | Build | Min | Median |
| --- | --- | ---: | ---: |
| `fib:fib/1 37` | baseline | 261 ms | 265 ms |
| `fib:fib/1 37` | current | 239 ms | 247 ms |
| `rec_mutual:mf/1 36` | baseline | 173 ms | 189 ms |
| `rec_mutual:mf/1 36` | current | 166 ms | 177 ms |
| `jit_tailchain:run/1 100000000` | baseline | 166 ms | 173 ms |
| `jit_tailchain:run/1 100000000` | current | 156 ms | 164 ms |

Output checks matched:

| Row | Output |
| --- | ---: |
| `fib:fib/1 37` | 24157817 |
| `rec_mutual:mf/1 36` | 14930352 |
| `jit_tailchain:run/1 100000000` | 100000000 |

## Hardware Counters

`perf stat -r 3 -e cycles,instructions,branches,branch-misses,task-clock`.

| Row | Build | Cycles | Instructions | Branches | Branch misses | Task clock |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| `fib:fib/1 37` | baseline | 1.2835B | 5.3811B | 1.0443B | 2.5485M | 275.44 ms |
| `fib:fib/1 37` | current | 1.1770B | 5.3017B | 1.0263B | 2.5276M | 258.35 ms |
| `rec_mutual:mf/1 36` | baseline | 0.8435B | 3.6329B | 0.7102B | 1.8826M | 184.17 ms |
| `rec_mutual:mf/1 36` | current | 0.7831B | 3.5830B | 0.6989B | 1.8600M | 167.86 ms |
| `jit_tailchain:run/1 100000000` | baseline | 0.8053B | 3.7374B | 0.7213B | 0.7354M | 170.03 ms |
| `jit_tailchain:run/1 100000000` | current | 0.7553B | 3.6948B | 0.7118B | 0.7839M | 161.32 ms |

Cycle and retired-work deltas:

| Row | Cycles | Instructions | Branches |
| --- | ---: | ---: | ---: |
| `fib:fib/1 37` | -8.29% | -1.48% | -1.72% |
| `rec_mutual:mf/1 36` | -7.16% | -1.37% | -1.58% |
| `jit_tailchain:run/1 100000000` | -6.21% | -1.14% | -1.33% |

Branch misses are noisy on the short tailchain samples, but cycles, retired
instructions, branches, and task clock all move in the intended direction.

## Profile Check

Fresh `fib:fib/1 37` flat profile after the change:

| Symbol | Self |
| --- | ---: |
| `jit_fib_1_fusedcall_0` | 41.15% |
| scheduler `run_one_with_same_process_continuation` | 17.86% |
| `execute_jit` | 7.76% |
| `Dispatcher::run_slot` | 5.97% |
| `CraneliftLeafJit::resume_native_recursion` | 5.19% |
| `Dispatcher::maybe_finish_purge_scan` | 2.67% |
| `drop_in_place<RunResult>` | 2.03% |
| `Region::len` | 1.53% |
| `ProcessTable::get_mut` | 1.44% |
| `async_bif::clear_current_slot` | 0.89% |

`inet_async_inbox::clear_current_inbox` and
`drop_in_place<NativeCallbackHandle>` are no longer visible in the top rows.
The remaining async slot clear is expected because pid attribution still clears
per dispatch.

## Decision

Keep.

This is a broad scheduler-boundary win across fib, mutual recursion, and
tailchain. It also matches the OTP-shaped scheduler direction: retain
scheduler and VM state while the same process continues, but keep the current
pid attribution at the real schedule-in and schedule-out boundary.

The next scheduler candidate should be the remaining same-helper rows visible
after this run, especially pending-introspection serving, process-table lookups,
and the generated-code handoff. If those do not move cleanly, the next larger
lever should return to generated fused-body control flow.

## Validation

- `cargo fmt --all`
- `cargo check -p dreamvm-resources -p dreamvm-sched`
- `cargo test -p dreamvm-resources inet_async_inbox --lib`
- `cargo test -p dreamvm-sched signal_drain -- --nocapture`
- `cargo test -p dreamvm-sched --test schedulers_online_park -- --nocapture`
- `cargo test -p dreamvm-sched --test native_callback_into_beam -- --nocapture`
- `cargo test -p dreamvm-sched --test per_vm_socket_isolation -- --nocapture`
- `cargo build --release -p dreamvm-cli`
- `just gate`
