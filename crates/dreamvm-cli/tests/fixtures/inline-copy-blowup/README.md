# `inline` term-copy blow-up — regression fixtures

Two fixtures for one defect, now fixed and kept as the regression gate.

`hamt_put_sharing.erl` is the narrow statement of it, with no compiler
involved:

```erlang
mk(0) -> [];
mk(N) -> X = mk(N-1), {X, X}.        % 20 cells as a DAG, 2^20 as a tree

lists:foldl(fun(I, M) -> maps:put(I rem 8, Big, M) end, #{}, lists:seq(1,200)).
lists:foldl(fun(I, M) -> maps:put(I,      Big, M) end, #{}, lists:seq(1,200)).
```

`inline_blowup.erl` is how it was found in the wild: a reduced `gleam_stdlib`
module that DREAM could not compile at all.

| | C BEAM | DREAM before | DREAM after |
|---|---|---|---|
| 200 `maps:put`, `<= 32` keys (flat map) | 0 ms | 0 ms | 0 ms |
| 200 `maps:put`, `> 32` keys (HAMT map) | 0 ms | out of memory | 1 ms |
| compile `inline_blowup.erl` | 230 ms | 56 GB RSS, no end | 597 ms |
| compile the unreduced `gleam@dynamic@decode.erl` | 230 ms | 56 GB RSS, no end | 1 238 ms |

## The defect

DREAM keeps HAMT interiors off-heap, so `maps:put/3` on a map past the
32-entry flat-map boundary detaches — deep-copies — the key and the value on
every insert, and promotion across that boundary copies every surviving entry
too. The copy carried no sharing memo, so each one unfolded a shared graph
into a tree: a value that was a compact DAG cost its TREE size, once per put.
OTP stores a pointer and copies nothing.

`perf --call-graph lbr` is what resolved it — neither frame-pointer nor DWARF
unwinding could get out of the copy loop:

```
op_call_ext -> dispatch_bif -> maps_put_shim -> map_put_persistent
  |-- 38.9%  Term::map_from_preserved_pairs -> imbl HashMap::from_iter
  |            -> Term::copy_into -> deep_copy_word
  `-- 18.9%  OffHeapTerm::detach -> deep_copy_word
```

`inline` was the trigger rather than module size because `cerl_inline` is the
one compiler pass that keeps Core Erlang subtrees — which are heavily shared —
as map values. Nothing about Gleam is special; Gleam emits `inline` on every
module it generates, and 19 of the 20 in `gleam_stdlib` carry it.

## The fix

`copy_tree_word` memoises source word -> copy, so a node reachable by several
paths is copied once. A memo hit goes through `clone_word`, which bumps a
boxed word's Rc/Arc and word-copies an arena cons — the same thing ordinary
sharing-producing Erlang (`X = f(), {X, X}`) already does, so the collector
sees nothing it did not already handle.

The memo stays off until a copy has visited 64 nodes. Nearly every copy is a
message send of a handful of cells, where a hash insert per node would be pure
overhead and no graph is large enough to matter; a large graph crosses the
threshold within the first few levels and collapses from there.

This makes DREAM preserve sharing where OTP loses it, which is a deliberate,
memory-favourable deviation recorded in `otp-parity-gaps.md`.

## Provenance

Reduced by delta-debugging from `gleam_stdlib` 1.0.5's
`gleam@dynamic@decode.erl` (40 180 bytes, 32 functions) against OTP 29.0.5.
26 of the 32 functions are stubbed to `erlang:error(stubbed)`; the six that
remain are the mutually recursive group `run`, `one_of`,
`path_segment_to_string`, `push_path`, `index`, `optionally_at`. Every
reduction step was checked in both directions: the candidate must still
compile cleanly on C BEAM *and* still blow up on DREAM.

`inline` is not exotic. Gleam emits it on every module it generates: 19 of
the 20 modules in `gleam_stdlib` carry it, and this is the only one that
blows up, so the trigger is `inline` **plus** a call graph the inliner works
hard on -- not `inline` alone.

## What it was not

Measured while narrowing it down, and kept because each one is a
plausible-sounding cause that is now ruled out:

- **Not compiler throughput.** The largest module in the same package,
  `gleam@list.erl` (77 KB), compiles on DREAM in 2 954 ms against C BEAM's
  260 ms. Roughly 10x, which is slow but bounded. This module never finishes.
- **Not a deadlock.** The calling process sits in `compile:do_compile/2`
  `waiting` on its worker, gaining ~11 reductions in 20 s; the worker holds
  one core at 100%.
- **Not cross-scheduler migration.** Reproduces identically at `+S 1`.
- **Not lost sharing in GC.** A 20-deep shared DAG held across six forced
  `erlang:garbage_collect/0` calls keeps a flat 1 598-word heap.
- **Not ETS, `setelement/3` or the process dictionary.** Tracing those
  globally with `set_on_spawn` records no calls at all before DREAM runs out
  of memory. For scale, C BEAM's *entire* compile of this module makes 368
  `ets:insert/2`, 137 `ets:update_counter/3` and 108 `erlang:setelement/3`
  calls. (`maps` was not in that trace set, which is why it took a call graph
  to find.)
- **Not the resumable higher-order BIF path.** `lists:foldl/3` and
  `lists:map/2` over 2 000 elements carrying a shared-DAG accumulator run in
  ~1 ms on DREAM.

## A finding still open

`erts_debug:size/1` is not sharing-aware on DREAM, and after this fix that
matters more rather than less: terms now really are shared where the BIF still
reports a flat size. For the 26-deep shared DAG
`mk(N) -> X = mk(N-1), {X, X}`, C BEAM reports `flat_size` 201 326 589 and
`size` **78**; DREAM reports 201 326 589 for both. That is its own parity
bug, and it also means `erts_debug:size/1` cannot be used to measure sharing
on DREAM -- which is why the sharing questions above were settled with real
memory and heap-word measurements instead.
