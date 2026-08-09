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
  calls.
- **Not the resumable higher-order BIF path.** `lists:foldl/3` and
  `lists:map/2` over 2 000 elements carrying a shared-DAG accumulator run in
  ~1 ms on DREAM.

## Where it is

`perf` puts 53-57% of cycles in `dreamvm_term::tagged::deep_copy_word`, plus
9% in `boxed_alloc` and 7% in `copy_child_word` -- about three quarters of
the profile in the term deep-copy family, while RSS climbs without bound.

`copy_tree_word`, which `deep_copy_word` delegates to, carries no forwarding
or visited map, so a term graph with sharing is unfolded into a tree. That is
correct for a message send (OTP's `copy_struct` does the same) and wrong for
anything that is supposed to preserve sharing.

The caller is still open. `perf` cannot unwind out of the copy loop because
the release profile has no frame pointers, and the Erlang-level trace shows
no BIF traffic to attribute it to. Pinning it needs a rebuild with either
`dreamvm-term/test-observability` (whose `record_copied_word` counters
already exist for this) or `-C force-frame-pointer=yes`.

## A second, smaller finding

`erts_debug:size/1` is not sharing-aware on DREAM. For the 26-deep shared DAG
`mk(N) -> X = mk(N-1), {X, X}`, C BEAM reports `flat_size` 201 326 589 and
`size` **78**; DREAM reports 201 326 589 for both. That is its own parity
bug, and it also means `erts_debug:size/1` cannot be used to measure sharing
on DREAM -- which is why the sharing questions above were settled with real
memory and heap-word measurements instead.
