%% Reload cycles for literal_reload_target: each load makes the previous
%% instance old code, each purge retires that instance's literals, and the probe
%% waits for the literal-area collector to finish releasing them.
-module(literal_reload_probe).
-export([cycles/2]).

cycles(Bin, N) ->
    case erlang:module_loaded(literal_reload_target) of
        false ->
            {module, literal_reload_target} =
                erlang:load_module(literal_reload_target, Bin);
        true ->
            ok
    end,
    reload(Bin, N).

reload(_Bin, 0) ->
    ok;
reload(Bin, N) ->
    {module, literal_reload_target} = erlang:load_module(literal_reload_target, Bin),
    true = erlang:purge_module(literal_reload_target),
    ok = await_collector_idle(),
    reload(Bin, N - 1).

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
