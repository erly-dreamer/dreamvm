-module(linked_rustler_probe).
-on_load(init/0).
-export([increment/1, fail/0, contained_panic/0, new_counter/1,
         read_counter/1, echo_counter/1, retained/0, before_load/0, run/0,
         new_watcher/2, watch/3, unwatch/2, watcher_state/1,
         monitor_holder/2, held_owner/2, new_held_body/2, held_dirty_body/1,
         release_held_body/1, held_body_state/1, held_body_binary/1]).

init() ->
    Info = persistent_term:get({?MODULE, load_info}, 0),
    erlang:load_nif("./linked_rustler_probe", Info).
increment(_) -> erlang:nif_error(nif_not_loaded).
fail() -> erlang:nif_error(nif_not_loaded).
contained_panic() -> erlang:nif_error(nif_not_loaded).
new_counter(_) -> erlang:nif_error(nif_not_loaded).
read_counter(_) -> erlang:nif_error(nif_not_loaded).
echo_counter(_) -> erlang:nif_error(nif_not_loaded).
new_watcher(_, _) -> erlang:nif_error(nif_not_loaded).
watch(_, _, _) -> erlang:nif_error(nif_not_loaded).
unwatch(_, _) -> erlang:nif_error(nif_not_loaded).
watcher_state(_) -> erlang:nif_error(nif_not_loaded).

retained() ->
    fun() ->
        Local = increment(41),
        External = try ?MODULE:increment(41)
                   catch error:nif_not_loaded -> nif_not_loaded end,
        {Local, External}
    end.

before_load() ->
    true = try increment(not_an_integer) of _ -> false
           catch error:nif_not_loaded -> true end,
    true = try read_counter(not_a_resource) of _ -> false
           catch error:nif_not_loaded -> true end,
    true.

run() ->
    42 = increment(41),
    true = try fail() of _ -> false catch error:badarg -> true end,
    true = try contained_panic() of _ -> false catch error:nif_panicked -> true end,
    Counter = new_counter(73),
    73 = read_counter(Counter),
    Counter = echo_counter(Counter),
    {error, {reload, _}} = init(),
    true.

monitor_holder(Receiver, Id) ->
    Target = spawn(fun() -> receive stop -> ok end end),
    Resource = new_watcher(Receiver, Id),
    true = watch(Resource, Target, 10),
    true = watch(Resource, Target, 20),
    true = watch(Resource, Target, 30),
    true = unwatch(Resource, 20),
    false = unwatch(Resource, 20),
    {2, 0} = watcher_state(Resource),
    Receiver ! {resource_ready, self(), Target},
    receive
        inspect ->
            {0, 2} = watcher_state(Resource),
            false = unwatch(Resource, 10),
            false = unwatch(Resource, 30),
            Receiver ! {resource_inspected, self()},
            receive release -> ok end;
        release -> ok
    end.

%% All local NIF calls below stay in the original activated wrapper generation.
held_owner(Receiver, Id) ->
    Resource = new_held_body(Receiver, Id),
    Binary = held_body_binary(Resource),
    BinaryOwner = spawn(fun() -> held_binary_owner(Receiver, Id, Binary) end),
    Caller = spawn(fun() ->
        _ = held_dirty_body(Resource),
        Receiver ! {unexpected_held_return, Id, self()}
    end),
    Receiver ! {held_ready, Id, self(), Caller, BinaryOwner},
    receive inspect ->
        Receiver ! {held_waiting, Id, held_body_state(Resource)},
        receive release_body ->
            true = release_held_body(Resource),
            ok = await_held_finish(Resource, erlang:monotonic_time(millisecond) + 5000),
            Receiver ! {held_finished, Id, held_body_state(Resource)},
            receive release_owner -> ok end
        end
    end.

held_binary_owner(Receiver, Id, Binary) ->
    receive inspect ->
        <<90:8, _/binary>> = Binary,
        128 = byte_size(Binary),
        {1, 1} = held_body_state(Binary),
        Receiver ! {held_binary_retained, Id, self()},
        receive release -> ok end
    end.

await_held_finish(Resource, Deadline) ->
    case held_body_state(Resource) of
        {1, 1} -> ok;
        {1, 0} ->
            true = erlang:monotonic_time(millisecond) < Deadline,
            receive after 1 -> await_held_finish(Resource, Deadline) end
    end.

new_held_body(_, _) -> erlang:nif_error(nif_not_loaded).
held_dirty_body(_) -> erlang:nif_error(nif_not_loaded).
release_held_body(_) -> erlang:nif_error(nif_not_loaded).
held_body_state(_) -> erlang:nif_error(nif_not_loaded).
held_body_binary(_) -> erlang:nif_error(nif_not_loaded).
