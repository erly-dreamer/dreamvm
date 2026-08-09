# `inline` term-copy blow-up — minimal reproducer

`inline_blowup.erl` is a reduced `gleam_stdlib` module. Compiling it makes
DREAM allocate without bound; C BEAM compiles it in a quarter of a second.

```
$ erlc inline_blowup.erl                       # C BEAM: ~0.25 s
$ dreamvm erl -noshell -eval \
    'compile:file("inline_blowup.erl",[{outdir,"/tmp"}]), halt(0).'
                                               # DREAM: RSS past 56 GB, no end
```

Delete `inline` from the `-compile([...])` attribute on line 2 and DREAM
compiles the same module in **535 ms**. That one option is the whole trigger.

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

## What it is not

Measured, so that none of these get re-investigated:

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

## Where it is

`maps:put/3` into a map large enough to be a HAMT, when the value is a term
with internal sharing.

`hamt_put_sharing.erl` beside this file is the whole thing without a compiler
in sight:

```erlang
mk(0) -> [];
mk(N) -> X = mk(N-1), {X, X}.        % 20 cells as a DAG, 2^20 as a tree

lists:foldl(fun(I, M) -> maps:put(I rem 8, Big, M) end, #{}, lists:seq(1,200)).
lists:foldl(fun(I, M) -> maps:put(I,      Big, M) end, #{}, lists:seq(1,200)).
```

| | C BEAM | DREAM |
|---|---|---|
| 200 puts, `<= 32` keys (flat map) | 0 ms | 0 ms |
| 200 puts, `> 32` keys (HAMT map)  | 0 ms | out of memory |

`perf --call-graph lbr` on the failing compile resolves the chain exactly,
and it is not GC:

```
op_call_ext -> dispatch_bif -> maps_put_shim -> map_put_persistent
  |-- 38.9%  Term::map_from_preserved_pairs -> imbl HashMap::from_iter
  |            -> Term::copy_into -> deep_copy_word
  `-- 18.9%  OffHeapTerm::detach -> deep_copy_word
```

DREAM keeps HAMT interiors off-heap, so `maps:put` on a HAMT detaches the key
and the value -- a deep copy -- on every insert, and promotion across the
32-entry flat-map boundary copies every surviving entry as well. `copy_tree_word`,
which the detach ends in, carries no forwarding or visited map, so each of
those copies unfolds a shared graph into a tree. A value that is a compact DAG
therefore costs its *tree* size, once per put. OTP stores a pointer and copies
nothing.

That is why `inline` is the trigger: `cerl_inline` is the one compiler pass
that keeps Core Erlang subtrees -- which are heavily shared -- as map values.

The fix is not in the map BIF. `maps:put` is doing what the representation
tells it to; the sharing loss is in the detach copy, which is term storage and
belongs with the runtime architecture program. Note that losing sharing on a
*message send* is correct and matches OTP's `copy_struct` -- it is only wrong
where the copy is an internal storage move, as it is here.

## A second, smaller finding

`erts_debug:size/1` is not sharing-aware on DREAM. For the 26-deep shared DAG
`mk(N) -> X = mk(N-1), {X, X}`, C BEAM reports `flat_size` 201 326 589 and
`size` **78**; DREAM reports 201 326 589 for both. That is its own parity
bug, and it also means `erts_debug:size/1` cannot be used to measure sharing
on DREAM -- which is why the sharing questions above were settled with real
memory and heap-word measurements instead.
