# Remote call cost: callsite target cache and plain-site shortcuts, 2026-10-18

Release build (`cargo build --release -p dreamvm-cli`, default features, so the
bounded native-code candidate is active). Counts are `instructions:u` per loop
iteration from `scripts/perf-rigs/op-cost-instructions.py`, which takes the
difference between N=1000 and a large N, so they do not depend on host load.
Three binaries built from one worktree:

| label | commit | content |
| --- | --- | --- |
| base | `722755590` | before any of this work |
| cache | `d295131b1` | callsite target cache, `dreamvm-ir` cache deleted |
| plain | `13d54dd3c` | plus table-miss memo, atoms fetched once, trace idle gate first |

The `trav_*` rows are the interpreter path: a 1000-element list traversed
repeatedly, one call per element. `remote_*` rows are the same call from a
native-candidate integer loop.

## Result

| row | base | cache | plain |
| --- | ---: | ---: | ---: |
| `trav_none` (traversal only) | 3,589 | 3,592 | 3,450 |
| `trav_local` (non-tail local call) | 9,136 | 9,149 | 8,840 |
| `trav_remote` (`?MODULE:id/1`) | 11,423 | 11,046 | 10,551 |
| `trav_peer` (another module) | 10,943 | 10,599 | 10,118 |
| remote minus local | 2,287 | 1,897 | 1,711 |
| `remote_self` (native-candidate loop) | 43,027 | 42,892 | 42,038 |
| `remote_peer` (native-candidate loop) | 42,712 | 42,539 | 41,867 |

Total fully qualified call on the interpreter path: down 7.6% (same module) and
7.5% (another module). The cost that is specific to a remote call, over a local
one, fell from 2,287 to 1,711, about a quarter.

## What each part bought

The cache alone is worth 3.3% of a remote call, 377 instructions. It does hit:
a counter around the lookup showed one slow resolution and every later call
served from the slot. It removes the code-server mutex, a hash lookup and the
export lookup, but a lease upgrade and the `arc-swap` load that guards the slot
cost part of that back (the `arc-swap` load is about 2.6% of the loop).

The remainder of the gain is not export resolution. Memoizing a site's two BIF
table misses, fetching the target atoms once instead of three times, and testing
for an idle trace before looking up the callee's function took another 495. The
trace gate also helps local calls (about 300) and the plain traversal, which
shares the preflight.

## What is left in a remote call

- An `Arc<ExecutionModuleOwnerRecord>` is allocated for every call and freed on
  return. The allocation accounting (`Index::admit`, `Index::remove`, `dealloc`,
  `__rust_alloc`) is roughly 500 instructions of the remaining cost. The cache
  cannot remove it: holding the owner in a slot would hold the target generation
  and block a purge. Giving the callable owner the generation record's own `Arc`
  instead is the lead, and it touches the catch-frame sharing of that record.
- The `dispatch_borrow` clones of the owner, the return frame push and
  `op_return` are shared with local calls.
- The intercept chain is still walked per call for string compares that a
  classified site could skip; it was not measured to be large once the table
  lookups are gone.
- From a native-candidate loop the call is 42k against 10k for a local one. That
  difference is the native-to-interpreter external call boundary (pid route
  validation per reseat), not export resolution. It fell only 2.3% (43,027 to
  42,038), the shortcuts above.

## Scaling probe

Eight processes in loops, N=8M elements, `+S 1` and `+S 8`, release.

| binary | `par_remote` `+S 8` cycles:u (3 runs) |
| --- | --- |
| base | 69.1G, 65.6G, 65.2G |
| plain | 61.2G, 60.7G, 60.6G |

At `+S 1`, `par_remote` is 32.6G cycles on base and 30.7G on plain. At `+S 8`
both are about twice as many cycles as at `+S 1`, and `par_local` shows the same
doubling (24.7G to 46.9G on base), so that growth is not a property of remote
calls and the global mutex does not show as a separate cost here. The
instruction saving carries through (about 7%). A later probe with the lock held
across a slower critical section, or with more than eight workers, could still
separate them.

## Notes

- Five tests fail identically on the base commit and on this work:
  `real_call_ext_promoted_build_rewrites_operands_before_replay` (interp),
  `lowered_real_fixture_functions_have_supported_facts_or_exact_terminal_rejection`
  (ir), `boundary_op_overshoot_is_counted_in_reductions_r4`,
  `selected_persistent_term_detaches_one_hybrid_cohort_across_major_gc` and
  `nested_apply_3_callable_purge_restores_all_outer_inputs` (sched).
- A first load whose `on_load` hook is still running makes OTP suspend a calling
  process until the hook decides; DREAM now parks concurrent callers on the
  candidate's retry control and unparks them on commit or failure, matching
  OTP behavior as verified in `dream_remote_call_code_change_diff.rs`.
