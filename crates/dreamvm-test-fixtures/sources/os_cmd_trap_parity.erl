%% Public os:cmd/{1,2} framing, status, scheduler, and caller-lifecycle probe.
%%
%% Every command is finite or exits when os:cmd closes its output pipe. The
%% outer Rust differential also places a wall bound around each VM process.
-module(os_cmd_trap_parity).
-export([surface/0, lifecycle/0, worker/0]).

surface() ->
    Chunk = lists:duplicate(256, $x),
    Infinite = "while printf '" ++ Chunk ++ "'; do sleep 0.005; done",
    cap(zero, Infinite, 0),
    cap(small, Infinite, 20),
    cap(chunk, Infinite, 32768),

    T0 = erlang:monotonic_time(millisecond),
    [] = os:cmd("sleep 0.2; printf x", #{max_size => 0}),
    emit(zero_waits_for_data, erlang:monotonic_time(millisecond) - T0 >= 100),

    T1 = erlang:monotonic_time(millisecond),
    Background = os:cmd("sleep 1 & printf started"),
    emit(background_output, Background),
    emit(background_prompt, erlang:monotonic_time(millisecond) - T1 < 800),

    emit(merged_order,
         os:cmd("printf o1; printf e1 >&2; printf o2; printf e2 >&2")),
    emit(failed_command,
         capture(fun() ->
             os:cmd("printf out; exit 7", #{exception_on_failure => true})
         end)),
    emit(cap_wins_status,
         capture(fun() ->
             os:cmd("printf abc; exit 7",
                    #{max_size => 3, exception_on_failure => true})
         end)),
    emit(zero_cap_status,
         capture(fun() ->
             os:cmd("printf abc; exit 0",
                    #{max_size => 0, exception_on_failure => true})
         end)),
    emit(status_cap_1,
         capture(fun() ->
             os:cmd("exit 123",
                    #{max_size => 1, exception_on_failure => true})
         end)),
    emit(status_cap_2,
         capture(fun() ->
             os:cmd("exit 123",
                    #{max_size => 2, exception_on_failure => true})
         end)),
    emit(status_cap_3,
         capture(fun() ->
             os:cmd("exit 123",
                    #{max_size => 3, exception_on_failure => true})
         end)),
    emit(marker_wins_status,
         capture(fun() ->
             os:cmd("printf abc; exit 7",
                    #{max_size => 4, exception_on_failure => true})
         end)),
    LargeStatus = lists:duplicate(30, $9),
    LargeStatusCommand =
        "printf '\\004" ++ LargeStatus ++ "\\004\\n'; exit 7",
    emit(large_decimal_status,
         capture(fun() ->
             os:cmd(LargeStatusCommand,
                    #{max_size => 100, exception_on_failure => true})
         end)),
    emit(negative_status,
         capture(fun() ->
             os:cmd("printf '\\004-5\\004\\n'",
                    #{exception_on_failure => true})
         end)),
    emit(signed_status,
         capture(fun() ->
             os:cmd("printf '\\004+5\\004\\n'",
                    #{exception_on_failure => true})
         end)),
    emit(separator_status,
         capture(fun() ->
             os:cmd("printf '\\0041_0\\004\\n'",
                    #{exception_on_failure => true})
         end)),
    emit(blank_status,
         capture(fun() ->
             os:cmd("printf '\\004 5\\004\\n'",
                    #{exception_on_failure => true})
         end)),
    emit(syntax_status,
         try os:cmd("{)", #{exception_on_failure => true}) of
             Value -> {return, Value}
         catch
             error:{command_failed, _, Code} -> {exception, Code}
         end),

    T2 = erlang:monotonic_time(millisecond),
    Validation = try os:cmd(<<"bad">>, not_a_map) of
                     Value2 -> {return, Value2}
                 catch
                     error:Reason -> {exception, Reason}
                 end,
    emit(options_precede_command, Validation),
    emit(validation_is_synchronous,
         erlang:monotonic_time(millisecond) - T2 < 100),
    ok.

lifecycle() ->
    Directory = probe_directory(),
    Self = self(),
    {Fair, FairRef} = spawn_monitor(fun() ->
        Self ! fair_entered,
        Self ! {fair_result, os:cmd("sleep 1")}
    end),
    receive fair_entered -> ok after 2000 -> error(no_fair_entry) end,
    Progress = receive
                   {fair_result, _} -> command_finished
               after 200 ->
                   scheduler_progress
               end,
    emit(same_scheduler_progress, Progress),
    case Progress of
        command_finished -> ok;
        scheduler_progress ->
            receive {fair_result, _} -> ok after 3000 -> exit(Fair, kill) end
    end,
    receive {'DOWN', FairRef, process, Fair, _} -> ok
    after 2000 -> error(fair_stuck)
    end,

    PidFile = filename:join(Directory, "shell.pid"),
    Witness = filename:join(Directory, "shell.finished"),
    Command = "echo $$ > '" ++ PidFile ++ "'; sleep 1; echo survived > '" ++
              Witness ++ "'",
    {Parked, Ref} = spawn_monitor(fun() ->
        Self ! kill_entered,
        Self ! {kill_result, os:cmd(Command)}
    end),
    receive kill_entered -> ok after 2000 -> error(no_kill_entry) end,
    true = wait_file(PidFile, 100),
    Started = erlang:monotonic_time(millisecond),
    exit(Parked, kill),
    Reason = receive
                 {'DOWN', Ref, process, Parked, DownReason} -> DownReason
             after 2000 ->
                 never_died
             end,
    emit(kill_reason, Reason),
    emit(kill_prompt, erlang:monotonic_time(millisecond) - Started < 800),
    emit(no_result_after_kill,
         receive {kill_result, _} -> delivered after 200 -> none end),
    emit(command_outlives_caller, wait_file(Witness, 200)),

    {ok, PidBytes} = file:read_file(PidFile),
    ShellPid = string:trim(binary_to_list(PidBytes)),
    timer:sleep(100),
    Ps = os:cmd("ps -o stat= -p " ++ ShellPid),
    emit(shell_reaped, string:trim(Ps) =:= []),
    file:delete(PidFile),
    file:delete(Witness),
    ok.

worker() ->
    Self = self(),
    {Parked, Ref} = spawn_monitor(fun() ->
        Self ! worker_entered,
        os:cmd("sleep 2")
    end),
    receive worker_entered -> ok after 2000 -> error(no_worker_entry) end,
    true = wait_in_flight(fun(N) -> N > 0 end, 100),
    exit(Parked, kill),
    receive {'DOWN', Ref, process, Parked, killed} -> ok
    after 2000 -> error(worker_caller_stuck)
    end,
    emit(quiet_worker_released,
         wait_in_flight(fun(N) -> N =:= 0 end, 100)),
    timer:sleep(2200),
    emit(worker_stays_released,
         maps:get(in_flight, dreamvm:blocking_pool_info()) =:= 0),
    ok.

cap(Tag, Command, Size) ->
    Started = erlang:monotonic_time(millisecond),
    Out = os:cmd(Command, #{max_size => Size}),
    emit(list_to_atom("cap_" ++ atom_to_list(Tag)), length(Out)),
    emit(list_to_atom("cap_" ++ atom_to_list(Tag) ++ "_prompt"),
         erlang:monotonic_time(millisecond) - Started < 2000).

capture(Fun) ->
    try Fun() of
        Value -> {return, Value}
    catch
        error:{command_failed, Output, Code} -> {exception, Output, Code};
        Class:Reason -> {Class, Reason}
    end.

probe_directory() ->
    case os:getenv("DREAM_OS_CMD_PROBE_DIR") of
        false -> error(missing_probe_directory);
        Directory -> Directory
    end.

wait_file(_Path, 0) ->
    false;
wait_file(Path, Left) ->
    case filelib:is_regular(Path) of
        true -> true;
        false -> timer:sleep(10), wait_file(Path, Left - 1)
    end.

wait_in_flight(_Predicate, 0) ->
    false;
wait_in_flight(Predicate, Left) ->
    #{in_flight := InFlight} = dreamvm:blocking_pool_info(),
    case Predicate(InFlight) of
        true -> true;
        false -> timer:sleep(10), wait_in_flight(Predicate, Left - 1)
    end.

emit(Tag, Value) ->
    io:format("~p|~p~n", [Tag, Value]).
