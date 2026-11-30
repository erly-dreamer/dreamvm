%% soak_gc_churn.erl -- heap allocation + discard GC-stress soak.
%%
%% PURPOSE
%%   Repeatedly build and discard large heap structures (lists, maps, and
%%   binaries) inside one long-lived process, forcing many minor and major
%%   collections.  This is the workload that exercises the C4 copying
%%   collector + arena lifetime (the C15 use-after-free class lives here):
%%   each round allocates far more than the young generation, so the GC must
%%   evacuate live data and reclaim the discarded structures every round.
%%
%%   Correctness invariants checked in-fixture:
%%     * data integrity across GC: every structure is summed/folded AFTER it
%%       is fully built, so a GC that corrupts or drops live data produces a
%%       wrong checksum (deterministic anchor),
%%     * minor_gcs strictly increased over the run (GC actually fired),
%%     * the process survives the churn (no abort / arena UAF).
%%
%% API (via `dream run`):
%%   soak_gc_churn:run(Rounds, Size) -> {ok, Checksum, GcDelta}
%%     For `Rounds` rounds build a Size-element list, a Size-entry map, and a
%%     Size-byte binary, fold each to a value, discard them.  Returns the
%%     accumulated checksum and the minor_gcs delta (before vs after).
-module(soak_gc_churn).
-export([run/2, get_minor/1]).

run(Rounds, Size) when Rounds > 0, Size > 0 ->
    Self = self(),
    GcBefore = minor_gcs(Self),
    Checksum = churn(Rounds, Size, 0),
    GcAfter = minor_gcs(Self),
    {ok, Checksum, GcAfter - GcBefore}.

churn(0, _Size, Acc) ->
    Acc;
churn(R, Size, Acc) when R > 0 ->
    %% Build a large list and sum it (forces the whole list live at once).
    L = lists:seq(1, Size),
    SumL = lists:sum(L),
    %% Build a large map and sum its values via maps:values/1 (native BIF)
    %% and lists:sum/1, so the workload runs on the minimal headless
    %% `dream run` path without OTP stdlib auto-load (maps:fold/3 is the
    %% Erlang-level maps.beam body that needs the OTP module loaded).
    M = build_map(Size, #{}),
    SumM = lists:sum(maps:values(M)),
    %% Build a large binary and sum its bytes (binary stays live during fold).
    B = build_bin(Size, <<>>),
    SumB = sum_bytes(B, 0),
    %% Discard L, M, B (they go out of scope on the next recursion) and carry
    %% only the scalar checksum forward -- so the round's heap is collectable.
    churn(R - 1, Size, Acc + SumL + SumM + SumB).

build_map(0, M) ->
    M;
build_map(K, M) when K > 0 ->
    build_map(K - 1, maps:put(K, K * 2, M)).

%% Build a Size-byte binary by appending bytes (Size mod 256).
build_bin(0, B) ->
    B;
build_bin(N, B) when N > 0 ->
    Byte = N rem 256,
    build_bin(N - 1, <<B/binary, Byte>>).

sum_bytes(<<>>, Acc) ->
    Acc;
sum_bytes(<<Byte, Rest/binary>>, Acc) ->
    sum_bytes(Rest, Acc + Byte).

minor_gcs(Pid) ->
    {garbage_collection, Info} = process_info(Pid, garbage_collection),
    get_minor(Info).

get_minor([]) -> erlang:error(minor_gcs_missing);
get_minor([{minor_gcs, N} | _]) -> N;
get_minor([_ | Rest]) -> get_minor(Rest).
