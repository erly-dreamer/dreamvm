-module(bucket_c_catch_y_scrub_gc).
-export([run_all/0, id/1, outer_try_gc/2]).
-compile(nowarn_deprecated_catch).
-compile({no_inline, [id/1, inner_raise/1]}).

id(X) -> X.

run_all() ->
    OuterLive = {outer_tag, lists:seq(1, 12), <<"preserved_binary">>},
    DeadPayload = binary:copy(<<16#AA>>, 128),
    {A, B, C} = outer_try_gc(OuterLive, DeadPayload),
    {A =:= OuterLive, B, C}.

outer_try_gc(OuterLive, DeadPayload) ->
    Res1 = try
        inner_raise(DeadPayload)
    catch
        throw:inner_boom ->
            true = erlang:garbage_collect(),
            caught_inner
    end,
    %% Also exercise nested catch + GC while preserving OuterLive in an outer Y slot
    Res2 = (catch begin
        _Tmp = {id(DeadPayload), id(12345)},
        inner_throw_if(true)
    end),
    true = erlang:garbage_collect(),
    {OuterLive, Res1, Res2}.

inner_raise(Dead) ->
    _HeldInInnerY = id({dead_inner, Dead}),
    throw(inner_boom).

inner_throw_if(true) ->
    throw(legacy_caught);
inner_throw_if(false) ->
    ok.
