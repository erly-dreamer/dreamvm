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
         trace_pattern_option_errors/0, prepared_send_cursor_workload/4,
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

%% Fixed-work consumer for the Scheduler's prepared ordinary-send trace path.
%% PayloadBytes counts the complete binary, including its eight-byte sequence
%% header. The body is repeated 0x5a bytes and is compared in full at the
%% receiver and, where selected, in the process-send or process-receive tracer.
%% Port trace output is flushed and closed by the caller before it reads every
%% ETF frame to EOF.
prepared_send_cursor_workload(Mode, Sends, PayloadBytes, TracePath)
  when is_integer(Sends), Sends > 0, Sends =< 8192,
       is_integer(PayloadBytes), PayloadBytes >= 8,
       PayloadBytes =< 65536, Sends * PayloadBytes =< 67108864,
       is_list(TracePath) ->
    ProcessTrace = Mode =:= process orelse Mode =:= mixed,
    ReceiveTrace = Mode =:= 'receive',
    PortTrace = Mode =:= port orelse Mode =:= mixed,
    true = lists:member(Mode, [untraced, process, 'receive', port, mixed]),
    true = case PortTrace of
        true -> TracePath =/= [];
        false -> TracePath =:= []
    end,
    process_flag(trap_exit, PortTrace),
    Owner = self(),
    Deadline = erlang:monotonic_time(millisecond) + 300000,
    FillByte = 16#5a,
    ExpectedBody = binary:copy(<<FillByte>>, PayloadBytes - 8),
    Sink = spawn(fun() ->
        prepared_send_cursor_sink(
          Owner, Sends, PayloadBytes, ExpectedBody, Deadline, ReceiveTrace, 0, 0)
    end),
    SinkRef = erlang:monitor(process, Sink),
    Sender = spawn(fun prepared_send_cursor_sender/0),
    SenderRef = erlang:monitor(process, Sender),
    TraceKind = case ReceiveTrace of true -> 'receive'; false -> send end,
    Tracer = case ProcessTrace orelse ReceiveTrace of
        true -> spawn(fun() ->
            prepared_send_cursor_tracer(
              Owner, Sender, Sink, Sends, PayloadBytes,
              ExpectedBody, Deadline, TraceKind, 0, 0, 0)
        end);
        false -> undefined
    end,
    TracerRef = case Tracer of
        undefined -> undefined;
        _ -> erlang:monitor(process, Tracer)
    end,
    {Port, PortSession} = case PortTrace of
        true ->
            OpenPort = open_port(
              {spawn, "trace_file_drv n " ++ TracePath}, [binary]),
            Session = erts_internal:trace_session_create(
                        prepared_send_cursor, OpenPort, []),
            {OpenPort, Session};
        false -> {undefined, undefined}
    end,
    case ProcessTrace of
        true -> 1 = erlang:trace(Sender, true, [send, {tracer, Tracer}]);
        false -> ok
    end,
    case ReceiveTrace of
        true -> 1 = erlang:trace(Sink, true, ['receive', {tracer, Tracer}]);
        false -> ok
    end,
    case PortTrace of
        true -> 1 = erts_internal:trace(PortSession, Sender, true, [send]);
        false -> ok
    end,
    Sender ! {prepared_send_cursor_run, Owner, Sink, Sends, PayloadBytes,
              FillByte, ProcessTrace, PortSession},
    AckDigest = prepared_send_cursor_collect_acks(Sends, 0, 0, Deadline),
    prepared_send_cursor_wait_done(
      Sender, Sink, Sends, AckDigest, false, false, Deadline),
    TraceRef = case ProcessTrace orelse ReceiveTrace orelse PortTrace of
        true ->
            Ref = erlang:trace_delivered(all),
            prepared_send_cursor_wait_barrier(Ref, Deadline),
            Ref;
        false -> undefined
    end,
    {TraceCount, TraceDigest} = case Tracer of
        undefined -> {0, 0};
        _ ->
            Tracer ! {prepared_send_cursor_drain, Owner, TraceRef},
            receive
                {prepared_send_cursor_summary, Tracer, Count, Digest,
                 Errors, TraceRef} ->
                    true = Errors =:= 0,
                    {Count, Digest}
            after prepared_send_cursor_timeout(Deadline) ->
                erlang:error(prepared_send_cursor_tracer_timeout)
            end
    end,
    case PortTrace of
        true ->
            [0] = erlang:port_control(Port, $f, []),
            true = port_close(Port),
            receive
                {'EXIT', Port, normal} -> ok
            after prepared_send_cursor_timeout(Deadline) ->
                erlang:error(prepared_send_cursor_port_close_timeout)
            end,
            true = erts_internal:trace_session_destroy(PortSession);
        false -> ok
    end,
    prepared_send_cursor_wait_down(SenderRef, Sender, Deadline),
    prepared_send_cursor_wait_down(SinkRef, Sink, Deadline),
    case TracerRef of
        undefined -> ok;
        _ -> prepared_send_cursor_wait_down(TracerRef, Tracer, Deadline)
    end,
    {Sends, AckDigest, TraceCount, TraceDigest, Sender, Sink};
prepared_send_cursor_workload(_, _, _, _) ->
    erlang:error(badarg).

prepared_send_cursor_sender() ->
    receive
        {prepared_send_cursor_run, Owner, Sink, Sends, PayloadBytes,
         FillByte, ProcessTrace, PortSession} ->
            Body = binary:copy(<<FillByte>>, PayloadBytes - 8),
            prepared_send_cursor_send(Sink, Sends, 0, Body),
            case ProcessTrace of
                true -> 1 = erlang:trace(self(), false, [send]);
                false -> ok
            end,
            case PortSession of
                undefined -> ok;
                _ -> 1 = erts_internal:trace(PortSession, self(), false, [send])
            end,
            Owner ! {prepared_send_cursor_sender_done, self()}
    end.

prepared_send_cursor_send(_Sink, Sends, Sends, _Body) -> ok;
prepared_send_cursor_send(Sink, Sends, Sequence, Body) ->
    Payload = <<Sequence:64/unsigned-big, Body/binary>>,
    Sink ! {prepared_send_cursor_payload, Payload},
    prepared_send_cursor_send(Sink, Sends, Sequence + 1, Body).

prepared_send_cursor_sink(Owner, Sends, _PayloadBytes, _ExpectedBody,
                          _Deadline, ReceiveTrace,
                          Sequence, Digest) when Sequence =:= Sends ->
    case ReceiveTrace of
        true -> 1 = erlang:trace(self(), false, ['receive']);
        false -> ok
    end,
    Owner ! {prepared_send_cursor_sink_done, self(), Sequence, Digest};
prepared_send_cursor_sink(Owner, Sends, PayloadBytes, ExpectedBody, Deadline,
                          ReceiveTrace, Sequence, Digest) ->
    receive
        {prepared_send_cursor_payload, Payload} ->
            true = prepared_send_cursor_payload_valid(
                     Payload, Sequence, PayloadBytes, ExpectedBody),
            Owner ! {prepared_send_cursor_ack, Sequence},
            prepared_send_cursor_sink(
              Owner, Sends, PayloadBytes, ExpectedBody, Deadline, ReceiveTrace,
              Sequence + 1,
              prepared_send_cursor_digest(Digest, Sequence))
    after prepared_send_cursor_timeout(Deadline) ->
        erlang:error(prepared_send_cursor_sink_timeout)
    end.

prepared_send_cursor_payload_valid(Payload, Sequence, PayloadBytes,
                                   ExpectedBody)
  when is_binary(Payload), byte_size(Payload) =:= PayloadBytes ->
    case Payload of
        <<ActualSequence:64/unsigned-big, Body/binary>> ->
            ActualSequence =:= Sequence andalso Body =:= ExpectedBody;
        _ -> false
    end;
prepared_send_cursor_payload_valid(_, _, _, _) -> false.

prepared_send_cursor_collect_acks(Sends, Sends, Digest, _Deadline) -> Digest;
prepared_send_cursor_collect_acks(Sends, Sequence, Digest, Deadline) ->
    receive
        {prepared_send_cursor_ack, Sequence} ->
            prepared_send_cursor_collect_acks(
              Sends, Sequence + 1,
              prepared_send_cursor_digest(Digest, Sequence), Deadline);
        {prepared_send_cursor_ack, Other} ->
            erlang:error({prepared_send_cursor_ack_order, Sequence, Other})
    after prepared_send_cursor_timeout(Deadline) ->
        erlang:error(prepared_send_cursor_ack_timeout)
    end.

prepared_send_cursor_wait_done(_Sender, _Sink, _Sends, _Digest,
                               true, true, _Deadline) -> ok;
prepared_send_cursor_wait_done(Sender, Sink, Sends, Digest,
                               SenderDone, SinkDone, Deadline) ->
    receive
        {prepared_send_cursor_sender_done, Sender} ->
            prepared_send_cursor_wait_done(
              Sender, Sink, Sends, Digest, true, SinkDone, Deadline);
        {prepared_send_cursor_sink_done, Sink, Sends, Digest} ->
            prepared_send_cursor_wait_done(
              Sender, Sink, Sends, Digest, SenderDone, true, Deadline)
    after prepared_send_cursor_timeout(Deadline) ->
        erlang:error(prepared_send_cursor_work_timeout)
    end.

prepared_send_cursor_wait_barrier(TraceRef, Deadline) ->
    receive
        {trace_delivered, all, TraceRef} -> ok;
        {trace_delivered, all, Other} ->
            erlang:error({prepared_send_cursor_barrier_ref, TraceRef, Other})
    after prepared_send_cursor_timeout(Deadline) ->
        erlang:error(prepared_send_cursor_barrier_timeout)
    end.

prepared_send_cursor_tracer(Owner, Sender, Sink, Sends, PayloadBytes,
                            ExpectedBody, Deadline, TraceKind, Sequence,
                            Digest, Errors) ->
    receive
        {trace, Sender, send, {prepared_send_cursor_payload, Payload}, Sink} ->
            true = TraceKind =:= send,
            prepared_send_cursor_trace_event(
              Owner, Sender, Sink, Sends, PayloadBytes, ExpectedBody,
              Deadline, TraceKind, Sequence, Digest, Errors, Payload);
        {trace, Sink, 'receive', {prepared_send_cursor_payload, Payload}} ->
            true = TraceKind =:= 'receive',
            prepared_send_cursor_trace_event(
              Owner, Sender, Sink, Sends, PayloadBytes, ExpectedBody,
              Deadline, TraceKind, Sequence, Digest, Errors, Payload);
        {prepared_send_cursor_drain, Owner, TraceRef} ->
            FinalErrors = case Sequence =:= Sends of
                true -> Errors;
                false -> Errors + 1
            end,
            Owner ! {prepared_send_cursor_summary, self(), Sequence, Digest,
                     FinalErrors, TraceRef};
        _Other ->
            prepared_send_cursor_tracer(
              Owner, Sender, Sink, Sends, PayloadBytes, ExpectedBody,
              Deadline, TraceKind, Sequence, Digest, Errors + 1)
    after prepared_send_cursor_timeout(Deadline) ->
        erlang:error(prepared_send_cursor_tracer_timeout)
    end.

prepared_send_cursor_trace_event(Owner, Sender, Sink, Sends, PayloadBytes,
                                 ExpectedBody, Deadline, TraceKind, Sequence,
                                 Digest, Errors, Payload) ->
    Valid = prepared_send_cursor_payload_valid(
              Payload, Sequence, PayloadBytes, ExpectedBody),
    NextDigest = case Valid of
        true -> prepared_send_cursor_digest(Digest, Sequence);
        false -> Digest
    end,
    prepared_send_cursor_tracer(
      Owner, Sender, Sink, Sends, PayloadBytes, ExpectedBody,
      Deadline, TraceKind, Sequence + 1, NextDigest,
      case Valid of true -> Errors; false -> Errors + 1 end).

prepared_send_cursor_digest(Digest, Sequence) ->
    (Digest + (Sequence + 1) * 104729) rem 2147483647.

prepared_send_cursor_timeout(Deadline) ->
    Remaining = Deadline - erlang:monotonic_time(millisecond),
    case Remaining < 0 of true -> 0; false -> Remaining end.

prepared_send_cursor_wait_down(Ref, Pid, Deadline) ->
    receive
        {'DOWN', Ref, process, Pid, normal} -> ok;
        {'DOWN', Ref, process, Pid, Reason} ->
            erlang:error({prepared_send_cursor_process_exit, Pid, Reason})
    after prepared_send_cursor_timeout(Deadline) ->
        erlang:error({prepared_send_cursor_process_timeout, Pid})
    end.
