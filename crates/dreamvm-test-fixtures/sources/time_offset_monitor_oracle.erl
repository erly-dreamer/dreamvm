-module(time_offset_monitor_oracle).
-export([run/0]).
run() ->
    [{function,MonotonicFunction}|_] = erlang:system_info(os_monotonic_time_source),
    [{function,SystemFunction}|_] = erlang:system_info(os_system_time_source),
    true = is_atom(MonotonicFunction),
    true = is_atom(SystemFunction),
    preliminary = erlang:system_info(time_offset),
    A = erlang:monitor(time_offset, clock_service, [{tag, {alpha,[1,2]}}]),
    B = erlang:monitor(time_offset, clock_service, [{tag, {beta,[3,4]}}]),
    preliminary = erlang:system_flag(time_offset, finalize),
    final = erlang:system_info(time_offset),
    OA = receive {{alpha,[1,2]},A,time_offset,clock_service,X} -> X
         after 1000 -> error(alpha_timeout) end,
    OB = receive {{beta,[3,4]},B,time_offset,clock_service,Y} -> Y
         after 1000 -> error(beta_timeout) end,
    true = is_integer(OA),
    OA = OB,
    true = erlang:demonitor(A, [flush,info]),
    true = erlang:demonitor(B, [flush,info]),
    false = erlang:demonitor(A, [info]),
    final = erlang:system_flag(time_offset, finalize),
    receive {_,A,time_offset,clock_service,_} -> error(extra_alpha);
            {_,B,time_offset,clock_service,_} -> error(extra_beta)
    after 0 -> ok end.
