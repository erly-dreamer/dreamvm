%% End-to-end OTP 27+ SESSION-SCOPED trace smoke (observability O5, session API).
%%
%% The companion to `dbg_trace_smoke`: where that fixture drives the LEGACY
%% session-less `erlang:trace/3` + `erlang:trace_pattern/3` path, this one drives
%% the OTP 27+ SESSION-SCOPED surface that the public `trace:*` module wraps:
%%
%%   trace:session_create(Name, Tracer, Opts) -> erts_internal:trace_session_create/3
%%   trace:process(S, Pid, How, Flags)        -> erts_internal:trace/4
%%   trace:function(S, MFA, MS, Opts)         -> erts_internal:trace_pattern/4
%%   trace:info(S, PidPortFuncEvent, Item)    -> erts_internal:trace_info/3
%%   trace:session_destroy(S)                 -> erts_internal:trace_session_destroy/1
%%
%% We call the `erts_internal:*` BIFs DIRECTLY (the exact contract `trace:*`
%% wraps) so the fixture is self-contained: no OTP `trace.beam` need be loaded,
%% while exercising the identical session-create -> session tracer binding ->
%% session-scoped flag/pattern install -> per-session event-delivery path DREAM
%% implements in `dreamvm-bif-erlang::trace`.
%%
%% KEY session semantic under test: the session is created BOUND to a dedicated
%% tracer process, and `erts_internal:trace(S, W, true, [call,send,'receive'])`
%% carries NO `{tracer,_}` in its flag list -- events must route to the SESSION's
%% tracer (seeded at create time), not the API caller. This is the path
%% `:dbg` / `:recon` / `:redbug` rely on under OTP 27+.
%%
%% Workload: a worker receives `{do, N, From}`, computes `compute(N)` (a traced
%% function), and replies `{result, R}`. So the deterministic traced sequence
%% on the worker, in arrival order, is:
%%   {trace, W, 'receive', {do, 3, Owner}}
%%   {trace, W, call,      {trace_session_smoke, compute, [3]}}
%%   {trace, W, send,      {result, [1,2,3]}, Owner}
%%
%% Expected tracer mailbox (probed against OTP 29.0.1 driving the SAME
%% erts_internal:* surface, in order) -- see
%% `dreamvm-sched/tests/trace_session_smoke_oracle.rs`.
%%
%% OTP source citations:
%%   - lib/kernel/src/trace.erl                 (session_create/process/function/info)
%%   - erts/preloaded/src/erts_internal.erl     (trace_session_create NIF stubs)
%%   - erts/emulator/beam/erl_bif_trace.c       (erts_internal_trace_4, trace_info_3)
%%   - erts/emulator/beam/erl_trace.c           (per-session erts_call_trace / send / recv)
-module(trace_session_smoke).
-export([run/0, session_info_probe/0, session_handle_errors/0,
         trace_pattern_option_errors/0,
         worker/0, compute/1, tracer_loop/1]).

%% The traced function. Returns a list so the `call` event carries an
%% observable argument and the reply payload is deterministic.
compute(N) -> lists:seq(1, N).

%% The traced worker. Parks until `{do, N, From}`, runs the traced call, and
%% replies. Enabling session tracing BEFORE releasing it keeps the sequence
%% deterministic (no trace-flag-vs-first-event race).
worker() ->
    receive
        {do, N, From} ->
            R = compute(N),
            From ! {result, R},
            ok;
        stop ->
            ok
    end.

%% Dedicated tracer process: accumulates every trace message it receives in
%% arrival order; replies reversed-to-arrival-order on `{get, From}`.
tracer_loop(Acc) ->
    receive
        {get, From} ->
            From ! {trace_msgs, lists:reverse(Acc)};
        Msg ->
            tracer_loop([Msg | Acc])
    end.

%% Drive the full session-scoped flow and return the collected trace messages.
run() ->
    Owner = self(),
    Tracer = spawn(?MODULE, tracer_loop, [[]]),

    %% trace:session_create-style: a session bound to the dedicated Tracer.
    S = erts_internal:trace_session_create(smoke_session, Tracer, []),

    %% OTP `session()` shape: a `{StrongRef, {Name, Index}}` 2-tuple
    %% (`kernel/src/trace.erl` -type session()). dbg / :recon / trace:* all
    %% pattern-match this tuple; a bare opaque handle crashed the dbg server.
    %% Pin the weak-ref `{Name, Index}` so a regression to the old bare-handle
    %% shape fails here in real bytecode.
    true = is_tuple(S),
    2 = tuple_size(S),
    {_StrongRef, {smoke_session, _Index}} = S,

    %% trace:function-style: a session-scoped call pattern for compute/1.
    1 = erts_internal:trace_pattern(S, {?MODULE, compute, 1}, true, [local]),

    %% Spawn the worker (parks waiting for {do,_,_}), then trace:process-style:
    %% enable call+send+receive tracing on it IN THIS SESSION, with NO
    %% {tracer,_} flag -- delivery must route to the session tracer.
    Worker = spawn(?MODULE, worker, []),
    1 = erts_internal:trace(S, Worker, true, [call, send, 'receive']),

    %% trace:info-style read-backs (session-scoped).
    Traced = erts_internal:trace_info(S, {?MODULE, compute, 1}, traced),
    Flags = erts_internal:trace_info(S, Worker, flags),

    %% Run the deterministic traced workload.
    Ref = erlang:monitor(process, Worker),
    Worker ! {do, 3, Owner},
    receive
        {result, _} -> ok
    after 5000 ->
        ok
    end,
    receive
        {'DOWN', Ref, process, Worker, _} -> ok
    after 5000 ->
        erlang:demonitor(Ref, [flush])
    end,

    %% Collect the tracer mailbox.
    Tracer ! {get, Owner},
    Msgs =
        receive
            {trace_msgs, M} -> M
        after 5000 ->
            []
        end,

    %% Tear the session down (idempotency probed by the oracle separately).
    Destroyed = erts_internal:trace_session_destroy(S),

    %% Return a tagged tuple so the oracle can assert read-backs + the event
    %% sequence + the destroy result in one shot.
    {Traced, Flags, Destroyed, Msgs}.

%% `trace:session_info/1` enumeration probe (OTP 27+). Creates two named
%% sessions, traces a worker + installs a pattern in session A only, then
%% returns the three session_info forms so the oracle can pin them against
%% OTP 29.0.1:
%%   ByPid    = session_info(Worker)      -- sessions tracing Worker  -> [{sess_a,0}]
%%   ByMfa    = session_info({M,compute,1})-- sessions w/ that pattern -> [{sess_a,0}]
%%   All      = session_info(all)          -- every session + legacy   ->
%%                                            [{sess_a,0},{sess_b,1},{legacy,default}]
%%   Untraced = session_info(Other)        -- a process no session traces -> []
session_info_probe() ->
    T = spawn(fun() -> receive _ -> ok end end),
    SA = erts_internal:trace_session_create(sess_a, T, []),
    SB = erts_internal:trace_session_create(sess_b, T, []),
    Worker = spawn(?MODULE, worker, []),
    Other = spawn(fun() -> receive _ -> ok end end),
    %% Session A traces Worker + installs a pattern; session B exists but is idle.
    erts_internal:trace(SA, Worker, true, [call]),
    erts_internal:trace_pattern(SA, {?MODULE, compute, 1}, true, [local]),
    %% `trace:session_info/1` -> erts_internal:trace_info(any, PidPortFuncEvent, session).
    {session, ByPid} = erts_internal:trace_info(any, Worker, session),
    {session, ByMfa} = erts_internal:trace_info(any, {?MODULE, compute, 1}, session),
    {session, All} = erts_internal:trace_info(any, any, session),
    {session, Untraced} = erts_internal:trace_info(any, Other, session),
    _ = erts_internal:trace_session_destroy(SA),
    _ = erts_internal:trace_session_destroy(SB),
    {ByPid, ByMfa, All, Untraced}.

%% Pin the badarg boundary for every erts_internal BIF that accepts a trace
%% session. Each dead-handle probe gets its own session so an implementation
%% that accidentally resurrects one session cannot make later probes appear
%% valid. OTP 29.0.1 returns the list below exactly.
session_handle_errors() ->
    Invalid = not_a_session,
    InvalidResults =
        [outcome(fun() -> erts_internal:trace(Invalid, self(), false, [call]) end),
         outcome(fun() -> erts_internal:trace_pattern(
                              Invalid, {?MODULE, compute, 1}, false, []) end),
         outcome(fun() -> erts_internal:trace_info(Invalid, self(), flags) end),
         outcome(fun() -> erts_internal:system_monitor(Invalid) end),
         outcome(fun() -> erts_internal:system_monitor(Invalid, undefined, []) end),
         outcome(fun() -> erts_internal:trace_session_destroy(Invalid) end)],
    ShapeSession = erts_internal:trace_session_create(shape_probe, undefined, []),
    {StrongRef, {shape_probe, WeakId}} = ShapeSession,
    InvalidShapes =
        [outcome(fun() -> erts_internal:trace(
                              StrongRef, self(), false, [call]) end),
         outcome(fun() -> erts_internal:trace(
                              {StrongRef, {wrong_name, WeakId}},
                              self(), false, [call]) end)],
    true = erts_internal:trace_session_destroy(ShapeSession),
    DeadTrace = dead_outcome(
                  fun(S) -> erts_internal:trace(S, self(), false, [call]) end),
    DeadPattern = dead_outcome(
                    fun(S) -> erts_internal:trace_pattern(
                                  S, {?MODULE, compute, 1}, false, []) end),
    DeadInfo = dead_outcome(
                 fun(S) -> erts_internal:trace_info(S, self(), flags) end),
    DeadMonitorGet = dead_outcome(
                       fun(S) -> erts_internal:system_monitor(S) end),
    DeadMonitorSet = dead_outcome(
                       fun(S) -> erts_internal:system_monitor(S, undefined, []) end),
    S = erts_internal:trace_session_create(dead_destroy, undefined, []),
    true = erts_internal:trace_session_destroy(S),
    DeadDestroy = outcome(fun() -> erts_internal:trace_session_destroy(S) end),
    InvalidResults ++ InvalidShapes ++
        [DeadTrace, DeadPattern, DeadInfo,
         DeadMonitorGet, DeadMonitorSet, DeadDestroy].

%% `trace_pattern` validates its option list before changing any pattern.
%% Exercise the public legacy wrapper, its `erts_internal` substrate, and the
%% session-scoped form against the same malformed inputs. OTP 29.0.1 returns
%% `badarg` for every entry, including conflicting flags and flags on the
%% send-event target (which accepts only `[]`).
trace_pattern_option_errors() ->
    MFA = {?MODULE, compute, 1},
    Cases =
        [[unknown_option],
         [local | improper_tail],
         local,
         [42],
         [{unknown_option, self()}],
         [reset],
         [global, local],
         [local, global],
         [global, call_count]],
    Legacy =
        [outcome(fun() -> erts_internal:trace_pattern(MFA, true, Opts) end)
         || Opts <- Cases],
    Public =
        [outcome(fun() -> erlang:trace_pattern(MFA, true, Opts) end)
         || Opts <- Cases],
    Session = erts_internal:trace_session_create(option_probe, undefined, []),
    Scoped =
        [outcome(fun() ->
                         erts_internal:trace_pattern(Session, MFA, true, Opts)
                 end)
         || Opts <- Cases],
    Event =
        [outcome(fun() -> erts_internal:trace_pattern(send, true, Opts) end)
         || Opts <- [[local], [unknown_option], [local | improper_tail]]],
    true = erts_internal:trace_session_destroy(Session),
    {Legacy, Public, Scoped, Event}.

dead_outcome(Fun) ->
    S = erts_internal:trace_session_create(dead_probe, undefined, []),
    true = erts_internal:trace_session_destroy(S),
    outcome(fun() -> Fun(S) end).

outcome(Fun) ->
    try Fun() of
        Value -> Value
    catch
        error:badarg -> badarg;
        Class:Reason -> {Class, Reason}
    end.
