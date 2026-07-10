%% gc_promote.erl -- #65 to-space-scan quadratic trigger.
%%
%% Build a live list of N cells tail-recursively. The accumulator stays live
%% across every minor GC that allocating N cells triggers, so the live prefix is
%% repeatedly promoted into an ever-larger OLD region. Each minor GC's to-space
%% scan derives the promoted delta cells via cell_at(scan_idx), which walks the
%% slab list from the front -- O(delta * old_slabs) per GC, quadratic in N as the
%% old region grows. `length/1` keeps the whole list live (no dead-code elision);
%% minimal per-cell compute (cons + decrement) isolates the GC scan cost.
-module(gc_promote).
-export([run/1]).

run(N) ->
    L = build(N, []),
    length(L).

build(0, Acc) -> Acc;
build(K, Acc) -> build(K - 1, [K | Acc]).
