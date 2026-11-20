%% system_flag_surface: erlang:system_flag/2 scheduler and allocator flags and
%% the system_info/1 answers that follow them, printed for a differential
%% against the pinned OTP on two schedulers.
%%
%% OTP source: bif.c system_flag_2; erl_process.c erts_block_multi_scheduling,
%% erts_multi_scheduling_blockers, and erts_set_schedulers_online (dirty CPU
%% scaling); beam_bif_load.c erts_set_outstanding_system_requests_limit;
%% erl_cpu_topology.c erts_bind_schedulers; erl_alloc.c erts_alloc_set_dyn_param.
-module(system_flag_surface).
-export([run/1, multi_scheduling/0, dirty_cpu/0, requests_limit/0,
         bind_type/0, erts_alloc/0, unknown/0, log/2]).

run(Entry) -> ?MODULE:Entry().

multi_scheduling() ->
    Self = self(),
    Who = fun(Pids) -> [case P of Self -> self; _ -> other end || P <- Pids] end,
    Info = fun() ->
               {erlang:system_info(multi_scheduling),
                Who(erlang:system_info(multi_scheduling_blockers)),
                Who(erlang:system_info(normal_multi_scheduling_blockers))}
           end,
    Steps = [Info(),
             erlang:system_flag(multi_scheduling, unblock),
             erlang:system_flag(multi_scheduling, block_normal), Info(),
             erlang:system_flag(multi_scheduling, block),
             erlang:system_flag(multi_scheduling, block_normal), Info(),
             erlang:system_flag(multi_scheduling, unblock_normal),
             erlang:system_flag(multi_scheduling, unblock), Info(),
             erlang:system_flag(multi_scheduling, unblock_normal), Info(),
             t(fun() -> erlang:system_flag(multi_scheduling, sideways) end)],
    %% A blocker's exit releases its blocks.
    {Pid, Ref} = spawn_monitor(fun() ->
                                   erlang:system_flag(multi_scheduling, block),
                                   erlang:system_flag(multi_scheduling, block_normal),
                                   Self ! blocked,
                                   receive stop -> ok end
                               end),
    receive blocked -> ok end,
    Held = erlang:system_info(multi_scheduling),
    Pid ! stop,
    receive {'DOWN', Ref, process, Pid, _} -> ok end,
    Steps ++ [Held, Info()].

dirty_cpu() ->
    Total = erlang:system_info(dirty_cpu_schedulers),
    Rows = [Total,
            erlang:system_info(dirty_cpu_schedulers_online),
            %% OTP applies the change asynchronously, so it is read back
            %% only through the next call's answer.
            erlang:system_flag(dirty_cpu_schedulers_online, 1),
            t(fun() -> erlang:system_flag(dirty_cpu_schedulers_online, 0) end),
            t(fun() -> erlang:system_flag(dirty_cpu_schedulers_online, Total + 1) end),
            t(fun() -> erlang:system_flag(dirty_cpu_schedulers_online, x) end),
            erlang:system_flag(dirty_cpu_schedulers_online, Total),
            %% Taking schedulers offline scales the dirty CPU schedulers online,
            %% again asynchronously on OTP; no more than the normal schedulers
            %% online may run.
            erlang:system_flag(schedulers_online, 1),
            t(fun() -> erlang:system_flag(dirty_cpu_schedulers_online, 2) end),
            erlang:system_flag(schedulers_online, Total),
            erlang:system_info(dirty_cpu_schedulers_online)],
    Rows.

requests_limit() ->
    Default = erlang:system_info(outstanding_system_requests_limit),
    Rows = [Default,
            erlang:system_flag(outstanding_system_requests_limit, 7),
            erlang:system_info(outstanding_system_requests_limit),
            t(fun() -> erlang:system_flag(outstanding_system_requests_limit, 0) end),
            t(fun() -> erlang:system_flag(outstanding_system_requests_limit, 1 bsl 27) end),
            t(fun() -> erlang:system_flag(outstanding_system_requests_limit, -1) end),
            t(fun() -> erlang:system_flag(outstanding_system_requests_limit, x) end),
            erlang:system_flag(outstanding_system_requests_limit, (1 bsl 27) - 1)],
    erlang:system_flag(outstanding_system_requests_limit, Default),
    Rows.

%% Each call logs a deprecation warning; the probe handler keeps the events.
bind_type() ->
    {ok, #{level := DefaultLevel}} = logger:get_handler_config(default),
    ok = logger:set_handler_config(default, level, none),
    ok = logger:add_handler(system_flag_probe, ?MODULE, #{config => self()}),
    Rows = [erlang:system_info(scheduler_bind_type),
            erlang:system_flag(scheduler_bind_type, unbound),
            t(fun() -> erlang:system_flag(scheduler_bind_type, sideways) end),
            t(fun() -> erlang:system_flag(scheduler_bind_type, 1) end),
            erlang:system_flag(scheduler_bind_type, spread),
            erlang:system_info(scheduler_bind_type),
            erlang:system_flag(scheduler_bind_type, default_bind),
            erlang:system_info(scheduler_bind_type),
            erlang:system_flag(scheduler_bind_type, unbound)],
    Events = collect(6),
    ok = logger:remove_handler(system_flag_probe),
    ok = logger:set_handler_config(default, level, DefaultLevel),
    Rows ++ [length(Events) | [event_shape(E) || E <- lists:sublist(Events, 1)]].

collect(0) -> [];
collect(N) ->
    receive {logged, E} -> [E | collect(N - 1)] after 2000 -> [] end.

event_shape(#{level := Level, msg := {Format, Args}, meta := Meta}) ->
    [Level, Format, Args, lists:sort(maps:keys(Meta)),
     lists:sort(maps:to_list(maps:get(error_logger, Meta)))].

log(Event, #{config := Collector}) -> Collector ! {logged, Event}.

%% DREAM runs none of OTP's allocators, which OTP answers with `notsup`.
erts_alloc() ->
    [t(fun() -> erlang:system_flag(erts_alloc, {ets_alloc, sbct, 1000}) end),
     t(fun() -> erlang:system_flag(erts_alloc, {ets_alloc, foo, 1}) end),
     t(fun() -> erlang:system_flag(erts_alloc, {test_alloc, sbct, 1}) end),
     t(fun() -> erlang:system_flag(erts_alloc, {nope_alloc, sbct, 1}) end),
     t(fun() -> erlang:system_flag(erts_alloc, {ets_alloc, sbct, x}) end),
     t(fun() -> erlang:system_flag(erts_alloc, {ets_alloc, sbct}) end),
     t(fun() -> erlang:system_flag(erts_alloc, ets_alloc) end)].

unknown() ->
    [t(fun() -> erlang:system_flag(no_such_flag, 1) end),
     t(fun() -> erlang:system_flag(1, x) end),
     t(fun() -> erlang:system_flag(time_offset, x) end),
     erlang:system_flag(debug_flags, anything),
     erlang:system_flag(scheduling_statistics, enable),
     t(fun() -> erlang:system_flag(scheduling_statistics, sideways) end)].

%% A failed call reports its class, reason, and error_info cause.
t(F) ->
    try F()
    catch C:R:St ->
        Cause = case St of
                    [{erlang, system_flag, _, Info} | _] ->
                        maps:get(cause, proplists:get_value(error_info, Info, #{}), none);
                    _ -> none
                end,
        {C, R, Cause}
    end.
