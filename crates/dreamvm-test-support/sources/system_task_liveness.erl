%% Public system-task liveness probe.
%%
%% The one-scheduler shape keeps every target on one owner. DREAM exposes its
%% lifecycle-only runtime helper through erlang:processes/0, so sweeping the
%% complete list reaches the taskless target without relying on a private pid.
%% Each call runs in a monitored worker and has its own short timeout. A lost
%% target wake therefore becomes `false` instead of wedging the fixture.
-module(system_task_liveness).
-export([report/0]).

report() ->
    Pids = erlang:processes(),
    [
        {schedulers, erlang:system_info(schedulers)},
        {garbage_collect, complete_all(Pids, garbage_collect)},
        {check_process_code, complete_all(Pids, check_process_code)}
    ].

complete_all(Pids, Kind) ->
    lists:all(fun(Pid) -> bounded_call(Pid, Kind) end, Pids).

bounded_call(Target, Kind) ->
    Parent = self(),
    Ref = make_ref(),
    {Worker, Monitor} =
        spawn_monitor(fun() ->
            Result =
                case Kind of
                    garbage_collect -> erlang:garbage_collect(Target);
                    check_process_code -> erlang:check_process_code(Target, ?MODULE)
                end,
            Parent ! {Ref, Result}
        end),
    receive
        {Ref, Result} when is_boolean(Result) ->
            receive
                {'DOWN', Monitor, process, Worker, normal} -> true;
                {'DOWN', Monitor, process, Worker, _Reason} -> false
            after 1000 ->
                false
            end;
        {'DOWN', Monitor, process, Worker, _Reason} ->
            false
    after 1000 ->
        exit(Worker, kill),
        receive
            {'DOWN', Monitor, process, Worker, _Reason} -> ok
        after 1000 ->
            ok
        end,
        false
    end.
