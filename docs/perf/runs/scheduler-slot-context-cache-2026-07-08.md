# Scheduler slot context cache, 2026-07-08

## Question

After the default-empty drain gates, scheduler `run_one` was still a shared hot
row on the compute workloads. The remaining cost was no longer one disabled
diagnostic. It was slot setup and boundary plumbing: rebuilding the same
`ProcessBifCtx` snapshots, repeated same-pid task/process lookups, and a
dist-inbox drain that locked an empty queue every slot.

Can the scheduler remove some of that repeated work without changing the
process lifecycle split or the slot snapshot contract?

## Change

- Add generation counters for the module dispatch snapshot and `init_args`.
- Add a per-scheduler slot context cache that refreshes those snapshots only
  when their generation changes.
- Fold the entry-side `Running` transition, signal-queue cap check, and
  trace/save-calls cache sync into one `ProcessTable` borrow.
- Remove the duplicate pool task lookup after dequeue.
- Add a pending-count fast path to `DistInboxReceiver::drain`, `is_empty`, and
  `depth`, so compute slots skip the empty dist-inbox lock.

## Counters

`perf stat -r 3 -e cycles,instructions,branches,branch-misses` against the
post-default-empty-drain baseline:

| Row | Build | Cycles | Instructions | Branches | Branch misses |
| --- | --- | ---: | ---: | ---: | ---: |
| `fib:fib/1 37` | baseline | 1.9024B | 6.6346B | 1.1583B | 3.3648M |
| `fib:fib/1 37` | current | 1.8679B | 6.6059B | 1.1534B | 3.4373M |
| `rec_mutual:mf/1 36` | baseline | 1.1530B | 4.3654B | 0.7512B | 1.9052M |
| `rec_mutual:mf/1 36` | current | 1.1198B | 4.3515B | 0.7493B | 1.8599M |
| `jit_tailchain:run/1 100000000` | baseline | 1.8551B | 9.8720B | 1.6483B | 1.0940M |
| `jit_tailchain:run/1 100000000` | current | 1.8234B | 9.8481B | 1.6440B | 1.0505M |

The same runs reported elapsed times of 387.7 ms, 230.9 ms, and 365.5 ms for
fib, mutual, and tailchain respectively on the busy dev box. Treat those as
directional; the counter movement is the A/B signal.

## Profile Check

Current `jit_tailchain:run/1 100000000` flat profile:

| Symbol | Self |
| --- | ---: |
| `jit_ping_2_fused_0` | 31.10% |
| `jit_pong_2_fused_1` | 28.07% |
| scheduler `run_one` | 13.52% |
| `CraneliftLeafJit::try_call` | 2.26% |
| `async_bif::set_current_pid` | 1.18% |
| `Rootset::push` | 1.06% |
| `Dispatcher::run_slot` | 1.01% |
| `resource_registry::clear_current_registry` | 0.96% |
| `try_jit_local_leaf` | 0.89% |
| `CrossSched::Receiver::drain` | 0.83% |

`DistInboxReceiver::drain` is no longer in the visible top rows.
`ProcessTable::get` fell to 0.34% in this sample. The remaining scheduler seam
is mostly thread-local/current-context publication, cross-scheduler empty drain,
GC root setup, and the slot boundary around generated-code handoff.

## Decision

Keep.

The change moves cycles and retired work on all three hot rows, removes the
empty dist-inbox lock from the profile, and preserves the existing slot
snapshot semantics: code and init-arg mutations bump a generation, while
in-flight slots keep their old `Arc` snapshot.
