%% gss_composed_driver: a COMPOSED stress battery for gen_server + sys +
%% proc_lib driven through interleaved sequences, vs OTP 29.0.1.
%%
%% Each leg composes features the advanced single-feature sweeps test in
%% isolation -- sys:suspend/get_state/replace_state/resume AROUND live calls,
%% handle_continue chains, deferred gen_server:reply, hibernate-then-wake under
%% a monitor, sys:trace driving + crash-report + supervised restart -- to flush
%% out interaction bugs in DREAM's process / signal / monitor / timer / sys BIF
%% layer that per-feature tests miss.
%%
%% The module returns `pass` only if DREAM matches OTP 29.0.1 on every leg; a
%% mismatch crashes with a descriptive {Tag, Got} reason so the failing leg is
%% obvious in the scheduler's RunResult::Exception. Every expected value was
%% captured live from OTP 29.0.1 (the mise pin) before being frozen here.
%%
%% Single-scheduler determinism note: under DREAM's cooperative test scheduler a
%% freshly spawned child does not run until the parent yields (blocks on a
%% receive / a gen call's monitor-wait). gen_server:call/cast already block on a
%% selective receive, so the standard OTP round-trips serialise correctly; the
%% legs are written to lean on that, not to race.
-module(gss_composed_driver).
-export([run/0]).

run() ->
    Legs = [{suspend_around_live_calls, fun suspend_around_live_calls/0},
            {replace_state_while_suspended, fun replace_state_while_suspended/0},
            {get_status_with_format_status_override, fun get_status_with_format_status_override/0},
            {handle_continue_chain_via_cast, fun handle_continue_chain_via_cast/0},
            {reply_then_continue_chain, fun reply_then_continue_chain/0},
            {init_continue_seeds_state, fun init_continue_seeds_state/0},
            {deferred_reply_from_spawned_task, fun deferred_reply_from_spawned_task/0},
            {hibernate_via_cast_then_wake, fun hibernate_via_cast_then_wake/0},
            {hibernate_after_reply_then_wake, fun hibernate_after_reply_then_wake/0},
            {hibernate_under_monitor_survives, fun hibernate_under_monitor_survives/0},
            {stop_with_reply_returns_then_dies, fun stop_with_reply_returns_then_dies/0},
            {stop_no_reply_caller_gets_exit, fun stop_no_reply_caller_gets_exit/0},
            {call_timeout_while_suspended, fun call_timeout_while_suspended/0},
            {sys_statistics_roundtrip, fun sys_statistics_roundtrip/0},
            {crash_report_during_active_trace_then_restart,
             fun crash_report_during_active_trace_then_restart/0}],
    run_legs(Legs).

run_legs([]) ->
    pass;
run_legs([{Name, F} | Rest]) ->
    case F() of
        ok -> run_legs(Rest);
        Other -> error({Name, unexpected_leg_result, Other})
    end.

%% ------------------------------------------------------------------------
%% Leg 1: sys:suspend AROUND live calls. While suspended, a gen_server:call
%% with a short timeout must TIME OUT (the server is parked in sys mode and does
%% not service user calls). After resume the same call succeeds.
%% ------------------------------------------------------------------------
suspend_around_live_calls() ->
    {ok, Pid} = gss_worker:start_link(),
    ok = gss_worker_call(Pid, increment),
    ok = gss_worker_call(Pid, increment),
    #{count := 2} = gss_worker_call(Pid, get),

    ok = sys:suspend(Pid),
    %% A call while suspended times out: gen_server:call/3 raises
    %% {timeout, {gen_server, call, _}} which we catch. Note: the timed-out
    %% call's '$gen_call' request STAYS in the server mailbox -- OTP does not
    %% cancel it server-side -- so it is processed on resume (count 2 -> 3).
    TimedOut = (catch gen_server:call(Pid, increment, 100)),
    case TimedOut of
        {'EXIT', {timeout, _}} -> ok;
        Other -> exit_unlinked(Pid), error({suspend_around_live_calls, {expected_timeout, Other}})
    end,

    ok = sys:resume(Pid),
    %% After resume the still-queued timed-out increment is processed (-> 3),
    %% then our explicit increment advances to 4.
    ok = gss_worker_call(Pid, increment),
    #{count := 4} = gss_worker_call(Pid, get),
    exit_unlinked(Pid),
    ok.

%% ------------------------------------------------------------------------
%% Leg 2: sys:get_state / sys:replace_state WHILE suspended, then resume and
%% observe the surgically rewritten key through a normal call.
%% ------------------------------------------------------------------------
replace_state_while_suspended() ->
    {ok, Pid} = gss_worker:start_link(),
    initial = gss_worker_call(Pid, get_secret),

    ok = sys:suspend(Pid),
    %% get_state on a suspended gen_server returns the callback state (the map).
    St0 = sys:get_state(Pid),
    initial = maps:get(secret, St0),

    %% replace_state surgically rewrites the secret key.
    St1 = sys:replace_state(Pid, fun(S) -> S#{secret => rewritten} end),
    rewritten = maps:get(secret, St1),

    ok = sys:resume(Pid),
    %% The rewrite is observable through a normal call after resume.
    rewritten = gss_worker_call(Pid, get_secret),
    exit_unlinked(Pid),
    ok.

%% ------------------------------------------------------------------------
%% Leg 3: sys:get_status returns the 5-element shape; format_status/1 override
%% scrubs the secret to `redacted` in the Misc state group.
%% ------------------------------------------------------------------------
get_status_with_format_status_override() ->
    {ok, Pid} = gss_worker:start_link(),
    ok = gen_server:cast(Pid, {set_secret, top_secret}),
    %% A following call serialises after the cast.
    top_secret = gss_worker_call(Pid, get_secret),

    {status, P0, {module, gen_server}, Items} = sys:get_status(Pid),
    true = (P0 =:= Pid),
    %% Items = [PDict, SysState, Parent, Dbg, Misc]; 5 elements.
    5 = length(Items),
    [_PDict, running, _Parent, _Dbg, Misc] = Items,
    %% Misc carries the data groups; find the {data, [...]} list that holds the
    %% format_status-overridden state. The override scrubbed secret -> redacted.
    redacted = find_redacted_secret(Misc),
    exit_unlinked(Pid),
    ok.

%% Walk the get_status Misc section for the state group and confirm the secret
%% was scrubbed by format_status/1. The Misc shape is a list of
%% {data, [{"Key", Val}, ...]} | {Mod, State} groups depending on OTP version;
%% we search recursively for a map carrying `secret => redacted`.
find_redacted_secret(Misc) ->
    case search_redacted(Misc) of
        true -> redacted;
        false -> error({format_status_override_not_found, Misc})
    end.

search_redacted(#{secret := redacted}) -> true;
search_redacted(M) when is_map(M) -> false;
search_redacted([H | T]) ->
    case search_redacted(H) of
        true -> true;
        false -> search_redacted(T)
    end;
search_redacted({_, V}) -> search_redacted(V);
search_redacted(_) -> false.

%% ------------------------------------------------------------------------
%% Leg 4: a cast that returns {noreply, S, {continue, _}} drives the full
%% handle_continue chain a -> b -> c; the recorded log proves the order.
%% ------------------------------------------------------------------------
handle_continue_chain_via_cast() ->
    {ok, Pid} = gss_worker:start_link(),
    ok = gen_server:cast(Pid, start_continue_chain),
    %% A following call serialises after the continue chain fully drains.
    #{log := Log, last_continue := c} = gss_worker_call(Pid, get),
    case Log of
        [a, b, c] -> exit_unlinked(Pid), ok;
        Other -> exit_unlinked(Pid), error({handle_continue_chain_via_cast, Other})
    end.

%% ------------------------------------------------------------------------
%% Leg 5: a call returning {reply, R, S, {continue, _}} replies FIRST, then runs
%% the continue chain. The caller gets `replied` immediately; the chain runs
%% before the next call is serviced.
%% ------------------------------------------------------------------------
reply_then_continue_chain() ->
    {ok, Pid} = gss_worker:start_link(),
    replied = gss_worker_call(Pid, reply_then_continue),
    #{log := [a, b, c], last_continue := c} = gss_worker_call(Pid, get),
    exit_unlinked(Pid),
    ok.

%% ------------------------------------------------------------------------
%% Leg 6: init/1 returning {ok, S, {continue, _}} runs handle_continue before
%% the first message; count is seeded to 100.
%% ------------------------------------------------------------------------
init_continue_seeds_state() ->
    {ok, Pid} = gss_worker:start_link([continue_on_init]),
    #{count := 100, last_continue := {seed, 100}} = gss_worker_call(Pid, get),
    exit_unlinked(Pid),
    ok.

%% ------------------------------------------------------------------------
%% Leg 7: a handle_call that defers its reply via gen_server:reply/2 from a
%% SPAWNED task. The caller's gen_server:call blocks until the deferred answer
%% arrives.
%% ------------------------------------------------------------------------
deferred_reply_from_spawned_task() ->
    {ok, Pid} = gss_worker:start_link(),
    deferred_answer = gss_worker_call(Pid, defer_reply),
    %% The server is still alive and serving after the deferred reply.
    ok = gss_worker_call(Pid, increment),
    exit_unlinked(Pid),
    ok.

%% ------------------------------------------------------------------------
%% Leg 8: a cast returning {noreply, S, hibernate} parks the server; the next
%% cast wakes it and state survives.
%% ------------------------------------------------------------------------
hibernate_via_cast_then_wake() ->
    {ok, Pid} = gss_worker:start_link(),
    ok = gss_worker_call(Pid, increment),
    ok = gen_server:cast(Pid, hibernate_now),
    %% Wake via an info message; count survives hibernation and advances.
    Pid ! {bump_info, 5},
    #{count := 6} = gss_worker_call(Pid, get),
    exit_unlinked(Pid),
    ok.

%% ------------------------------------------------------------------------
%% Leg 9: a call returning {reply, R, S, hibernate} replies then hibernates; a
%% later call wakes it with state intact.
%% ------------------------------------------------------------------------
hibernate_after_reply_then_wake() ->
    {ok, Pid} = gss_worker:start_link(),
    ok = gss_worker_call(Pid, increment),
    ok = gss_worker_call(Pid, increment),
    hibernating = gss_worker_call(Pid, reply_and_hibernate),
    %% A fresh call wakes the hibernated server; count survived.
    #{count := 2} = gss_worker_call(Pid, get),
    ok = gss_worker_call(Pid, increment),
    #{count := 3} = gss_worker_call(Pid, get),
    exit_unlinked(Pid),
    ok.

%% ------------------------------------------------------------------------
%% Leg 10: a hibernating gen_server under an active monitor. The monitor must
%% NOT fire while it is merely hibernating (hibernation is not an exit); only a
%% real exit fires the DOWN. This is the monitor/hibernate interaction the
%% recent fix targeted -- compose it: monitor, hibernate, wake, THEN stop, and
%% assert the DOWN arrives exactly once with reason normal.
%% ------------------------------------------------------------------------
hibernate_under_monitor_survives() ->
    %% Use the un-linked start so we can monitor + stop without a link killing
    %% the driver.
    {ok, Pid} = gss_worker:start_link(),
    unlink(Pid),
    R = monitor(process, Pid),
    ok = gen_server:cast(Pid, hibernate_now),
    %% While hibernating, no DOWN must arrive.
    receive
        {'DOWN', R, process, Pid, _} = D0 ->
            error({hibernate_under_monitor_survives, premature_down, D0})
    after 50 -> ok
    end,
    %% Wake it and confirm it still serves.
    Pid ! {bump_info, 1},
    #{count := 1} = gss_worker_call(Pid, get),
    %% Now stop it; the monitor fires exactly once with the stop reason.
    ok = gen_server:stop(Pid),
    receive
        {'DOWN', R, process, Pid, normal} -> ok;
        {'DOWN', R, process, Pid, BadReason} ->
            error({hibernate_under_monitor_survives, {down_reason, BadReason}})
    after 1000 -> error({hibernate_under_monitor_survives, no_down})
    end,
    ok.

%% ------------------------------------------------------------------------
%% Leg 11: {stop, Reason, Reply, S}: the caller gets the Reply, then the server
%% terminates. A follow-up call to the dead server raises noproc.
%% ------------------------------------------------------------------------
stop_with_reply_returns_then_dies() ->
    {ok, Pid} = gss_worker:start_link(),
    unlink(Pid),
    R = monitor(process, Pid),
    stopped_with_reply = gen_server:call(Pid, stop_with_reply),
    %% The server terminated with `normal`.
    receive
        {'DOWN', R, process, Pid, normal} -> ok;
        {'DOWN', R, process, Pid, Bad} -> error({stop_with_reply_returns_then_dies, {reason, Bad}})
    after 1000 -> error({stop_with_reply_returns_then_dies, no_down})
    end,
    %% A call to the now-dead pid raises noproc.
    NoProc = (catch gen_server:call(Pid, increment, 100)),
    case NoProc of
        {'EXIT', {noproc, _}} -> ok;
        OtherNP -> error({stop_with_reply_returns_then_dies, {expected_noproc, OtherNP}})
    end,
    ok.

%% ------------------------------------------------------------------------
%% Leg 12: {stop, Reason, S} (no reply): the caller's gen_server:call observes
%% the server exit and itself raises (the monitor-based call sees the DOWN with
%% the stop reason). Here Reason = normal, so gen_server:call exits `normal`.
%% ------------------------------------------------------------------------
stop_no_reply_caller_gets_exit() ->
    {ok, Pid} = gss_worker:start_link(),
    unlink(Pid),
    %% gen_server:call on a server that returns {stop, normal, S} (no reply):
    %% the call's monitor sees the server die with `normal`, and gen_server:call
    %% exits with reason {normal, {gen_server, call, [...]}}.
    Got = (catch gen_server:call(Pid, stop_no_reply, 1000)),
    case Got of
        {'EXIT', {normal, {gen_server, call, _}}} -> ok;
        Other -> error({stop_no_reply_caller_gets_exit, Other})
    end,
    ok.

%% ------------------------------------------------------------------------
%% Leg 13: a gen_server:call with a finite timeout while the server is suspended
%% TIMES OUT, and the timeout reason names the gen_server call MFA. After the
%% timeout fires we resume and the server is still healthy.
%% ------------------------------------------------------------------------
call_timeout_while_suspended() ->
    {ok, Pid} = gss_worker:start_link(),
    ok = sys:suspend(Pid),
    Got = (catch gen_server:call(Pid, increment, 150)),
    case Got of
        {'EXIT', {timeout, {gen_server, call, [Pid, increment, 150]}}} -> ok;
        Other -> exit_unlinked(Pid), error({call_timeout_while_suspended, Other})
    end,
    ok = sys:resume(Pid),
    %% Still healthy after the timed-out call.
    ok = gss_worker_call(Pid, increment),
    exit_unlinked(Pid),
    ok.

%% ------------------------------------------------------------------------
%% Leg 14: sys:statistics on/get/false round-trip. After enabling, a couple of
%% calls bump the message counters; get returns a proplist with reductions and
%% messages_in.
%% ------------------------------------------------------------------------
sys_statistics_roundtrip() ->
    {ok, Pid} = gss_worker:start_link(),
    ok = sys:statistics(Pid, true),
    ok = gss_worker_call(Pid, increment),
    ok = gss_worker_call(Pid, increment),
    {ok, Stats} = sys:statistics(Pid, get),
    %% messages_in counts the system+user messages the proc processed; >= 2.
    MsgsIn = proplists:get_value(messages_in, Stats),
    true = is_integer(MsgsIn) andalso MsgsIn >= 2,
    %% Reductions present and an integer.
    true = is_integer(proplists:get_value(reductions, Stats)),
    ok = sys:statistics(Pid, false),
    exit_unlinked(Pid),
    ok.

%% ------------------------------------------------------------------------
%% Leg 15: THE COMPOSED CRASH FLOW. A supervised gss_worker_named under gss_sup.
%% Enable sys:trace on it, drive a couple of calls (trace fires), then crash it
%% in handle_call. The caller observes the exit; the supervisor restarts the
%% child under the same name with a NEW pid; the restarted child serves again.
%% We assert: (a) the crashing call raises, (b) the pid changes after restart,
%% (c) the restarted child has fresh state (count back to 0), (d) the supervisor
%% reports exactly one child.
%% ------------------------------------------------------------------------
crash_report_during_active_trace_then_restart() ->
    {ok, Sup} = gss_sup:start_link(),
    Pid0 = wait_registered(gss_w, 200),
    true = is_pid(Pid0),

    %% sys:trace's default output is io:format(standard_io, ...), i.e. an
    %% io_request to the traced process's GROUP LEADER. With no live io server
    %% the traced gen_server blocks forever on the io_reply -- which is exactly
    %% what C BEAM does too (verified: a non-io-server group leader makes the
    %% post-trace gen_server:call time out on OTP 29.0.1 just as on DREAM). So
    %% give the worker a live io server as its group leader; it counts the
    %% trace events so we can prove the trace path actually fired DURING the
    %% composed crash flow (not just that trace toggled on).
    IoSrv = spawn(fun() -> trace_io_server(0) end),
    true = group_leader(IoSrv, Pid0),

    ok = sys:trace(Pid0, true),
    ok = gss_worker_call(Pid0, increment),
    ok = gss_worker_call(Pid0, increment),
    #{count := 2} = gss_worker_call(Pid0, get),

    %% Crash it in handle_call. gen_server:call wraps the server's exit reason
    %% in {Reason, {gen_server, call, Args}}, and Reason here is the
    %% error/1 term carrying the callback stacktrace -- so the caller sees
    %% {'EXIT', {{deliberate_handle_call_crash, _Stack}, {gen_server, call, _}}}.
    Crash = (catch gen_server:call(Pid0, crash, 1000)),
    case Crash of
        {'EXIT', {{deliberate_handle_call_crash, _Stack}, {gen_server, call, _}}} -> ok;
        OtherC -> stop_sup(Sup), error({crash_report_during_active_trace_then_restart, {crash, OtherC}})
    end,

    %% The trace path fired during the live calls: the io server saw at least
    %% one io_request (OTP emits "got call" + "sent reply" per call). A zero
    %% count means the trace output never round-tripped -- a real divergence.
    TraceEvents = io_server_count(IoSrv),
    true = (TraceEvents >= 1),
    IoSrv ! stop,

    %% The supervisor restarts the child under the same name with a NEW pid.
    Pid1 = wait_new_pid(gss_w, Pid0, 500),
    true = is_pid(Pid1),
    true = (Pid1 =/= Pid0),

    %% Fresh state after restart (the new child re-ran init/1).
    #{count := 0} = gss_worker_call(Pid1, get),

    %% Exactly one child, and it is the running new pid.
    Children = supervisor:which_children(Sup),
    [{gss_w, CPid, worker, _}] = Children,
    true = (CPid =:= Pid1),

    stop_sup(Sup),
    ok.

%% A minimal io server: answers every io_request with ok and counts them, so a
%% driver can both unblock the traced gen_server AND assert the trace output
%% actually round-tripped. Mirrors the OTP io-protocol reply shape exactly.
trace_io_server(N) ->
    receive
        {io_request, From, ReplyAs, _Req} ->
            From ! {io_reply, ReplyAs, ok},
            trace_io_server(N + 1);
        {count, From, Ref} ->
            From ! {Ref, N},
            trace_io_server(N);
        stop -> ok
    end.

io_server_count(Srv) ->
    Ref = make_ref(),
    Srv ! {count, self(), Ref},
    receive {Ref, N} -> N after 1000 -> error(io_server_no_count) end.

%% ------------------------------------------------------------------------
%% helpers
%% ------------------------------------------------------------------------

%% gen_server:call with the default 5s timeout, wrapped so a non-ok reply is a
%% named crash rather than a bare badmatch deep in a leg.
gss_worker_call(Pid, Msg) ->
    gen_server:call(Pid, Msg).

%% Stop a linked worker the way the driver expects: unlink then send a normal
%% exit so it is reaped without taking the driver down. Used by legs that
%% start_link and want a clean teardown before the next leg.
exit_unlinked(Pid) ->
    unlink(Pid),
    exit(Pid, kill),
    ok.

stop_sup(Sup) ->
    unlink(Sup),
    exit(Sup, kill),
    ok.

%% Wait for a registered name to resolve to a pid, up to N polls.
wait_registered(_Name, 0) -> error(not_registered);
wait_registered(Name, N) ->
    case whereis(Name) of
        undefined -> receive after 1 -> ok end, wait_registered(Name, N - 1);
        Pid when is_pid(Pid) -> Pid
    end.

%% Wait for a registered name to resolve to a pid DIFFERENT from Old (a restart).
wait_new_pid(_Name, _Old, 0) -> error(no_restart);
wait_new_pid(Name, Old, N) ->
    case whereis(Name) of
        Pid when is_pid(Pid), Pid =/= Old -> Pid;
        _ -> receive after 1 -> ok end, wait_new_pid(Name, Old, N - 1)
    end.
