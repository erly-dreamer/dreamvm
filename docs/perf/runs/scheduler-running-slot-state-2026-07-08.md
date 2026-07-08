# Scheduler running slot state, 2026-07-08

## Question

After the continuation ambient-context win, can the scheduler remove more
same-pid slot-boundary work by carrying hot running-process facts through the
slot and by keeping pid attribution installed across same-process continuation
bursts?

## Change

- Add `RunningSlotContext` to the scheduler-provided `ProcessBifCtx`.
- Sample rare entry work at schedule-in while the scheduler already has the
  process table entry:
  - parked cross-process introspection
  - parked purge live-frame scan
- Use those sampled facts in `Dispatcher::run_slot` so the ordinary no-work
  path avoids cloning the current pid and probing `ProcessTable`.
- Collapse the slot-boundary GC prepass from repeated task and process lookups
  into one task root-size tuple and one process GC snapshot.
- Keep the pid-bearing async-BIF attribution slot installed across
  same-process continuation bursts, clearing it when the burst guard drops.
  Plain public `run_one()` still sets and clears it once per slot.

## Wall Time

Interleaved release A/B against `61046e08`:

```bash
scripts/perf-ab-interleaved.sh 9 \
  'base-fib=/home/devuser/dreamvm-baseline-perf-disk/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/fib.beam fib:fib/1 37' \
  'slot-fib=/home/devuser/dreamvm-running-slot-perf-disk/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/fib.beam fib:fib/1 37' \
  'base-mutual=/home/devuser/dreamvm-baseline-perf-disk/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam rec_mutual:mf/1 36' \
  'slot-mutual=/home/devuser/dreamvm-running-slot-perf-disk/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/rec_mutual.beam rec_mutual:mf/1 36' \
  'base-tail=/home/devuser/dreamvm-baseline-perf-disk/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam jit_tailchain:run/1 100000000' \
  'slot-tail=/home/devuser/dreamvm-running-slot-perf-disk/release/dreamvm run crates/dreamvm-test-fixtures/fixtures/jit_tailchain.beam jit_tailchain:run/1 100000000'
```

| Row | Build | Min | Median |
| --- | --- | ---: | ---: |
| `fib:fib/1 37` | baseline | 243 ms | 247 ms |
| `fib:fib/1 37` | current | 232 ms | 240 ms |
| `rec_mutual:mf/1 36` | baseline | 164 ms | 168 ms |
| `rec_mutual:mf/1 36` | current | 158 ms | 160 ms |
| `jit_tailchain:run/1 100000000` | baseline | 159 ms | 162 ms |
| `jit_tailchain:run/1 100000000` | current | 153 ms | 156 ms |

Output checks matched:

| Row | Output |
| --- | ---: |
| `fib:fib/1 37` | 24157817 |
| `rec_mutual:mf/1 36` | 14930352 |
| `jit_tailchain:run/1 100000000` | 100000000 |

## Hardware Counters

`perf stat -x, -r 3 -e cycles,instructions,branches,branch-misses`.

| Row | Build | Cycles | Instructions | Branches | Branch misses |
| --- | --- | ---: | ---: | ---: | ---: |
| `fib:fib/1 37` | baseline | 1.1911B | 5.3050B | 1.0278B | 2.5693M |
| `fib:fib/1 37` | current | 1.1311B | 5.1806B | 1.0050B | 2.5431M |
| `rec_mutual:mf/1 36` | baseline | 0.8004B | 3.5821B | 0.6989B | 1.8874M |
| `rec_mutual:mf/1 36` | current | 0.7782B | 3.5036B | 0.6845B | 1.8806M |
| `jit_tailchain:run/1 100000000` | baseline | 0.7516B | 3.6929B | 0.7114B | 0.6873M |
| `jit_tailchain:run/1 100000000` | current | 0.7255B | 3.6337B | 0.7005B | 0.7144M |

Counter deltas:

| Row | Cycles | Instructions | Branches |
| --- | ---: | ---: | ---: |
| `fib:fib/1 37` | -5.04% | -2.35% | -2.22% |
| `rec_mutual:mf/1 36` | -2.77% | -2.19% | -2.06% |
| `jit_tailchain:run/1 100000000` | -3.48% | -1.60% | -1.53% |

Branch misses are noisy on these short rows. Cycles, retired instructions, and
branches all moved in the intended direction.

## Profile Check

Fresh profile:

```bash
perf record -F 999 -g -o /tmp/dreamvm-running-slot-async-fib37.data \
  -- /home/devuser/dreamvm-running-slot-perf-disk/release/dreamvm \
  run crates/dreamvm-test-fixtures/fixtures/fib.beam fib:fib/1 37

perf report --stdio --no-children --sort=symbol \
  -i /tmp/dreamvm-running-slot-async-fib37.data
```

| Symbol | Self |
| --- | ---: |
| `jit_fib_1_fusedcall_0` | 44.80% |
| scheduler `run_one_with_same_process_continuation` | 24.44% |
| `CraneliftLeafJit::resume_native_recursion` | 7.61% |
| `Dispatcher::run_slot` | 5.98% |
| `execute_jit` | 2.69% |
| `drop_in_place<RunResult>` | 1.56% |
| `Region::len` | 1.15% |
| `drop_in_place<NativeRecursionYieldState>` | 1.12% |
| `ProcessTable::get_mut` | 0.92% |

`async_bif::clear_current_slot` is no longer visible in the top rows. The
`Dispatcher::maybe_finish_purge_scan` no-work row is also gone after the
slot-entry rare-work facts.

## Decision

Keep.

This is the next `RunningSlot` increment, not just a local cleanup. It makes
the scheduled path closer to OTP's shape: the scheduler has the current process
in hand and carries hot slot facts through the boundary instead of rediscovering
them from pid-keyed maps.

The next generated-code target should be picked from fresh hot offsets. This
profile still puts the generated fused body first, but the visible non-body
rows are now native-recursion resume state and scheduler epilogue work rather
than the earlier default-disabled diagnostics and async clear.

## Validation

- `cargo check -p dreamvm-interp -p dreamvm-sched`
- Release focused A/B above
- `perf stat` counter A/B above
- Fresh `perf record` profile above
