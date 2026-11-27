%% A persistent_term binding that holds a resource, erased while other holders
%% of the resource remain. Erasing the binding retires its literal block; once
%% the literal-area collector has every process copy what it holds and frees the
%% block, the resource lives on exactly in the terms that still name it.
-module(persistent_term_release_probe).
-export([setup/1, erase/0, ets_case/0, exit_case/0, hold_case/0]).

-define(KEY, {?MODULE, resource}).

%% Parks `N` processes before the binding exists and one that has read it,
%% around a binding of an atomics array, which is a resource.
setup(N) ->
    _ = [parked(fun park/0) || _ <- lists:seq(1, N)],
    ok = persistent_term:put(?KEY, {held, atomics:new(1, [])}),
    _ = parked(fun() ->
        {held, _} = persistent_term:get(?KEY),
        park()
    end),
    ok.

%% Erases the binding and waits for the collector to finish releasing it.
erase() ->
    true = persistent_term:erase(?KEY),
    await_collector_idle().

%% A process inserts the binding's value into ETS and exits before the erase.
ets_case() ->
    bind(),
    T = ets:new(?MODULE, [public]),
    normal = in_process(fun() -> true = ets:insert(T, persistent_term:get(?KEY)) end),
    ok = erase(),
    [{held, R}] = ets:lookup(T, held),
    read(R).

%% A linked process exits with the binding's value as its reason.
exit_case() ->
    bind(),
    process_flag(trap_exit, true),
    P = spawn_link(fun() -> exit(persistent_term:get(?KEY)) end),
    R = receive {'EXIT', P, {held, X}} -> X end,
    process_flag(trap_exit, false),
    ok = erase(),
    read(R).

%% A process parked in receive holds the binding's value across the erase.
hold_case() ->
    bind(),
    Self = self(),
    P = spawn(fun() ->
        {held, R} = persistent_term:get(?KEY),
        Self ! ready,
        receive {check, From} -> From ! {checked, read(R)} end
    end),
    receive ready -> ok end,
    ok = erase(),
    true = erlang:garbage_collect(),
    P ! {check, self()},
    receive {checked, Result} -> Result end.

%% Binds a fresh resource whose only holder is the binding: its creator exits.
bind() ->
    normal = in_process(fun() ->
        ok = persistent_term:put(?KEY, {held, atomics:new(1, [])})
    end),
    ok.

in_process(Fun) ->
    {P, M} = spawn_monitor(Fun),
    receive {'DOWN', M, process, P, Reason} -> Reason end.

%% `ok` while the resource is alive.
read(R) ->
    try atomics:get(R, 1) of
        0 -> ok;
        Other -> {value, Other}
    catch
        Class:Reason -> {Class, Reason}
    end.

parked(Fun) ->
    P = spawn(Fun),
    ok = await_waiting(P),
    P.

park() ->
    receive
        stop -> ok
    end.

await_waiting(P) ->
    case erlang:process_info(P, status) of
        {status, waiting} ->
            ok;
        _ ->
            receive after 1 -> ok end,
            await_waiting(P)
    end.

%% The collector answers {get_status, Ref, From} with idle or working
%% (erts_literal_area_collector:msg_loop/4). It handles the copy_literals
%% notification sent before this request first.
await_collector_idle() ->
    [Collector] =
        [P || P <- erlang:processes(),
              erlang:process_info(P, initial_call) =:=
                  {initial_call, {erts_literal_area_collector, start, 0}}],
    Ref = make_ref(),
    Collector ! {get_status, Ref, self()},
    receive
        {Ref, idle} -> ok;
        {Ref, working} ->
            receive after 1 -> ok end,
            await_collector_idle()
    end.
