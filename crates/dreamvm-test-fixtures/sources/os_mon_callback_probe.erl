%% os_mon application no-op + Phoenix LiveDashboard callback probe (O-6).
%%
%% Two things this proves end-to-end through DREAM's real dispatch surface:
%%
%%   1. application:ensure_all_started(os_mon) SUCCEEDS on DREAM without the
%%      C port programs. OTP's os_mon application (os_mon.erl, start/2) starts
%%      a supervisor whose children are the cpu_sup / memsup / disksup
%%      gen_servers. On DREAM the public-API MFAs are served natively by the
%%      `try_intercept_os_mon` dispatch intercept, so the app must still start
%%      cleanly for apps that LIST os_mon as a dependency (LiveDashboard,
%%      PromEx) to boot.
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

-export([run/0]).

run() ->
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
    %% public surface; they go through the SAME dispatch intercept and must
    %% return OTP-faithful shapes (verified against the live OTP 29.0.1 oracle).

    %% memsup:get_memory_data/0 -> {Total, Allocated, {WorstPid, Bytes}}. On the
    %% real interp path DREAM runs the scheduler's process-table scan for the
    %% largest-memory process (matching OTP's memsup.erl get_worst_memory_user/0
    %% -> process_info(Pid, memory)), so Worst is the {Pid, Bytes} pair -- the
    %% same shape OTP's default config returns. (The bare BifTable-dispatch path,
    %% which has no process table, still yields the atom `undefined`; that
    %% fallback is pinned by the os_mon_dispatch unit test.) Exact WorstPid/Bytes
    %% are nondeterministic, so we pin SHAPE + invariant ranges.
    {MemTotal, MemAlloc, {WorstPid, WorstBytes}} = memsup:get_memory_data(),
    true = (is_integer(MemTotal) andalso MemTotal > 0),
    true = (is_integer(MemAlloc) andalso MemAlloc >= 0 andalso MemAlloc =< MemTotal),
    true = is_pid(WorstPid),
    true = (is_integer(WorstBytes) andalso WorstBytes >= 0),

    %% memsup:get_os_wordsize/0 -> 32 | 64 (64 on this host).
    Wordsize = memsup:get_os_wordsize(),
    true = (Wordsize =:= 32 orelse Wordsize =:= 64),

    %% memsup:get_check_interval/0 -> minutes_to_ms(memory_check_interval),
    %% default 1 minute = 60000 ms. NOT intercepted: it runs OTP's real
    %% memsup.erl, whose get_check_interval/0 does os_mon:call(memsup, ...).
    %% Since DREAM's no-op os_mon supervisor starts no memsup gen_server, that
    %% call raises {noproc,...}, which os_mon:call/3 catches and answers from
    %% memsup:dummy_reply(get_check_interval) = minutes_to_ms(1) = 60000. So
    %% the OTP fallthrough already yields the BEAM-faithful value -- verified
    %% against the live OTP 29.0.1 oracle (memsup:get_check_interval => 60000).
    60000 = memsup:get_check_interval(),

    %% disksup config getters -> the OTP default-config integers.
    1800000 = disksup:get_check_interval(),
    80 = disksup:get_almost_full_threshold(),

    %% disksup:get_disk_info/0 -> [{Id, KiBTotal, KiBAvail, Capacity}] (OTP 26+);
    %% get_disk_info/1 -> the single-mount slice for a path.
    DiskInfo = disksup:get_disk_info(),
    true = is_list(DiskInfo),
    true = (length(DiskInfo) >= 1),
    ok = check_disk_info(DiskInfo),
    RootInfo = disksup:get_disk_info("/"),
    true = is_list(RootInfo),
    ok = check_disk_info(RootInfo),

    %% memsup watermark + helper-timeout getters. These route through OTP's
    %% os_mon:call(memsup, ...). Unlike disksup's config getters, os_mon's
    %% default env has start_memsup=true, so a missing memsup gen_server makes
    %% os_mon:call/3 RE-RAISE {noproc,...} (the `startp -> true` branch) instead
    %% of falling to dummy_reply. DREAM therefore intercepts each natively and
    %% serves the OTP default-config integer (the value the booted gen_server
    %% would have returned). Pinned exactly against the live OTP 29.0.1 oracle:
    %%   get_sysmem_high_watermark  => 80  (trunc(100 * 0.80))
    %%   get_procmem_high_watermark => 5   (trunc(100 * 0.05))
    %%   get_helper_timeout         => 30  (memsup_helper_timeout default)
    80 = memsup:get_sysmem_high_watermark(),
    5 = memsup:get_procmem_high_watermark(),
    30 = memsup:get_helper_timeout(),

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
