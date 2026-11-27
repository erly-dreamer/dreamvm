%% A persistent_term binding that holds a resource, and processes that stay
%% parked in receive while the binding is erased. Erasing the binding retires
%% its literal block; once the literal-area collector has every process copy
%% what it holds and frees the block, nothing names the resource any more.
-module(persistent_term_release_probe).
-export([setup/1, erase/0]).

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
    [Collector] = [P || P <- erlang:processes(), erts_internal:is_system_process(P)],
    Ref = make_ref(),
    Collector ! {get_status, Ref, self()},
    receive
        {Ref, idle} -> ok;
        {Ref, working} ->
            receive after 1 -> ok end,
            await_collector_idle()
    end.
