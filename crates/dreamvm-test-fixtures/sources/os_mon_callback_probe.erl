%% Native os_mon services + Phoenix LiveDashboard callback probe.
%%
%% This proves the following through DREAM's real loader, interpreter,
%% scheduler, and hosted-service path:
%%
%%   1. application:ensure_all_started(os_mon) starts registered native
%%      cpu_sup, memsup, and disksup workers beneath OTP's real supervisor.
%%      They restart, cache samples, manage alarms, and stop with the
%%      application without relying on OTP's C port programs.
%%
%%   2. The EXACT MFA sequence Phoenix LiveDashboard's `os_mon_callback/0`
%%      runs returns real (non-dummy) data of sane shape and range. Verified
%%      against phoenix_live_dashboard's system_info.ex::os_mon_callback/0:
%%
%%        cpu_per_core = cpu_sup:util([detailed, per_cpu])
%%        disk         = disksup:get_disk_data()
%%        cpu_avg1     = cpu_sup:avg1()
%%        cpu_avg5     = cpu_sup:avg5()
%%        cpu_avg15    = cpu_sup:avg15()
%%        cpu_nprocs   = cpu_sup:nprocs()
%%        system_mem   = memsup:get_system_memory_data()
%%
%%   3. Public and service protocols share application configuration.
%%
%% Values (load, util%, mem bytes, disk usage) are nondeterministic, so the
%% probe pins SHAPE + invariant RANGES (the same discipline O-1..O-5 use), not
%% exact equality. Each step is a pattern match / guard that crashes loudly on
%% violation, so the Rust harness gets a precise blocker if anything regresses.
%%
%% OTP source authority:
%%   os_mon.erl    start/2, init/1 (the supervisor + childspecs)
%%   cpu_sup.erl   avg1/avg5/avg15/nprocs (get_uint32_measurement + sunify),
%%                 util/1 (cpu_util_rel -> {Cpus,Busy,NonBusy,Misc})
%%   memsup.erl    get_system_memory_data/0 (?EXT_MEM_MAP, bytes proplist)
%%   disksup.erl   get_disk_data/0 ({Id, KiBTotal, Capacity})
-module(os_mon_callback_probe).

-export([run/0, largest_process_across_schedulers/0,
         sibling_memory_candidate/0, shutdown_snapshot/0]).

run() ->
    %% Configuration is application-owned even though collection is native.
    %% Set non-default values before startup so this probe catches a backend
    %% that merely hard-codes OTP's defaults.
    ok = application:set_env(os_mon, memory_check_interval, 3),
    ok = application:set_env(os_mon, memsup_helper_timeout, 8),
    ok = application:set_env(os_mon, system_memory_high_watermark, 0.42),
    ok = application:set_env(os_mon, process_memory_high_watermark, 0.13),
    ok = application:set_env(os_mon, memsup_system_only, false),
    %% Long enough that no collection tick can land inside this probe's run.
    %% The cached-read assertions below require that: disksup refreshes on its
    %% interval timer, so a tick between two get_disk_data calls makes them
    %% differ legitimately, in OTP as much as here. Still a non-default value
    %% (OTP's default is 30 minutes), which is what this block is checking.
    ok = application:set_env(os_mon, disk_space_check_interval, {second, 900}),
    ok = application:set_env(os_mon, disk_almost_full_threshold, 0.27),

    %% OTP validates setters before discovering that the service is stopped,
    %% then returns `ok` without retaining the value. Getters still read the
    %% application environment through os_mon:dummy_reply/2.
    ok = memsup:set_check_interval(9),
    ok = disksup:set_check_interval(9),
    180000 = memsup:get_check_interval(),
    900000 = disksup:get_check_interval(),

    %% ----- Step 1: the :os_mon application starts cleanly -----
    %% ensure_all_started returns {ok, Started} where Started lists every
    %% application started in dependency order (os_mon has no app deps beyond
    %% kernel/stdlib which are already up, so Started = [os_mon]). A crash in
    %% os_mon:start/2 or a failing child would surface as {error, _} here.
    {ok, Started} = application:ensure_all_started(os_mon),
    true = lists:member(os_mon, Started),

    %% os_mon must now appear in the running-applications list (the same check
    %% os_mon:call/3 uses to decide started-vs-not-started).
    Running = application:which_applications(),
    {value, _} = lists:keysearch(os_mon, 1, Running),

    %% DREAM keeps OTP's observable service topology even though collection is
    %% implemented in Rust. Each child is supervised under its usual local
    %% name, so direct gen_server clients and supervision tooling still work.
    CpuSup = whereis(cpu_sup),
    MemSup = whereis(memsup),
    DiskSup = whereis(disksup),
    true = is_pid(CpuSup),
    true = is_pid(MemSup),
    true = is_pid(DiskSup),
    Children = supervisor:which_children(os_mon_sup),
    ok = check_child(Children, cpu_sup),
    ok = check_child(Children, memsup),
    ok = check_child(Children, disksup),

    %% The public OTP modules are ordinary clients of the registered workers.
    %% Direct and public reads therefore observe the same cached sample between
    %% collection ticks.
    DirectDisk = gen_server:call(disksup, get_disk_data),
    DirectDisk = gen_server:call(disksup, get_disk_data),
    DirectDisk = disksup:get_disk_data(),
    DirectMem = gen_server:call(memsup, get_memory_data),
    DirectMem = memsup:get_memory_data(),
    180000 = gen_server:call(memsup, get_check_interval),
    900000 = gen_server:call(disksup, get_check_interval),
    DirectAvg1 = gen_server:call(cpu_sup, "1"),
    true = (is_integer(DirectAvg1) andalso DirectAvg1 >= 0),

    %% ----- Step 2: the LiveDashboard os_mon_callback/0 MFA sequence -----
    %% cpu_sup:util([detailed, per_cpu]) -- one util_desc per logical CPU,
    %% each {N, Busy, NonBusy, Misc} where Busy/NonBusy are [{State, Share}]
    %% lists (detailed) and N is the integer CPU index (per_cpu).
    %% First util call is "since boot" (OTP documents it as garbage); the
    %% dashboard tolerates that. We just assert the structural shape here.
    CpuPerCore = cpu_sup:util([detailed, per_cpu]),
    true = is_list(CpuPerCore),
    true = (length(CpuPerCore) >= 1),
    ok = check_per_core(CpuPerCore),

    %% cpu_sup keeps a utilization baseline per caller and monitors that caller
    %% so the baseline is removed when it exits. This uses the ordinary BEAM
    %% monitor protocol, including when caller and worker live on different
    %% local schedulers.
    Parent = self(),
    CpuCaller = spawn(fun() ->
        _ = cpu_sup:util(),
        Parent ! {cpu_sampled, self()},
        receive stop -> ok end
    end),
    receive
        {cpu_sampled, CpuCaller} -> ok
    after 1000 ->
        exit(cpu_sample_timeout)
    end,
    {monitors, CpuMonitors} =
        case process_info(CpuSup, monitors) of
            {monitors, _} = CpuMonitorInfo -> CpuMonitorInfo;
            CpuMonitorFailure ->
                CurrentCpuSup = whereis(cpu_sup),
                CurrentCpuStatus = case CurrentCpuSup of
                    undefined -> undefined;
                    _ -> process_info(CurrentCpuSup, status)
                end,
                error({cpu_monitor_identity_failure, CpuMonitorFailure,
                       {cached, CpuSup, process_info(CpuSup, status)},
                       {current, CurrentCpuSup, CurrentCpuStatus}})
        end,
    true = lists:member({process, CpuCaller}, CpuMonitors),
    CpuCallerMonitor = monitor(process, CpuCaller),
    CpuCaller ! stop,
    receive
        {'DOWN', CpuCallerMonitor, process, CpuCaller, normal} -> ok
    after 1000 ->
        exit(cpu_caller_down_timeout)
    end,
    ok = wait_for_no_process_monitor(CpuSup, CpuCaller, 100),

    %% disksup:get_disk_data() -- non-empty list of {Id, KiBTotal, Capacity}.
    Disk = disksup:get_disk_data(),
    true = is_list(Disk),
    true = (length(Disk) >= 1),
    ok = check_disk(Disk),

    %% cpu_sup load averages -- non-negative integers = round(loadN * 256).
    Avg1 = cpu_sup:avg1(),
    Avg5 = cpu_sup:avg5(),
    Avg15 = cpu_sup:avg15(),
    true = (is_integer(Avg1) andalso Avg1 >= 0),
    true = (is_integer(Avg5) andalso Avg5 >= 0),
    true = (is_integer(Avg15) andalso Avg15 >= 0),

    %% cpu_sup:nprocs() -- total scheduling-entity count, at least 1 on a
    %% live host.
    NProcs = cpu_sup:nprocs(),
    true = (is_integer(NProcs) andalso NProcs >= 1),

    %% memsup:get_system_memory_data() -- the bytes proplist the dashboard's
    %% memory page reads. Required keys present; total >= free; all values
    %% non-negative byte-scale integers.
    SystemMem = memsup:get_system_memory_data(),
    true = is_list(SystemMem),
    ok = check_system_mem(SystemMem),

    %% ----- Step 3: the remaining public-API getters PromEx / monitoring -----
    %% These are not on the LiveDashboard hot path but are part of the os_mon
    %% public surface; they call the same workers as the direct protocol and
    %% must return OTP-faithful shapes (verified against the live OTP oracle).

    %% memsup:get_memory_data/0 -> {Total, Allocated, {WorstPid, Bytes}}. On the
    %% native worker asks its scheduler for the largest-memory process (matching
    %% OTP's memsup.erl get_worst_memory_user/0 -> process_info(Pid, memory)), so
    %% Worst is the {Pid, Bytes} pair. Exact values are nondeterministic, so we
    %% pin shape and invariant ranges.
    {MemTotal, MemAlloc, {WorstPid, WorstBytes}} = DirectMem,
    true = (is_integer(MemTotal) andalso MemTotal > 0),
    true = (is_integer(MemAlloc) andalso MemAlloc >= 0 andalso MemAlloc =< MemTotal),
    true = is_pid(WorstPid),
    true = (is_integer(WorstBytes) andalso WorstBytes >= 0),

    %% memsup:get_os_wordsize/0 -> 32 | 64 (64 on this host).
    Wordsize = memsup:get_os_wordsize(),
    true = (Wordsize =:= 32 orelse Wordsize =:= 64),

    %% Startup reads the os_mon application environment. Public setters update
    %% the running service and getters expose OTP's documented units.
    180000 = memsup:get_check_interval(),
    8 = memsup:get_helper_timeout(),
    42 = memsup:get_sysmem_high_watermark(),
    13 = memsup:get_procmem_high_watermark(),
    900000 = disksup:get_check_interval(),
    27 = disksup:get_almost_full_threshold(),

    ok = memsup:set_check_interval(2),
    120000 = memsup:get_check_interval(),
    ok = memsup:set_helper_timeout(7),
    7 = memsup:get_helper_timeout(),
    ok = memsup:set_sysmem_high_watermark(0.371),
    37 = memsup:get_sysmem_high_watermark(),
    ok = memsup:set_procmem_high_watermark(0),
    0 = memsup:get_procmem_high_watermark(),
    120000 = gen_server:call(memsup, get_check_interval),
    7 = gen_server:call(memsup, get_helper_timeout),
    37 = gen_server:call(memsup, get_sysmem_high_watermark),
    0 = gen_server:call(memsup, get_procmem_high_watermark),

    ok = disksup:set_check_interval({second, 7}),
    7000 = disksup:get_check_interval(),
    ok = disksup:set_check_interval({2, 3}),
    1500 = disksup:get_check_interval(),
    ok = disksup:set_almost_full_threshold(0.374),
    37 = disksup:get_almost_full_threshold(),
    1500 = gen_server:call(disksup, get_check_interval),
    37 = gen_server:call(disksup, get_almost_full_threshold),

    %% The direct worker protocol accepts the same two interval forms as OTP:
    %% bare integers are minutes, while tuples name their time unit.
    ok = gen_server:call(disksup, {set_check_interval, {second, 6}}),
    6000 = gen_server:call(disksup, get_check_interval),
    6000 = disksup:get_check_interval(),
    ok = gen_server:call(disksup, {set_check_interval, 2}),
    120000 = gen_server:call(disksup, get_check_interval),
    120000 = disksup:get_check_interval(),

    ok = expect_badarg(fun() -> memsup:set_check_interval(0) end),
    ok = expect_badarg(fun() -> memsup:set_helper_timeout(0) end),
    ok = expect_badarg(fun() -> memsup:set_sysmem_high_watermark(1.1) end),
    ok = expect_badarg(fun() -> memsup:set_procmem_high_watermark(-0.1) end),
    ok = expect_badarg(fun() -> disksup:set_check_interval({second, 0}) end),
    ok = expect_badarg(fun() -> disksup:set_almost_full_threshold(no) end),

    %% disksup:get_disk_info/0 -> [{Id, KiBTotal, KiBAvail, Capacity}] (OTP 26+);
    %% get_disk_info/1 -> the single-mount slice for a path.
    DiskInfo = disksup:get_disk_info(),
    true = is_list(DiskInfo),
    true = (length(DiskInfo) >= 1),
    ok = check_disk_info(DiskInfo),
    RootInfo = disksup:get_disk_info("/"),
    true = is_list(RootInfo),
    ok = check_disk_info(RootInfo),

    %% alarm_handler permits duplicate IDs and clears one occurrence. A killed
    %% disksup cannot run terminate, so remove its existing disk alarms before
    %% proving restart; post-restart shutdown still must clear its own alarms.
    BeforeKillAlarms = alarm_handler:get_alarms(),
    lists:foreach(
        fun({{disk_almost_full, _} = Id, _}) -> alarm_handler:clear_alarm(Id);
           (_) -> ok
        end,
        BeforeKillAlarms),
    [] = [Id || {Id, _} <- alarm_handler:get_alarms(),
                alarm_matches(disk_almost_full, Id)],

    %% A permanent worker is restarted and re-registered by os_mon_sup.
    exit(DiskSup, kill),
    NewDiskSup = wait_for_restart(disksup, DiskSup, 100),
    true = is_pid(NewDiskSup),

    %% Alarm changes use alarm_handler's ordinary gen_event protocol. Leave
    %% both alarms active and prove application shutdown clears them through
    %% the native services' terminate callbacks.
    ok = gen_server:call(disksup, {set_threshold, 0}),
    disksup ! timeout,
    ok = wait_for_alarm(disk_almost_full, 100),
    ok = gen_server:call(memsup, {set_sys_hw, 0.0}),
    memsup ! time_to_collect,
    ok = wait_for_alarm(system_memory_high_watermark, 100),

    ok = application:stop(os_mon),
    undefined = whereis(cpu_sup),
    undefined = whereis(memsup),
    undefined = whereis(disksup),
    ok = wait_for_no_os_mon_alarms(100),

    %% Assemble the exact map LiveDashboard's os_mon_callback/0 returns, so a
    %% shape regression in any field fails the build map construction.
    _Result = #{
        cpu_avg1 => Avg1,
        cpu_avg5 => Avg5,
        cpu_avg15 => Avg15,
        cpu_nprocs => NProcs,
        cpu_per_core => CpuPerCore,
        disk => Disk,
        system_mem => SystemMem
    },
    ok.

%% A real two-scheduler regression for memsup's node-wide worst-process scan.
%%
%% The native memsup worker is installed on scheduler 1. The Rust harness uses
%% host-runtime's existing worker-service composition seam to admit
%% sibling_memory_candidate/0 directly on scheduler 2. Ordinary Erlang children
%% remain pinned to their parent's owner. The candidate is deliberately large
%% enough to dominate the sample.
largest_process_across_schedulers() ->
    2 = erlang:system_info(schedulers),
    2 = erlang:system_info(schedulers_online),
    %% Finish the startup collection before requesting a fresh sample.
    {_, _, _} = memsup:get_memory_data(),
    CandidateStarted = erlang:monotonic_time(millisecond),
    WorstPid = wait_for_sibling_memory_candidate(CandidateStarted + 30000),
    erlang:display({sibling_memory_candidate_ready_ms,
                    erlang:monotonic_time(millisecond) - CandidateStarted}),
    erlang:display({memsup_probe_report,
                    erlang:monotonic_time(millisecond) - CandidateStarted}),
    WorstPid ! {report, self()},
    WorstBytes = receive
        {sibling_memory_candidate, WorstPid, 2, Bytes} ->
            Bytes;
        {sibling_memory_candidate, WorstPid, SchedulerId, _Bytes} ->
            exit({wrong_sibling_scheduler, SchedulerId})
    after 10000 ->
        exit(sibling_memory_candidate_timeout)
    end,
    erlang:display({memsup_probe_fresh_scan,
                    erlang:monotonic_time(millisecond) - CandidateStarted}),
    memsup ! time_to_collect,
    Deadline = erlang:monotonic_time(millisecond) + 20000,
    ok = wait_for_worst_process(WorstPid, WorstBytes, Deadline),
    erlang:display({memsup_probe_stop,
                    erlang:monotonic_time(millisecond) - CandidateStarted}),
    Ref = monitor(process, WorstPid),
    WorstPid ! stop,
    receive
        {'DOWN', Ref, process, WorstPid, normal} -> ok
    after 10000 ->
        exit(sibling_memory_candidate_stop_timeout)
    end,
    erlang:display({memsup_probe_app_stop,
                    erlang:monotonic_time(millisecond) - CandidateStarted}),
    ok = application:stop(os_mon),
    erlang:display({memsup_probe_app_stopped,
                    erlang:monotonic_time(millisecond) - CandidateStarted}),
    undefined = whereis(cpu_sup),
    undefined = whereis(memsup),
    undefined = whereis(disksup),
    ok.

sibling_memory_candidate() ->
    Payload = make_payload(200000, []),
    %% This name denotes a completed payload and readiness to receive report.
    true = register(dreamvm_memsup_sibling_candidate, self()),
    receive
        {report, Parent} ->
            {memory, Bytes} = process_info(self(), memory),
            Parent ! {sibling_memory_candidate, self(),
                      erlang:system_info(scheduler_id), Bytes},
            receive
                stop -> length(Payload)
            after 60000 ->
                length(Payload)
            end
    end.

wait_for_sibling_memory_candidate(Deadline) ->
    case whereis(dreamvm_memsup_sibling_candidate) of
        Pid when is_pid(Pid) -> Pid;
        undefined ->
            case erlang:monotonic_time(millisecond) >= Deadline of
                true -> exit(sibling_memory_candidate_not_ready);
                false ->
                    receive after 10 -> ok end,
                    wait_for_sibling_memory_candidate(Deadline)
            end
    end.

make_payload(0, Acc) ->
    Acc;
make_payload(Count, Acc) ->
    make_payload(Count - 1, [Count | Acc]).

%% memsup's largest-process scan is asynchronous: `time_to_collect` starts a
%% node-wide fan-out across every scheduler, and `get_memory_data/0` keeps
%% returning the cached tuple until every scheduler has contributed and the scan
%% result lands. Poll against a wall-clock deadline rather than a fixed attempt
%% count: under the full parallel test suite the schedulers are saturated, which
%% stretches every `receive after` far past its nominal delay, so an
%% attempt-counted budget could expire while the (eventual, never dropped) scan
%% is still in flight. The 20s deadline the caller passes stays under its own 30s
%% eval cap, so a genuinely stuck scan still surfaces as a bounded failure.
wait_for_worst_process(Pid, MinimumBytes, Deadline) ->
    case memsup:get_memory_data() of
        {_, _, {Pid, Bytes}} when Bytes >= MinimumBytes ->
            ok;
        _Other ->
            case erlang:monotonic_time(millisecond) >= Deadline of
                true ->
                    exit(memsup_largest_process_timeout);
                false ->
                    receive after 20 -> ok end,
                    wait_for_worst_process(Pid, MinimumBytes, Deadline)
            end
    end.

check_child(Children, Id) ->
    case lists:keyfind(Id, 1, Children) of
        {Id, Pid, worker, [Id]} when is_pid(Pid) -> ok;
        Other -> {bad_child, Id, Other}
    end.

wait_for_restart(_Name, _OldPid, 0) ->
    timeout;
wait_for_restart(Name, OldPid, Attempts) ->
    case whereis(Name) of
        Pid when is_pid(Pid), Pid =/= OldPid -> Pid;
        _ ->
            receive after 5 -> ok end,
            wait_for_restart(Name, OldPid, Attempts - 1)
    end.

wait_for_no_process_monitor(_Service, _Caller, 0) ->
    timeout;
wait_for_no_process_monitor(Service, Caller, Attempts) ->
    case process_info(Service, monitors) of
        {monitors, Monitors} ->
            case lists:member({process, Caller}, Monitors) of
                false -> ok;
                true ->
                    receive after 5 -> ok end,
                    wait_for_no_process_monitor(Service, Caller, Attempts - 1)
            end
    end.

wait_for_alarm(_Id, 0) ->
    timeout;
wait_for_alarm(Id, Attempts) ->
    case lists:any(fun({AlarmId, _}) -> alarm_matches(Id, AlarmId) end,
                   alarm_handler:get_alarms()) of
        true -> ok;
        false ->
            receive after 5 -> ok end,
            wait_for_alarm(Id, Attempts - 1)
    end.

alarm_matches(disk_almost_full, {disk_almost_full, _Mount}) -> true;
alarm_matches(Id, Id) -> true;
alarm_matches(_, _) -> false.

wait_for_no_os_mon_alarms(0) ->
    error({os_mon_alarm_cleanup_timeout, alarm_handler:get_alarms()});
wait_for_no_os_mon_alarms(Attempts) ->
    HasAlarm = lists:any(
        fun({AlarmId, _}) ->
            alarm_matches(disk_almost_full, AlarmId) orelse
            alarm_matches(system_memory_high_watermark, AlarmId) orelse
            alarm_matches(process_memory_high_watermark, AlarmId)
        end,
        alarm_handler:get_alarms()),
    case HasAlarm of
        false -> ok;
        true ->
            receive after 5 -> ok end,
            wait_for_no_os_mon_alarms(Attempts - 1)
    end.

expect_badarg(Fun) ->
    case catch Fun() of
        {'EXIT', {badarg, _}} -> ok;
        Other -> {expected_badarg, Other}
    end.

%% disksup:get_disk_info/0,1 entries are {Id::string(), KiBTotal::int,
%% KiBAvail::int, Cap::int} with 0 =< Cap =< 100 (OTP 26+). KiBTotal/KiBAvail
%% may be 0 for an unresolvable path, so we only bound them as non-negative.
check_disk_info([]) ->
    ok;
check_disk_info([{Id, KiBTotal, KiBAvail, Cap} | Rest])
        when is_list(Id), is_integer(KiBTotal), KiBTotal >= 0,
             is_integer(KiBAvail), KiBAvail >= 0,
             is_integer(Cap), Cap >= 0, Cap =< 100 ->
    check_disk_info(Rest).

%% Each per_cpu util_desc is {N, Busy, NonBusy, Misc}; N an integer index,
%% Busy/NonBusy [{State::atom(), Share::number()}] lists, Misc = [].
check_per_core([]) ->
    ok;
check_per_core([{N, Busy, NonBusy, Misc} | Rest])
        when is_integer(N), is_list(Busy), is_list(NonBusy), is_list(Misc) ->
    ok = check_state_shares(Busy),
    ok = check_state_shares(NonBusy),
    check_per_core(Rest).

check_state_shares([]) ->
    ok;
check_state_shares([{State, Share} | Rest])
        when is_atom(State), is_number(Share), Share >= 0 ->
    check_state_shares(Rest).

%% disksup:get_disk_data/0 entries are {Id::string(), KiBTotal::int, Cap::int}
%% with 0 =< Cap =< 100 and KiBTotal > 0 on a real mount.
check_disk([]) ->
    ok;
check_disk([{Id, KiBTotal, Cap} | Rest])
        when is_list(Id), is_integer(KiBTotal), KiBTotal > 0,
             is_integer(Cap), Cap >= 0, Cap =< 100 ->
    check_disk(Rest).

%% memsup proplist: required keys present, every value a non-negative integer,
%% total_memory >= free_memory, system_total_memory == total_memory on Linux.
check_system_mem(Pairs) ->
    {total_memory, Total} = lists:keyfind(total_memory, 1, Pairs),
    {free_memory, Free} = lists:keyfind(free_memory, 1, Pairs),
    {system_total_memory, SysTotal} = lists:keyfind(system_total_memory, 1, Pairs),
    true = (is_integer(Total) andalso Total > 0),
    true = (is_integer(Free) andalso Free >= 0 andalso Free =< Total),
    true = (SysTotal =:= Total),
    ok = check_non_neg_ints(Pairs),
    ok.

check_non_neg_ints([]) ->
    ok;
check_non_neg_ints([{K, V} | Rest]) when is_atom(K), is_integer(V), V >= 0 ->
    check_non_neg_ints(Rest).

%% Failure-only harness query, never repeats application shutdown.
shutdown_snapshot() ->
    [case whereis(Name) of
         undefined -> {Name, undefined};
         Pid -> {Name, Pid,
                 process_info(Pid, [status, current_function,
                                    message_queue_len, messages, links])}
     end || Name <- [application_controller, os_mon_sup,
                     cpu_sup, memsup, disksup]].
