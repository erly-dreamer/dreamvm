-module(bucket_c_catch_y_scrub_gc).
-export([run_all/0, id/1, outer_try_gc/1]).
-compile(nowarn_deprecated_catch).
-compile({no_inline, [id/1, outer_try_gc/1, inner_raise_mid/0, inner_throw_if/1]}).

id(X) -> X.

run_all() ->
    Self = self(),
    {Pid, Ref} = spawn_monitor(fun() ->
        OuterLive = id({outer_tag, lists:seq(1, 12), <<"preserved_binary">>}),
        {A, B, C, Clean1, Clean2} = outer_try_gc(OuterLive),
        Self ! {scrub_result, {A =:= OuterLive, B, C, Clean1, Clean2}}
    end),
    Res = receive
        {scrub_result, Val} -> Val
    after 2000 ->
        timeout
    end,
    receive
        {'DOWN', Ref, process, Pid, normal} -> ok
    after 2000 ->
        error(worker_down_timeout)
    end,
    Res.

outer_try_gc(OuterLive) ->
    true = erlang:garbage_collect(),
    {binary, []} = erlang:process_info(self(), binary),
    {Res1, Clean1} = try
        DeadOuter = binary:copy(id(<<16#AA>>), id(320)),
        {binary, [{_, 320, _}]} = erlang:process_info(self(), binary),
        R1 = inner_raise_mid(),
        %% Referencing `DeadOuter` after `inner_raise_mid/0` forces `erlc` to spill
        %% `DeadOuter` into a Y slot across the throwing call.
        {unreachable_after_throw, R1, id(DeadOuter)}
    catch
        throw:inner_boom ->
            C1 = id(caught_a),
            C2 = id(caught_b),
            _ = id({C1, C2}),
            true = erlang:garbage_collect(),
            IsClean1 = (erlang:process_info(self(), binary) =:= {binary, []}),
            true = IsClean1,
            {{caught_inner, C1, C2}, IsClean1}
    end,
    %% Also exercise legacy `catch` with a >64 B refc binary spilled into an unwound Y slot
    Res2 = (catch inner_legacy_mid()),
    true = erlang:garbage_collect(),
    Clean2 = (erlang:process_info(self(), binary) =:= {binary, []}),
    true = Clean2,
    {OuterLive, Res1, Res2, Clean1, Clean2}.

inner_raise_mid() ->
    DeadMid = binary:copy(id(<<16#CC>>), id(256)),
    {binary, Bins} = erlang:process_info(self(), binary),
    2 = length(Bins),
    R = inner_throw_if(id(inner_boom)),
    %% Forces `DeadMid` into `inner_raise_mid/0`'s Y(0) slot across the throwing call!
    {R, id(DeadMid)}.

inner_legacy_mid() ->
    DeadLegacy = binary:copy(id(<<16#BB>>), id(256)),
    {binary, [{_, 256, _}]} = erlang:process_info(self(), binary),
    R = inner_throw_if(id(legacy_caught)),
    {R, id(DeadLegacy)}.

inner_throw_if(none) ->
    ok;
inner_throw_if(Tag) ->
    throw(Tag).
