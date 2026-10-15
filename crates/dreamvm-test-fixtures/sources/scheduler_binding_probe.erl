-module(scheduler_binding_probe).
-export([roundtrip/0, offline/0, invalid/0, affinity/0]).

roundtrip() ->
    Identity = self(),
    Reference = make_ref(),
    Payload = {Identity, Reference, <<0:65536>>, [retained, {nested, value}]},
    Closure = fun() -> Payload end,
    put(binding_root, Payload),
    self() ! {unread, Payload},
    0 = process_flag(scheduler, 1),
    1 = erlang:system_info(scheduler_id),
    1 = process_flag(scheduler, 2),
    2 = erlang:system_info(scheduler_id),
    true = erts_internal:garbage_collect(major),
    Payload = Closure(),
    Payload = get(binding_root),
    2 = process_flag(scheduler, 2),
    2 = process_flag(scheduler, 0),
    2 = erlang:system_info(scheduler_id),
    0 = process_flag(scheduler, 1),
    1 = erlang:system_info(scheduler_id),
    true = erts_internal:garbage_collect(major),
    Payload = Closure(),
    Payload = get(binding_root),
    receive {unread, Payload} -> ok end,
    Identity = self(),
    1 = process_flag(scheduler, 0),
    true.

offline() ->
    0 = process_flag(scheduler, 1),
    1 = process_flag(scheduler, 2),
    2 = erlang:system_info(scheduler_id).

invalid() ->
    0 = process_flag(scheduler, 1),
    true = rejects(-1),
    true = rejects(1.0),
    true = rejects(1 bsl 100),
    true = rejects(erlang:system_info(schedulers) + 1),
    1 = process_flag(scheduler, 0),
    true.

affinity() ->
    Home = erlang:system_info(scheduler_id),
    Other = case Home of 1 -> 2; _ -> 1 end,
    0 = process_flag(scheduler, Home),
    true = rejects(Other, system_limit),
    Home = process_flag(scheduler, 0),
    Home = erlang:system_info(scheduler_id),
    true.

rejects(Value) ->
    rejects(Value, badarg).

rejects(Value, Expected) ->
    try process_flag(scheduler, Value) of
        _ -> false
    catch
        error:Expected -> true
    end.
