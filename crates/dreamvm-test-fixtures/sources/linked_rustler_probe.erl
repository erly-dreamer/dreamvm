-module(linked_rustler_probe).
-on_load(init/0).
-export([increment/1, fail/0, contained_panic/0, new_counter/1,
         read_counter/1, echo_counter/1, retained/0, before_load/0, run/0,
         new_watcher/2, watch/3, unwatch/2, watcher_state/1,
         monitor_holder/2]).

init() -> erlang:load_nif("./linked_rustler_probe", 0).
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
