%% bif_reduction_cost.erl -- K3 Gap B differential probe: size-proportional
%% BIF reduction costs.
%%
%% Purpose: pin that DREAM charges reductions PROPORTIONAL to the input size of
%% the size-proportional BIFs (`length/1`, `++/2`, `binary_to_list/1`,
%% `list_to_binary/1`) rather than a flat constant. Two observable properties,
%% matched against C BEAM by SHAPE (slope + yield), not exact integers (the
%% reduction-cost-model decision: `process_info(reductions)` is undocumented and
%% version-unstable, so tolerance-band + monotonicity, never equality).
%%
%% API:
%%   slope/0 -> {LengthSmall, LengthLarge, AppendSmall, AppendLarge,
%%               B2lSmall, B2lLarge, L2bSmall, L2bLarge}
%%     Each pair is the `process_info(reductions)` delta for the same BIF over a
%%     SMALL input and a LARGE input (10x). For a size-proportional charge the
%%     LARGE delta must exceed the SMALL delta by a clear margin (growth ~ slope).
%%     For the OLD flat-cost code the two deltas were ~equal (slope ~0) -- this is
%%     the failing-test-first signal.
%%
%%   interleave/0 -> {Result, MarkersSeen}
%%     A parent runs a long loop of proportional BIF calls while a sibling sends
%%     `tick` markers in a tight loop. The proportional charge drives `fcalls`
%%     negative sooner, so the parent yields more often and the sibling
%%     interleaves -- MarkersSeen > 0. With flat cost the loop monopolised the
%%     slot far longer (fewer/no markers). Pins the *yielding behaviour* that is
%%     the BEAM-compat must-fix.
%%
%% OTP divisors (verified against OTP 29.0.1 source, cited at each DREAM BIF):
%%   length/1        -- n/16  (erl_bif_guard.c:311)
%%   ++/2, append/2  -- n/32  (erl_bif_lists.c:62,75, ELEMENTS_PER_RED)
%%   binary_to_list  -- n/256 (binary.c:182,218, ERTS_B2L_BYTES_PER_REDUCTION)
%%   list_to_binary  -- n/8   (erl_iolist.c:76,251, IOLIST_SIZE_YIELDS_PER_RED)
%%
%% Only uses instructions / BIFs already supported by dreamvm-interp:
%%   lists:seq/2, lists:reverse/1, length/1, ++/2, binary_to_list/1,
%%   list_to_binary/1, process_info/2, integer arithmetic, spawn, send/receive.
%%
%% OTP version: 29.0.1.
-module(bif_reduction_cost).
-export([slope/0, interleave/0, slope_trapping/0]).

%% Sizes chosen large enough that the proportional charge dominates the loop's
%% own per-iteration baseline reductions, so the slope is unambiguous, but small
%% enough to stay a fast unit test. The LARGE input is 10x the SMALL one.
-define(SMALL, 1000).
-define(LARGE, 10000).
-define(REPEAT, 30).

slope() ->
    SmallList = lists:seq(1, ?SMALL),
    LargeList = lists:seq(1, ?LARGE),
    %% list_to_binary / binary_to_list inputs must be byte-valued (0..255), so
    %% use a duplicated-byte list rather than lists:seq (which exceeds 255).
    SmallBytes = lists:duplicate(?SMALL, 65),
    LargeBytes = lists:duplicate(?LARGE, 65),
    SmallBin = list_to_binary(SmallBytes),
    LargeBin = list_to_binary(LargeBytes),
    {
        reds(fun() -> loop_length(?REPEAT, SmallList) end),
        reds(fun() -> loop_length(?REPEAT, LargeList) end),
        reds(fun() -> loop_append(?REPEAT, SmallList) end),
        reds(fun() -> loop_append(?REPEAT, LargeList) end),
        reds(fun() -> loop_b2l(?REPEAT, SmallBin) end),
        reds(fun() -> loop_b2l(?REPEAT, LargeBin) end),
        reds(fun() -> loop_l2b(?REPEAT, SmallBytes) end),
        reds(fun() -> loop_l2b(?REPEAT, LargeBytes) end)
    }.

%% Measure the process_info(reductions) delta across running Fun once.
%%
%% `process_info(self(), reductions)` reflects the live count -- the cumulative
%% slot-folded counter plus the in-flight spend of the current slot -- matching
%% OTP's `rp->reds + erts_current_reductions(c_p, rp)`. So the before/after
%% bracket captures exactly the reductions Fun charged, with no yield needed.
reds(Fun) ->
    Pid = self(),
    {reductions, Before} = process_info(Pid, reductions),
    _ = Fun(),
    {reductions, After} = process_info(Pid, reductions),
    After - Before.

loop_length(0, _L) -> ok;
loop_length(N, L) when N > 0 ->
    _ = length(L),
    loop_length(N - 1, L).

%% `++` over the left list (the cost driver) with a trivial right operand.
loop_append(0, _L) -> ok;
loop_append(N, L) when N > 0 ->
    _ = L ++ [done],
    loop_append(N - 1, L).

loop_b2l(0, _B) -> ok;
loop_b2l(N, B) when N > 0 ->
    _ = binary_to_list(B),
    loop_b2l(N - 1, B).

loop_l2b(0, _L) -> ok;
loop_l2b(N, L) when N > 0 ->
    _ = list_to_binary(L),
    loop_l2b(N - 1, L).

%% Interleaving: the parent runs a loop of proportional-BIF calls over a large
%% list while a sibling spams `tick`. The proportional charge makes the parent
%% yield more often, so the sibling's markers reach the parent mailbox before
%% the loop finishes. Returns {Result, MarkersSeen}; MarkersSeen > 0 is the pin.
interleave() ->
    Parent = self(),
    Sib = spawn(fun() -> sib_loop(Parent) end),
    Big = lists:seq(1, ?LARGE),
    Result = drive(?REPEAT, Big, 0),
    Sib ! {stop, self()},
    receive
        stopped -> ok
    end,
    Markers = drain_markers(0),
    {Result, Markers}.

%% Each iteration does real proportional work (length + ++), accumulating a
%% checksum so the loop cannot be optimised away.
drive(0, _Big, Acc) -> Acc;
drive(N, Big, Acc) when N > 0 ->
    Len = length(Big),
    Concat = Big ++ [N],
    drive(N - 1, Big, Acc + Len + length(Concat)).

sib_loop(Parent) ->
    receive
        {stop, From} ->
            From ! stopped,
            ok
    after 0 ->
        Parent ! tick,
        sib_loop(Parent)
    end.

drain_markers(N) ->
    receive
        tick -> drain_markers(N + 1)
    after 0 ->
        N
    end.

%% slope_trapping/0 -- the second tranche of classically-trapping BIFs the
%% yield/reduction sweep converted from flat to size-proportional cost
%% (`lists:reverse/1`, `lists:member/2`, `--`/`lists:subtract/2`,
%% `maps:from_list/1`, `maps:keys/1`, `maps:values/1`). Same SLOPE contract as
%% slope/0: each pair is the `process_info(reductions)` delta over a SMALL then
%% a LARGE (10x) input; a proportional charge makes LARGE materially exceed
%% SMALL, a flat charge keeps them ~equal (the failing-test-first signal).
%%
%% OTP divisors (verified against OTP 29.0 source, cited at each DREAM BIF):
%%   lists:reverse/1   -- n/40  (erl_bif_lists.c:1147, CELLS_PER_RED)
%%   lists:member/2    -- n/16  (erl_bif_lists.c:1115, 16*reds_left)
%%   '--'/2, subtract  -- n/32  (erl_bif_lists.c:574, ELEMENTS_PER_RED)
%%   maps:from_list/1  -- n/40  (erl_map.c:606, ycf iterations_per_red)
%%   maps:keys/1       -- n/15  (erl_map.c:1242, ycf iterations_per_red)
%%   maps:values/1     -- n/15  (erl_map.c:2299, ycf iterations_per_red)
%%
%% OTP 29.0 reference deltas (REPEAT=30; captured live, NOT asserted equal):
%%   reverse:   small ~4503   large ~22221  (ratio ~4.9)
%%   member:    small ~1954   large ~18814  (ratio ~9.6)
%%   '--':      small ~3074   large ~38802  (ratio ~12.6)
%%   from_list: small ~20428  large ~241392 (ratio ~11.8)
%%   keys:      small ~2214   large ~21586  (ratio ~9.8)
%%   values:    small ~2044   large ~21232  (ratio ~10.4)
slope_trapping() ->
    SmallList = lists:seq(1, ?SMALL),
    LargeList = lists:seq(1, ?LARGE),
    SmallPairs = [{X, X} || X <- SmallList],
    LargePairs = [{X, X} || X <- LargeList],
    SmallMap = maps:from_list(SmallPairs),
    LargeMap = maps:from_list(LargePairs),
    {
        reds(fun() -> loop_reverse(?REPEAT, SmallList) end),
        reds(fun() -> loop_reverse(?REPEAT, LargeList) end),
        reds(fun() -> loop_member(?REPEAT, SmallList) end),
        reds(fun() -> loop_member(?REPEAT, LargeList) end),
        reds(fun() -> loop_subtract(?REPEAT, SmallList) end),
        reds(fun() -> loop_subtract(?REPEAT, LargeList) end),
        reds(fun() -> loop_from_list(?REPEAT, SmallPairs) end),
        reds(fun() -> loop_from_list(?REPEAT, LargePairs) end),
        reds(fun() -> loop_keys(?REPEAT, SmallMap) end),
        reds(fun() -> loop_keys(?REPEAT, LargeMap) end),
        reds(fun() -> loop_values(?REPEAT, SmallMap) end),
        reds(fun() -> loop_values(?REPEAT, LargeMap) end)
    }.

loop_reverse(0, _L) -> ok;
loop_reverse(N, L) when N > 0 ->
    _ = lists:reverse(L),
    loop_reverse(N - 1, L).

%% Search for an absent element so the scan is forced to walk the whole list
%% (a short-circuit hit would not exercise the size-proportional cost).
loop_member(0, _L) -> ok;
loop_member(N, L) when N > 0 ->
    _ = lists:member(-1, L),
    loop_member(N - 1, L).

%% `L -- [done]`: the left list is the cost driver (the n/32 length-walk).
loop_subtract(0, _L) -> ok;
loop_subtract(N, L) when N > 0 ->
    _ = L -- [done],
    loop_subtract(N - 1, L).

loop_from_list(0, _P) -> ok;
loop_from_list(N, P) when N > 0 ->
    _ = maps:from_list(P),
    loop_from_list(N - 1, P).

loop_keys(0, _M) -> ok;
loop_keys(N, M) when N > 0 ->
    _ = maps:keys(M),
    loop_keys(N - 1, M).

loop_values(0, _M) -> ok;
loop_values(N, M) when N > 0 ->
    _ = maps:values(M),
    loop_values(N - 1, M).
