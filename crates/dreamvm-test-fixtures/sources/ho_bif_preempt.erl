%% Real loaded OTP lists/maps callback semantics and scheduler interleaving.
%%
%% Zero-timeout receives complete inline and do not prove receive parking.
%% Callback cases check exact results for local closures and external funs.
%% The external update_with callback performs bounded work and observes a
%% sibling marker inside the call to prove scheduler preemption.
%% Exception cases retain exact class and reason checks.
%%
%% OTP version: 29.0.5.
-module(ho_bif_preempt).
-export([
    sort_receive_park/0,
    usort_receive_park/0,
    merge_receive_park/0,
    umerge_receive_park/0,
    filtermap_receive_park/0,
    zipwith_receive_park/0,
    zipwith3_receive_park/0,
    merge_with_receive_park/0,
    intersect_with_receive_park/0,
    iterator_fun_receive_park/0,
    update_with3_receive_park/0,
    update_with4_receive_park/0,
    update_with3_extfun_receive_park/0,
    interleave_sort/0,
    interleave_update_with/0,
    bump/1,
    spin/1,
    sort_comparator_raises/0,
    filtermap_callback_raises/0,
    filtermap_cons_gc_survives/1
]).

%% Zero-timeout receives complete inline. These cases check callback results,
%% not park-and-resume behavior.

sort_receive_park() ->
    lists:sort(fun(A, B) -> receive after 0 -> ok end, A =< B end, [5, 3, 1, 4, 2]).

usort_receive_park() ->
    lists:usort(fun(A, B) -> receive after 0 -> ok end, A =< B end, [3, 1, 2, 1, 3]).

merge_receive_park() ->
    lists:merge(fun(A, B) -> receive after 0 -> ok end, A =< B end, [1, 3, 5], [2, 4, 6]).

umerge_receive_park() ->
    lists:umerge(fun(A, B) -> receive after 0 -> ok end, A =< B end, [1, 2, 3], [2, 3, 4]).

filtermap_receive_park() ->
    lists:filtermap(
        fun(X) ->
            receive after 0 -> ok end,
            case X rem 2 of
                0 -> {true, X * 10};
                _ -> false
            end
        end,
        [1, 2, 3, 4, 5]
    ).

zipwith_receive_park() ->
    lists:zipwith(
        fun(X, Y) -> receive after 0 -> ok end, X + Y end,
        [1, 2, 3],
        [10, 20, 30]
    ).

zipwith3_receive_park() ->
    lists:zipwith3(
        fun(X, Y, Z) -> receive after 0 -> ok end, X + Y + Z end,
        [1, 2],
        [10, 20],
        [100, 200]
    ).

merge_with_receive_park() ->
    M = maps:merge_with(
        fun(_K, V1, V2) -> receive after 0 -> ok end, V1 + V2 end,
        #{1 => 10, 2 => 20},
        #{2 => 5, 3 => 30}
    ),
    {maps:get(1, M), maps:get(2, M), maps:get(3, M)}.

intersect_with_receive_park() ->
    M = maps:intersect_with(
        fun(_K, V1, V2) -> receive after 0 -> ok end, V1 * V2 end,
        #{1 => 10, 2 => 20, 3 => 30},
        #{2 => 3, 3 => 4}
    ),
    {maps:get(2, M), maps:get(3, M), map_size(M)}.

iterator_fun_receive_park() ->
    [Keys | _] = maps:iterator(
        #{3 => c, 1 => a, 2 => b},
        fun(A, B) -> receive after 0 -> ok end, A =< B end
    ),
    Keys.

%% The loaded maps:update_with/{3,4} calls check updater results with an
%% inline zero-timeout receive.
update_with3_receive_park() ->
    M = maps:update_with(
        a,
        fun(V) -> receive after 0 -> ok end, V + 100 end,
        #{a => 1, b => 2}
    ),
    {maps:get(a, M), maps:get(b, M)}.

update_with4_receive_park() ->
    M = maps:update_with(
        a,
        fun(V) -> receive after 0 -> ok end, V + 100 end,
        999,
        #{a => 1, b => 2}
    ),
    {maps:get(a, M), maps:get(b, M)}.

%% The updater is an external fun targeting this module's bump/1 export.
%% Its zero-timeout receive checks the same result as the closure cases.
update_with3_extfun_receive_park() ->
    M = maps:update_with(a, fun ?MODULE:bump/1, #{a => 1, b => 2}),
    {maps:get(a, M), maps:get(b, M)}.

%% External updater target with an inline zero-timeout receive.
bump(V) ->
    receive after 0 -> ok end,
    V + 100.

%% The external callback starts its admitted sibling only after entry. Each
%% bump includes bounded recursive work, so the original 200 bumps exceed a
%% normal reduction quantum. Zero-timeout receives themselves do not park.
%% Observe one marker before returning, excluding later cleanup activity.
spin({V, Sib}) ->
    Sib ! start,
    Result = spin(V, 200),
    Markers = receive tick -> 1 after 0 -> 0 end,
    {Result, Markers}.

spin(V, 0) ->
    V;
spin(V, N) ->
    receive after 0 -> ok end,
    spin_work(64),
    spin(V + 1, N - 1).

spin_work(0) ->
    ok;
spin_work(N) ->
    spin_work(N - 1).

%% Sort result and sibling progress smoke check. Markers are drained after
%% sibling shutdown, so this case alone does not isolate progress during sort.
interleave_sort() ->
    Parent = self(),
    Sib = spawn(fun() -> sib_loop(Parent) end),
    Big = lists:reverse(lists:seq(1, 4000)),
    Sorted = lists:sort(fun(A, B) -> A =< B end, Big),
    Sib ! {stop, self()},
    receive
        stopped -> ok
    end,
    Markers = drain_markers(0),
    {hd(Sorted), lists:last(Sorted), Markers}.

%% Interleaving for update_with: admit the sibling before the real external
%% callback, but hold all marker production until that callback starts it.
%% The callback's recursive work exceeds the normal 4000-reduction quantum,
%% and its result records a marker before maps:update_with returns.
interleave_update_with() ->
    Parent = self(),
    Sib = spawn(fun() ->
        Parent ! {ready, self()},
        receive start -> sib_loop(Parent) end
    end),
    receive {ready, Sib} -> ok end,
    M = maps:update_with(k, fun ?MODULE:spin/1, #{k => {0, Sib}}),
    Sib ! {stop, self()},
    receive
        stopped -> ok
    end,
    maps:get(k, M).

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

%% A comparator exception retains the exact class and reason, error:boom.
%% No partial successful result escapes the loaded lists:sort/2 call.
sort_comparator_raises() ->
    try lists:sort(fun(_, _) -> error(boom) end, [2, 1, 3]) of
        V -> {ok, V}
    catch
        Class:Reason -> {Class, Reason}
    end.

%% A filtermap callback exception retains error:splat.
filtermap_callback_raises() ->
    try lists:filtermap(fun(_) -> error(splat) end, [1, 2, 3]) of
        V -> {ok, V}
    catch
        Class:Reason -> {Class, Reason}
    end.

%% Exercise loaded lists:filtermap/2 with cons-bearing runtime input and
%% callback allocations, then consume the complete result to check its sum.
%% Runtime arguments prevent constant folding of the filtermap input.
filtermap_cons_gc_survives(Pairs) ->
    %% Retain a list across callback allocation and include its length in the
    %% result so the compiler keeps it live.
    Ballast = lists:seq(1, 220),
    Customised = lists:filtermap(
        fun({K, V}) ->
            %% Allocate a throwaway list during each callback.
            _Garbage = lists:seq(1, 1000),
            {true, {K, [99 | V]}}
        end,
        Pairs
    ),
    %% Consume each key and value, including the retained ballast length.
    consume(Customised, length(Ballast) - 220).

consume([], Acc) ->
    Acc;
consume([{K, V} | Tail], Acc) ->
    consume(Tail, Acc + K + lists:sum(V)).
