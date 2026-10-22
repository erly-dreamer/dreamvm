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
-export([slope/0, interleave/0, slope_trapping/0, slope_deep/0,
         subtract_interleave/2, subtract_tail/2, subtract_catch/2,
         erlang_subtract_oracle/0, erlang_subtract_tail/2,
         reverse_interleave/1, reverse_tail/1, reverse_catch/1,
         argument_pin_oracle/0,
         seq_interleave/3, seq_tail/3,
         suffix_interleave/2, suffix_tail/2, suffix_catch/2,
         keyfind_interleave/2, keyfind_tail/2, keyfind_catch/2,
         keymember_interleave/2, keymember_tail/2, keymember_catch/2,
         keysearch_interleave/2, keysearch_tail/2, keysearch_catch/2,
         member_interleave/1, member_tail/2, member_catch/2,
         binary_to_list_interleave/1, binary_to_list_tail/1,
         binary_to_list_catch/1,
         common_prefix_interleave/1, common_suffix_tail/1,
         binary_join_interleave/2, binary_join_tail/2,
         binary_join_catch/2,
         crc32_interleave/1, crc32_tail/1, crc32_catch/1, crc32_oracle/0,
         jiffy_encode_interleave/1, jiffy_encode_tail/1,
         jiffy_encode_catch/1, jiffy_encode_spawn_catch/1,
         jiffy_decode_interleave/1, jiffy_decode_tail/1,
         jiffy_decode_catch/1, jiffy_decode_spawn_catch/1]).

%% Sizes chosen large enough that the proportional charge dominates the loop's
%% own per-iteration baseline reductions, so the slope is unambiguous, but small
%% enough to stay a fast unit test. The LARGE input is 10x the SMALL one.
-define(SMALL, 1000).
-define(LARGE, 10000).
-define(REPEAT, 30).

%% Inputs are built before the brackets. Each bracket runs in a fresh owner
%% so prior result garbage and source-payload build charges cannot skew the
%% next comparison, matching slope_trapping/0 below.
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
        reds_fresh(fun() -> loop_length(?REPEAT, SmallList) end),
        reds_fresh(fun() -> loop_length(?REPEAT, LargeList) end),
        reds_fresh(fun() -> loop_append(?REPEAT, SmallList) end),
        reds_fresh(fun() -> loop_append(?REPEAT, LargeList) end),
        reds_fresh(fun() -> loop_b2l(?REPEAT, SmallBin) end),
        reds_fresh(fun() -> loop_b2l(?REPEAT, LargeBin) end),
        reds_fresh(fun() -> loop_l2b(?REPEAT, SmallBytes) end),
        reds_fresh(fun() -> loop_l2b(?REPEAT, LargeBytes) end)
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

%% Exercise erlang:binary_to_list/1 beyond OTP's first continuation chunk while
%% a sibling remains runnable. Binary contents cannot cause a late error: OTP
%% validates byte alignment before allocating continuation state, so catch/1
%% pins that up-front badarg shape separately.
binary_to_list_interleave(Bin) ->
    Parent = self(),
    Sib = spawn(fun() -> sib_loop(Parent) end),
    Result = binary_to_list(Bin),
    Sib ! {stop, self()},
    receive
        stopped -> ok
    end,
    {hd(Result), lists:last(Result), drain_markers(0)}.

binary_to_list_tail(Bin) ->
    binary_to_list(Bin).

binary_to_list_catch(Arg) ->
    try binary_to_list(Arg) of
        _ -> unexpected_success
    catch
        error:badarg -> caught
    end.

%% OTP compares common binary prefixes and suffixes through a trapping loop
%% budgeted in bit-work units. These probes cross that boundary through real
%% bytecode, prove sibling progress, and retain the direction-specific result.
common_prefix_interleave(Binaries) ->
    Parent = self(),
    Sib = spawn(fun() -> sib_loop(Parent) end),
    Result = binary:longest_common_prefix(Binaries),
    Sib ! {stop, self()},
    receive
        stopped -> ok
    end,
    {Result, drain_markers(0)}.

common_suffix_tail(Binaries) ->
    binary:longest_common_suffix(Binaries).

binary_join_interleave(Binaries, Separator) ->
    Parent = self(),
    Sib = spawn(fun() -> sib_loop(Parent) end),
    Result = binary:join(Binaries, Separator),
    Sib ! {stop, self()},
    receive
        stopped -> ok
    end,
    {Result, drain_markers(0)}.

binary_join_tail(Binaries, Separator) ->
    binary:join(Binaries, Separator).

binary_join_catch(Binaries, Separator) ->
    try binary:join(Binaries, Separator) of
        _ -> unexpected_success
    catch
        error:badarg -> caught
    end.

%% The real OTP suffix wrapper validates lengths and selects the tail.
%% These probes cover bounded primitive and BEAM recursion progress while a
%% sibling runs, plus the late improper-list error.
suffix_interleave(Suffix, List) ->
    Parent = self(),
    Sib = spawn(fun() -> sib_loop(Parent) end),
    Result = lists:suffix(Suffix, List),
    Sib ! {stop, self()},
    receive
        stopped -> ok
    end,
    {Result, drain_markers(0)}.

suffix_tail(Suffix, List) ->
    lists:suffix(Suffix, List).

suffix_catch(Suffix, List) ->
    try lists:suffix(Suffix, List) of
        _ -> unexpected_success
    catch
        error:badarg -> caught
    end.

%% CRC32 follows OTP's 10-bytes-per-reduction, 40,000-byte scheduler slice.
%% These probes prove the checksum continuation resumes through ordinary call
%% and tail positions, permits a sibling to run, and raises a late malformed
%% iodata tail only after its preceding full binary slice.
crc32_interleave(Data) ->
    Parent = self(),
    Sib = spawn(fun() -> sib_loop(Parent) end),
    Result = erlang:crc32(Data),
    Sib ! {stop, self()},
    receive
        stopped -> ok
    end,
    {Result, drain_markers(0)}.

crc32_tail(Data) ->
    erlang:crc32(Data).

crc32_catch(Data) ->
    try erlang:crc32(Data) of
        _ -> unexpected_success
    catch
        error:badarg -> caught
    end.

%% A deterministic contract projection run unchanged on pinned C BEAM and
%% DREAM. The single-scheduler invocation also makes sibling progress evidence
%% that crc32/1 yielded before it returned.
crc32_oracle() ->
    Large = binary:copy(<<"x">>, 40017),
    {LargeCrc, Markers} = crc32_interleave(Large),
    {erlang:crc32(<<"abc">>),
     erlang:crc32([<<"a">>, [98], <<99>>]),
     erlang:crc32(16#12345678, [1, <<2, 3>>, 4]),
     crc32_catch([binary:copy(<<"x">>, 40000) | bad]),
     LargeCrc,
     Markers > 0}.

%% Exercise a multi-stage lists:subtract/2 miss while a sibling remains
%% runnable. The direct Rust test pins the first length-stage boundary and root
%% enumeration; this fixture proves installed validation/set/sweep state resumes
%% through real bytecode and permits sibling progress.
subtract_interleave(Lhs, Rhs) ->
    Parent = self(),
    Sib = spawn(fun() -> sib_loop(Parent) end),
    Result = lists:subtract(Lhs, Rhs),
    Sib ! {stop, self()},
    receive
        stopped -> ok
    end,
    {hd(Result), drain_markers(0)}.

%% Tail-position and late-error probes cross a subtract continuation boundary.
subtract_tail(Lhs, Rhs) ->
    lists:subtract(Lhs, Rhs).

subtract_catch(Lhs, Rhs) ->
    try lists:subtract(Lhs, Rhs) of
        _ -> unexpected_success
    catch
        error:badarg -> caught
    end.

%% These probes select erlang:subtract/2, not the independent native lists
%% provider above. Inputs and receiver copies precede each reduction bracket.
%% OTP 29.0.5 erl_bif_lists.c owns the threshold and phase-rounding laws.
erlang_subtract_tail(L, R) ->
    erlang:subtract(L, R).

erlang_subtract_oracle() ->
    Cases = [{lists:duplicate(16, x), lists:duplicate(33, y)},
             {lists:duplicate(17, x), lists:duplicate(16, y)},
             {lists:duplicate(17, x), lists:duplicate(17, y)},
             {lists:duplicate(33, x), lists:duplicate(33, y)},
             {lists:duplicate(33, x), lists:duplicate(17, x)},
             {lists:duplicate(33, x), [x]},
             {[1, 1.0, 1, 1.0], [1.0, 1]},
             {[x], [x, y | bad]},
             {[x | bad], []},
             {[], [x | bad]}],
    Receipts = [erlang_subtract_fresh(L, R) || {L, R} <- Cases],
    Tail = lists:duplicate(33, tail),
    {Receipts,
     erlang_subtract_same([keep, x | Tail], [x], 2),
     erlang_subtract_same([keep | lists:seq(1,17)] ++ Tail,
                         lists:seq(1,17), 18),
     erlang_subtract_compound()}.

%% Both spines select the large-operand regime. Independently inserted maps
%% cross the small-map boundary and occur inside exact compound keys. The
%% duplicated key has three source occurrences and only two removals, so the
%% expected result also pins first-occurrence multiplicity and source order.
erlang_subtract_compound() ->
    Insert = fun(I, M) -> M#{I => {I, <<I:16>>}} end,
    InnerA = lists:foldl(Insert, #{}, lists:seq(1,33)),
    InnerB = lists:foldl(Insert, #{}, lists:reverse(lists:seq(1,33))),
    KeyA = {InnerA, #{nested => [payload, {leaf, <<1:3>>}]}},
    KeyB = {InnerB, #{nested => [payload, {leaf, <<1:3>>}]}},
    Padding = lists:duplicate(12, filler),
    Left = [before, KeyA, {InnerA, 1}, KeyA, {InnerA, 1.0},
            after_removal, KeyA] ++ Padding,
    Right = [KeyB, KeyB, {InnerB, 1.0}] ++ lists:duplicate(14, absent),
    Expected = [before, {InnerA, 1}, after_removal, KeyA] ++ Padding,
    Result = erlang:subtract(Left, Right),
    {not erts_debug:same(InnerA, InnerB), InnerA =:= InnerB,
     Result =:= Expected}.

erlang_subtract_fresh(L, R) ->
    Parent = self(),
    Pid = spawn(fun() ->
        receive
            {Left, Right} ->
                {reductions, Before} = process_info(self(), reductions),
                Result = try erlang:subtract(Left, Right)
                         catch error:badarg -> badarg end,
                {reductions, After} = process_info(self(), reductions),
                Parent ! {self(), {After - Before, Result}}
        end
    end),
    Pid ! {L, R},
    receive {Pid, Receipt} -> Receipt end.

%% Inspect sharing inside the receiver. Exporting a mailbox snapshot would
%% copy its graph and could not establish identity in the process heap.
erlang_subtract_same(L, R, Skip) ->
    Parent = self(),
    Pid = spawn(fun() ->
        receive
            {Left, Right, PrefixLength} ->
                Suffix = lists:nthtail(PrefixLength, Left),
                Result = erlang:subtract(Left, Right),
                Parent ! {self(), erts_debug:same(tl(Result), Suffix)}
        end
    end),
    Pid ! {L, R, Skip},
    receive {Pid, Same} -> Same end.

%% Exercise a large lists:reverse/1 through the real scheduler while a sibling
%% remains runnable. The direct Rust continuation test separately pins that
%% reverse/1 itself yields; this fixture proves the installed input/accumulator
%% state resumes to completion and permits sibling progress.
reverse_interleave(List) ->
    Parent = self(),
    Sib = spawn(fun() -> sib_loop(Parent) end),
    Result = lists:reverse(List),
    Sib ! {stop, self()},
    receive
        stopped -> ok
    end,
    {hd(Result), drain_markers(0)}.

%% Tail-position and late-error probes cross a reverse continuation boundary.
reverse_tail(List) ->
    lists:reverse(List).

reverse_catch(List) ->
    try lists:reverse(List) of
        _ -> unexpected_success
    catch
        error:badarg -> caught
    end.

%% Pin the exact arguments retained in the synthetic exception frame for one
%% stateless BIF and one process-aware BIF. The selected scheduler constructs
%% both frames after the native body returns, so losing either lexical argument
%% before terminal settlement changes these observable stack heads.
argument_pin_oracle() ->
    {caught_top(fun() -> lists:reverse([a | b]) end),
     caught_top(fun() -> erlang:process_info(not_a_pid, status) end)}.

caught_top(Fun) ->
    try Fun() of
        Value -> {unexpected_success, Value}
    catch
        error:Reason:Stack ->
            [{Module, Function, Arguments, _} | _] = Stack,
            {Reason, {Module, Function, Arguments}}
    end.

%% Exercise lists:seq/3 beyond one native continuation slice. OTP's stdlib
%% implementation consumes four elements per recursive call; DREAM retains the
%% partial result and resumes the equivalent bounded work through BIF dispatch.
seq_interleave(First, Last, Inc) ->
    Parent = self(),
    Sib = spawn(fun() -> sib_loop(Parent) end),
    Result = lists:seq(First, Last, Inc),
    Sib ! {stop, self()},
    receive
        stopped -> ok
    end,
    {hd(Result), lists:last(Result), length(Result), drain_markers(0)}.

seq_tail(First, Last, Inc) ->
    lists:seq(First, Last, Inc).

%% Exercise a large lists:keyfind/3 miss through the real scheduler while a
%% sibling remains runnable. The direct Rust continuation test separately pins
%% that keyfind/3 yields with an unvisited tail; this fixture proves the
%% installed state resumes to completion and permits sibling progress.
keyfind_interleave(Key, List) ->
    Parent = self(),
    Sib = spawn(fun() -> sib_loop(Parent) end),
    Result = lists:keyfind(Key, 1, List),
    Sib ! {stop, self()},
    receive
        stopped -> ok
    end,
    {Result, drain_markers(0)}.

%% Tail-position and late-error probes cross several keyfind continuation
%% slices. They pin ordinary return and exception control flow at completion.
keyfind_tail(Key, List) ->
    lists:keyfind(Key, 1, List).

keyfind_catch(Key, List) ->
    try lists:keyfind(Key, 1, List) of
        _ -> unexpected_success
    catch
        error:badarg -> caught
    end.

%% Exercise a large lists:keymember/3 miss through the real scheduler while a
%% sibling remains runnable. The direct Rust continuation test separately pins
%% that keymember/3 yields with an unvisited tail; this fixture proves the
%% installed state resumes to completion and permits sibling progress.
keymember_interleave(Key, List) ->
    Parent = self(),
    Sib = spawn(fun() -> sib_loop(Parent) end),
    Result = lists:keymember(Key, 1, List),
    Sib ! {stop, self()},
    receive
        stopped -> ok
    end,
    {Result, drain_markers(0)}.

%% Tail-position and late-error probes cross several keymember continuation
%% slices. They pin first-match return and exception control flow at completion.
keymember_tail(Key, List) ->
    lists:keymember(Key, 1, List).

keymember_catch(Key, List) ->
    try lists:keymember(Key, 1, List) of
        _ -> unexpected_success
    catch
        error:badarg -> caught
    end.

%% Exercise a large lists:keysearch/3 miss through the real scheduler while a
%% sibling remains runnable. The direct Rust continuation test separately pins
%% that keysearch/3 yields with an unvisited tail; this fixture proves the
%% installed state resumes to completion and permits sibling progress.
keysearch_interleave(Key, List) ->
    Parent = self(),
    Sib = spawn(fun() -> sib_loop(Parent) end),
    Result = lists:keysearch(Key, 1, List),
    Sib ! {stop, self()},
    receive
        stopped -> ok
    end,
    {Result, drain_markers(0)}.

%% Tail-position and late-error probes cross several keysearch continuation
%% slices. They pin the wrapped first match and exception control flow.
keysearch_tail(Key, List) ->
    lists:keysearch(Key, 1, List).

keysearch_catch(Key, List) ->
    try lists:keysearch(Key, 1, List) of
        _ -> unexpected_success
    catch
        error:badarg -> caught
    end.

%% Exercise a large lists:member/2 miss through the real scheduler while a
%% sibling remains runnable. The direct Rust continuation test separately pins
%% that the BIF itself yields with an unvisited tail; this fixture proves that
%% installed state resumes to completion and permits sibling progress.
member_interleave(List) ->
    Parent = self(),
    Sib = spawn(fun() -> sib_loop(Parent) end),
    false = lists:member(missing_member, List),
    Sib ! {stop, self()},
    receive
        stopped -> ok
    end,
    {false, drain_markers(0)}.

%% Tail-position and late-error probes cross several member continuation
%% slices. They pin ordinary return and exception control flow at completion.
member_tail(Elem, List) ->
    lists:member(Elem, List).

member_catch(Elem, List) ->
    try lists:member(Elem, List) of
        _ -> unexpected_success
    catch
        error:badarg -> caught
    end.

%% A single native encode must itself surrender the scheduler. Post-return
%% reduction debt is not enough: the sibling can only send `tick` before the
%% encode returns when jiffy's encoder keeps real resumable state between
%% scheduler turns. The one-byte strings make progress track the encoder's
%% outer work stack rather than one indivisible large-string copy.
jiffy_encode_interleave(Document) ->
    Parent = self(),
    Sib = spawn(fun() -> sib_loop(Parent) end),
    Encoded = jiffy:encode(Document, [{bytes_per_red, 1}]),
    Sib ! {stop, self()},
    receive
        stopped -> ok
    end,
    {byte_size(Encoded), drain_markers(0)}.

%% Top-level call_ext_only: the yielding continuation must eventually return
%% through the process-exit continuation rather than re-entering the call site.
jiffy_encode_tail(Document) ->
    jiffy:encode(Document, [{bytes_per_red, 1}]).

%% The invalid value is deliberately late in Document, after several slices.
%% Its exception must re-enter the ordinary try/catch unwind path.
jiffy_encode_catch(Document) ->
    try jiffy:encode(Document, [{bytes_per_red, 1}]) of
        _ -> unexpected_success
    catch
        error:_ -> caught
    end.

%% spawn(M, F, A) has a scheduler-side native-BIF entry shortcut because the
%% module's BEAM body is only a nif_error stub. A yielding result must become a
%% real child task, not be mistaken for a completed normal exit.
jiffy_encode_spawn_catch(Document) ->
    {Pid, Ref} = spawn_monitor(jiffy, encode,
                               [Document, [{bytes_per_red, 1}]]),
    receive
        {'DOWN', Ref, process, Pid, {{invalid_ejson, _}, _}} -> caught;
        {'DOWN', Ref, process, Pid, normal} -> premature_normal;
        {'DOWN', Ref, process, Pid, Reason} -> {unexpected, Reason}
    end.

%% Decode uses the same process-owned continuation seam as encode. Building the
%% binary in the Rust test keeps the setup from yielding before decode starts.
jiffy_decode_interleave(Json) ->
    Parent = self(),
    Sib = spawn(fun() -> sib_loop(Parent) end),
    Decoded = jiffy:decode(Json, [{bytes_per_red, 1}]),
    Sib ! {stop, self()},
    receive
        stopped -> ok
    end,
    {length(Decoded), drain_markers(0)}.

jiffy_decode_tail(Json) ->
    jiffy:decode(Json, [{bytes_per_red, 1}]).

jiffy_decode_catch(Json) ->
    try jiffy:decode(Json, [{bytes_per_red, 1}]) of
        _ -> unexpected_success
    catch
        error:{_, invalid_literal} -> caught
    end.

jiffy_decode_spawn_catch(Json) ->
    {Pid, Ref} = spawn_monitor(jiffy, decode,
                               [Json, [{bytes_per_red, 1}]]),
    receive
        {'DOWN', Ref, process, Pid, {{_, invalid_literal}, _}} -> caught;
        {'DOWN', Ref, process, Pid, normal} -> premature_normal;
        {'DOWN', Ref, process, Pid, Reason} -> {unexpected, Reason}
    end.

%% slope_trapping/0 -- size-proportional costs for trapping BIFs
%% (`lists:reverse/1`, `lists:member/2`, `--`/2,
%% `maps:from_list/1`, `maps:keys/1`, `maps:values/1`). Same SLOPE contract as
%% slope/0: each pair is the `process_info(reductions)` delta over a SMALL then
%% a LARGE (10x) input. Each measurement runs in a fresh process so heap growth
%% and garbage collections from an earlier sample cannot skew a later one.
%%
%% OTP divisors (verified against OTP 29.0 source, cited at each DREAM BIF):
%%   lists:reverse/1   -- n/40  (erl_bif_lists.c:1147, CELLS_PER_RED)
%%   lists:member/2    -- n/16  (erl_bif_lists.c:1115, 16*reds_left)
%%   '--'/2            -- n/32  (erl_bif_lists.c:574, ELEMENTS_PER_RED)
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
        reds_fresh(fun() -> loop_reverse(?REPEAT, SmallList) end),
        reds_fresh(fun() -> loop_reverse(?REPEAT, LargeList) end),
        reds_fresh(fun() -> loop_member(?REPEAT, SmallList) end),
        reds_fresh(fun() -> loop_member(?REPEAT, LargeList) end),
        reds_fresh(fun() -> loop_subtract(?REPEAT, SmallList) end),
        reds_fresh(fun() -> loop_subtract(?REPEAT, LargeList) end),
        reds_fresh(fun() -> loop_from_list(?REPEAT, SmallPairs) end),
        reds_fresh(fun() -> loop_from_list(?REPEAT, LargePairs) end),
        reds_fresh(fun() -> loop_keys(?REPEAT, SmallMap) end),
        reds_fresh(fun() -> loop_keys(?REPEAT, LargeMap) end),
        reds_fresh(fun() -> loop_values(?REPEAT, SmallMap) end),
        reds_fresh(fun() -> loop_values(?REPEAT, LargeMap) end)
    }.

reds_fresh(Fun) ->
    Parent = self(),
    Ref = make_ref(),
    {Child, Monitor} = spawn_monitor(fun() -> Parent ! {Ref, reds(Fun)} end),
    receive
        {Ref, Delta} ->
            demonitor(Monitor, [flush]),
            Delta;
        {'DOWN', Monitor, process, Child, Reason} ->
            erlang:error({measurement_failed, Reason})
    end.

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

%% slope_deep/0 -- the whole-term-walk BIFs whose cost is proportional to the
%% DEEP term size (total node count), not a top-level length: `phash2/1` and
%% `binary_to_term/1`. These were left flat by the earlier Gap-B tranches
%% because the `len(argN)` cost DSL measures only the outermost shape; this
%% tranche charges them post-hoc from the work the BIF body already does (the
%% hash / decode walk), so no second pre-dispatch walk of the term.
%%
%% Two contracts:
%%   * SLOPE -- a DEEPLY-NESTED term 10x larger charges materially more
%%     reductions (proportional to node count). A flat charge keeps the deltas
%%     ~equal (the failing-test-first signal). This is the bug `len(argN)`
%%     could not fix: it would charge flat (1) for a nested term.
%%   * `term_to_binary/1` is proportional too: OTP 29.0.5 bills it per term
%%     walked, so a 10x-larger deep term charges about 10x.
%%
%% Returns:
%%   {HashSmall, HashLarge,        %% phash2/1 over deep nested term, 10x
%%    B2tSmall,  B2tLarge,         %% binary_to_term/1 over a deep term, 10x
%%    T2bSmall,  T2bLarge}         %% term_to_binary/1 over a deep term, 10x
slope_deep() ->
    SmallDeep = deep_term(?SMALL),
    LargeDeep = deep_term(?LARGE),
    SmallBin = term_to_binary(SmallDeep),
    LargeBin = term_to_binary(LargeDeep),
    {
        reds(fun() -> loop_phash2(?REPEAT, SmallDeep) end),
        reds(fun() -> loop_phash2(?REPEAT, LargeDeep) end),
        reds(fun() -> loop_b2t(?REPEAT, SmallBin) end),
        reds(fun() -> loop_b2t(?REPEAT, LargeBin) end),
        reds(fun() -> loop_t2b(?REPEAT, SmallDeep) end),
        reds(fun() -> loop_t2b(?REPEAT, LargeDeep) end)
    }.

%% A shape whose TOP-LEVEL length is a constant 2 (a 2-tuple) but whose DEEP
%% node count scales with N: `{deep, [{K, K*K} || K <- 1..N]}`. The cost DSL
%% `len(argN)` measures only the outermost term -- it sees tuple arity 2,
%% independent of N -- so a `len`-based charge stays FLAT as N grows. Only a
%% deep walk (the one phash2/term_to_binary/binary_to_term already do) sees the
%% ~3N inner nodes. Depth stays a shallow 3 (tuple -> list -> pair), so building
%% and walking it does not stress the C-stack the way a 10000-deep nested chain
%% would. This is the precise shape that distinguishes a deep-size charge from
%% the top-level `len(argN)` the earlier tranches used.
deep_term(N) ->
    {deep, [{K, K * K} || K <- lists:seq(1, N)]}.

loop_phash2(0, _T) -> ok;
loop_phash2(N, T) when N > 0 ->
    _ = erlang:phash2(T),
    loop_phash2(N - 1, T).

loop_b2t(0, _B) -> ok;
loop_b2t(N, B) when N > 0 ->
    _ = erlang:binary_to_term(B),
    loop_b2t(N - 1, B).

loop_t2b(0, _T) -> ok;
loop_t2b(N, T) when N > 0 ->
    %% The result is consumed: erlc drops an unused term_to_binary/1 call.
    true = is_binary(erlang:term_to_binary(T)),
    loop_t2b(N - 1, T).
