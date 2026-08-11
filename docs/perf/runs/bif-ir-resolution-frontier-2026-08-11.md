# BIF registry and IR name-resolution frontier audit

## Decision

Retain the nested static-BIF registry and the borrowed
`DreamModule::resolve_function` name-and-arity index without another local
optimization packet. Both measured lookup surfaces are already in the
single-digit-nanosecond range. No candidate confined to either measured owner
has a credible path to the performance plan's 2% integrated floor.

This closes only further micro-optimization of the BIF registry and
`resolve_function`. It does not close `function_at_ip`, its `entry_ip_index`,
direct native lowering, or integrated call-path work when representative
counters attribute a material share to them.

## Current anchors

Criterion used the release profile, its default 100 samples, and a warmed
per-worktree target. BIF times span the point estimates from two consecutive
loaded-host runs. IR times are the point estimates from one audit run.

| Lookup shape | Current time |
| --- | ---: |
| Registered `erlang:+/2` BIF hit | 8.878 to 9.073 ns |
| Miss for a function inside registered module `erlang` | 5.881 to 6.027 ns |
| Miss for ordinary Erlang module | 4.559 to 4.682 ns |
| `resolve_function` steady hit, owned-clone comparator | 12.884 ns |
| `resolve_function` steady hit, retained borrowed index | 5.665 ns |
| `resolve_function` steady miss, owned-clone comparator | 11.536 ns |
| `resolve_function` steady miss, retained borrowed index | 4.886 ns |
| `resolve_function` lazy first hit, owned-clone comparator | 3.873 us |
| `resolve_function` lazy first hit, retained borrowed index | 4.914 us |

The IR comparator is built into `function_resolution`: it reconstructs the
former owned `(name, arity)` query and standard `FxHashMap` lookup against the
same 256-entry module. The retained borrowed `resolve_function` index is 56%
faster on a steady hit and 58% faster on a steady miss. Its 27% slower lazy
build is paid once and does not justify trading away the steady lookup. This
benchmark does not call `function_at_ip` and supplies no measurement for its
separate entry-IP index.

The BIF registry shape explains the three miss costs. A hit hashes module,
function, and arity. A registered-module miss stops after the function hash.
An ordinary-module miss stops after the module hash. All use borrowed names
and allocate nothing.

## Opportunity decision

The retained BIF allocation removal already moved an external-call-bound loop
by 16.4% retired instructions. A separate train packet combined the
`function_at_ip` entry-IP index with borrowing the callee name at the JIT hook
and moved the local-call-dense `io_lib:format` row by 5.6%. The current IR
probe measures neither of those changes, cannot apportion their integrated
gain, and does not close their frontier. It asks only whether the older
`resolve_function` name-and-arity index contains another material packet.

The [performance plan](../../plans/otp-performance-gap-closure.md) normally
requires either 5% full-row improvement or 20% owner-local improvement with a
credible path to at least 2% integrated impact. No remaining index-local
candidate meets that bar:

- collapsing the nested BIF index can remove at most part of a single-digit
  nanosecond lookup and would give up allocation-free borrowed probes;
- caching ordinary-module misses or bypassing the complete call funnel needs
  an interpreter or native-boundary consumer, so it is not a registry-local
  change; and
- the measured `resolve_function` steady work is already about 5 ns, with no
  remaining name-and-arity candidate that predicts material integrated work.

The exact call funnel remains eligible when integrated counters select it.
The intercept chain and JIT-hook motivation are expiring runtime authorities,
not targets for another local shortcut. The unmeasured entry-IP index remains
open to a future counter-selected audit rather than inheriting this rejection.
The next independent compiler lane is therefore the scaled EEx and Plug
attribution already named in the performance plan, not another registry or
name-and-arity resolver microbenchmark.

## Reproduction

```console
cargo bench -p dreamvm-bif-erlang --bench bif_dispatch -- lookup_
cargo bench -p dreamvm-ir --bench function_resolution
```

The BIF benchmark asserts that both miss fixtures remain misses before timing
them. These changes affect benchmark and maintainer documentation only; BEAM
behavior is unchanged.
