-module(exec_regression_probe).
%% Compile with the pinned OTP toolchain before loading the probe into DREAM.
-export([debug_frames/0, debug_labels/0, fun_capture/1, fault/0,
         application_controller_exit/0, register_controller/0,
         other_fault/0, task_id_on_refusal/1, module_switch/0,
         load_after_refusal/1, dead_send_context/1, unknown_lineage_sender/0,
         inspect_foreign_telemetry/1, wait/0, fault_with_pid/0,
         port_command_force_live_pid/0, exits/0,
         context_round_trip/0, arm_context_options/0, incident_lookup/0,
         system_logger_fallback/0, receive_trace_budget/0,
         shared_tracer_budget/0, retire_system_logger/0, system_logger_retired/0,
         self_alias_reply/0, alias_reply_demonitors/0, start_timer/0,
         command_port/1]).
-compile({no_inline, [id/1]}).

id(X) -> X.

debug_frames() ->
    Arg = id({invalid}),
    true = badarg_frame(dreamvm, context, [Arg]),
    true = badarg_frame(dreamvm, context_info, [Arg]),
    true = badarg_frame(dreamvm, incident_info, [Arg]),
    true = badarg_frame(dreamvm_debug, arm_context, [Arg, #{}]),
    true = badarg_frame(dreamvm_debug, freeze, [Arg, self(), 10]),
    true = badarg_frame(dreamvm_debug, freeze, [process, Arg, 10]),
    true.

badarg_frame(M, F, Args) ->
    try apply(M, F, Args) of
        _ -> false
    catch
        error:badarg:Frames ->
            case Frames of
                [{M, F, Args, _} | _] -> true;
                _ -> error({wrong_frame, Frames})
            end
    end.

debug_labels() ->
    {Label, Bin} = make_label(id(512), [], <<>>),
    {ok, _} = dreamvm:context(Label),
    {ok, _} = dreamvm:context(Bin),
    true = badarg_frame(dreamvm, context, [[97 | Label]]),
    true = badarg_frame(dreamvm, context, [<<97, Bin/binary>>]),
    true.

make_label(0, List, Bin) -> {List, Bin};
make_label(N, List, Bin) ->
    make_label(N - 1, [16#20ac | List], <<Bin/binary, 16#20ac/utf8>>).

fun_capture(Arg) ->
    Capture = {id(Arg), [id(11), id(22), id(33)]},
    Fun = fun() -> Capture end,
    receive go -> ok end,
    %% The one-argument BIF allocates metadata before it reaches the environment.
    Info = erlang:fun_info(Fun),
    verify_capture(Info, Capture).

verify_capture([{env, [Capture]} | _], Capture) -> true;
verify_capture([_ | Rest], Capture) -> verify_capture(Rest, Capture);
verify_capture([], _) -> false.

application_controller_exit() ->
    {Pid, Ref} = spawn_monitor(?MODULE, register_controller, []),
    receive {'DOWN', Ref, process, Pid, normal} ->
        whereis(application_controller) =:= undefined
    after 100 -> false
    end.

register_controller() -> register(application_controller, self()).

fault() -> error(replay_failure).
fault_with_pid() -> error({replay_failure, self()}).
other_fault() -> error(other_failure).

%% OTP's compiler helpers exit with their result (compile.erl `do_compile/2`
%% runs `exit(IntFun())` under `spawn_monitor/1`).
exits() ->
    [exit_and_wait(R) || R <- [normal, shutdown, {shutdown, stopped}, {ok, result}, boom]],
    true.

exit_and_wait(Reason) ->
    {Pid, Ref} = spawn_monitor(fun() -> exit(Reason) end),
    receive {'DOWN', Ref, process, Pid, Reason} -> ok end.

task_id_on_refusal(Dead) ->
    Id = {id(1), [id(2), id(3), id(4)]},
    Req = {garbage_collect, Id, major},
    receive go -> ok end,
    ok = erts_internal:request_system_task(Dead, normal, Req),
    receive {garbage_collect, Id, false} -> true
    after 100 -> false
    end.

module_switch() -> dreamvm_user_io:standard_error_writer_loop().

load_after_refusal(Bytes) ->
    Ref = erts_internal:prepare_loading(dreamvm_user_io, Bytes),
    {duplicated, [dreamvm_user_io]} = erlang:finish_loading([Ref, Ref]),
    erlang:finish_loading([Ref]).

dead_send_context(Dead) ->
    {ok, _} = dreamvm:context(dead_send),
    {ok, #{current_serial := Serial}} = dreamvm:context_info(self),
    Dead ! discarded,
    {ok, #{current_serial := Serial}} = dreamvm:context_info(self),
    true.

unknown_lineage_sender() ->
    ok = dreamvm_debug:arm_lineage(self(), true),
    self() ! {self(), payload},
    lineage_loop(0).

lineage_loop(State) ->
    receive
        {_Pid, payload} -> lineage_loop(State + 1)
    after 0 ->
        {ok, #{entries := [#{sender := unknown}]}} = dreamvm_debug:lineage(self()),
        State =:= 1
    end.

wait() -> receive stop -> ok end.

inspect_foreign_telemetry(Target) ->
    process_flag(priority, high),
    process_flag(error_handler, caller_handler),
    receive go -> ok end,
    process_info(Target, [message_queue_len, priority, error_handler]) =:=
        [{message_queue_len, 0}, {priority, normal}, {error_handler, error_handler}].

port_command_force_live_pid() ->
    Pid = id(self()),
    Raw = erts_internal:port_command(Pid, <<"x">>, [force]),
    Bif = try erlang:port_command(Pid, <<"x">>, [force]) of
        _ -> unexpected
    catch
        error:Reason -> Reason
    end,
    {Raw, Bif} =:= {badarg, badarg}.

%% A context ID `dreamvm:context/1` returns reads back through `context_info/1`.
context_round_trip() ->
    {ok, Id} = dreamvm:context(<<"round-trip">>),
    {ok, #{context_id := Id, ingress_route := "round-trip"}} = dreamvm:context_info(Id),
    true.

%% Present but invalid arming options are rejected instead of defaulted.
arm_context_options() ->
    Mfa = {?MODULE, id, 1},
    ok = dreamvm_debug:arm_context(Mfa, #{route => <<"ok">>, ttl_ms => 1000}),
    ok = dreamvm_debug:arm_context(Mfa, #{}),
    true = badarg_frame(dreamvm_debug, arm_context, [Mfa, #{route => {bad}}]),
    true = badarg_frame(dreamvm_debug, arm_context, [Mfa, #{ttl_ms => 0}]),
    true = badarg_frame(dreamvm_debug, arm_context, [Mfa, #{ttl_ms => soon}]),
    true = badarg_frame(dreamvm_debug, arm_context, [Mfa, {bad}]),
    true = badarg_frame(dreamvm, context, [#{route => {bad}}]),
    {ok, _} = dreamvm:context(#{}),
    true.

%% `incident_info/1` finds the latest incident and one by id, and answers
%% `{error, not_found}` for an id it does not hold.
incident_lookup() ->
    {Pid, Ref} = spawn_monitor(fun() -> exit(lookup_probe) end),
    receive {'DOWN', Ref, process, Pid, lookup_probe} -> ok end,
    {ok, #{incident_id := Id, crashed_pid := Pid}} = dreamvm:incident_info(latest),
    {ok, #{incident_id := Id}} = dreamvm:incident_info(Id),
    {error, not_found} = dreamvm:incident_info(Id + 1000),
    {ok, [_ | _]} = dreamvm:incident_info(all),
    true.

%% An emulator report for a `system_logger` process that has exited goes to
%% the registered `logger`, and the setting becomes `logger` (OTP's system
%% message dispatcher in `erl_trace.c`).
system_logger_fallback() ->
    {Dead, DeadRef} = spawn_monitor(fun() -> ok end),
    receive {'DOWN', DeadRef, process, Dead, _} -> ok end,
    true = register(logger, self()),
    _ = erlang:system_flag(system_logger, Dead),
    Dead = erlang:system_info(system_logger),
    {Pid, Ref} = spawn_monitor(fun() -> erlang:error(fallback_probe) end),
    receive {'DOWN', Ref, process, Pid, _} -> ok end,
    receive {log, error, _, _, #{pid := Pid}} -> ok after 1000 -> error(no_report) end,
    logger = erlang:system_info(system_logger),
    true.

%% A session budget counts the receive events a turn has already staged for
%% its tracer: with room for one, the second self-send's event is dropped.
receive_trace_budget() ->
    Tracer = spawn(fun Sink() -> receive _ -> Sink() end end),
    Session = erts_internal:trace_session_create(budget_probe, Tracer,
                                                 #{budget => {max_queue, 1}}),
    1 = erts_internal:trace(Session, self(), true, ['receive']),
    self() ! a,
    self() ! b,
    receive a -> ok end,
    receive b -> ok end,
    {dropped, 1} = erts_internal:trace_info(Session, trace, dropped),
    true.

%% Two sessions with room for one event each share a tracer: one self-send's
%% receive event for one session fills the tracer's queue, so the other
%% session's event is dropped.
shared_tracer_budget() ->
    Tracer = spawn(fun Sink() -> receive _ -> Sink() end end),
    Sessions = [erts_internal:trace_session_create(Name, Tracer,
                                                   #{budget => {max_queue, 1}})
                || Name <- [budget_first, budget_second]],
    [1 = erts_internal:trace(S, self(), true, ['receive']) || S <- Sessions],
    self() ! a,
    receive a -> ok end,
    [D1, D2] = [element(2, erts_internal:trace_info(S, trace, dropped)) || S <- Sessions],
    1 = D1 + D2,
    true.

%% Points `system_logger` at a process that has exited.
retire_system_logger() ->
    {Dead, Ref} = spawn_monitor(fun() -> ok end),
    receive {'DOWN', Ref, process, Dead, _} -> ok end,
    _ = erlang:system_flag(system_logger, Dead),
    true.

%% The setting still names the exited process: no report was sent since.
system_logger_retired() ->
    Logger = erlang:system_info(system_logger),
    is_pid(Logger) andalso not is_process_alive(Logger).

%% A reply a process sends through its own alias is traced like any message,
%% and ends the alias's monitor: the target's later exit sends no `DOWN`.
self_alias_reply() ->
    Tracer = spawn(fun() -> trace_sink([]) end),
    Target = spawn(fun() -> receive stop -> ok end end),
    Ref = monitor(process, Target, [{alias, reply_demonitor}]),
    1 = erlang:trace(self(), true, ['receive', {tracer, Tracer}]),
    Ref ! {Ref, reply},
    receive {Ref, reply} -> ok end,
    1 = erlang:trace(self(), false, ['receive']),
    Delivered = erlang:trace_delivered(self()),
    receive {trace_delivered, _, Delivered} -> ok end,
    Tracer ! {events, self()},
    [{trace, Self, 'receive', {Ref, reply}}] = receive {events, Events} -> Events end,
    Self = self(),
    no_down_after_exit(Target, Ref).

trace_sink(Events) ->
    receive
        {events, To} -> To ! {events, lists:reverse(Events)};
        Event -> trace_sink([Event | Events])
    end.

%% A server's reply through the caller's alias ends the caller's monitor
%% before any signal the caller sends the server next.
alias_reply_demonitors() ->
    Server = spawn(fun Loop() ->
                       receive {call, From} -> From ! {From, reply}, Loop() end
                   end),
    Ref = monitor(process, Server, [{alias, reply_demonitor}]),
    Server ! {call, Ref},
    receive {Ref, reply} -> ok end,
    {monitored_by, []} = process_info(Server, monitored_by),
    {monitors, []} = process_info(self(), monitors),
    no_down_after_exit(Server, Ref).

no_down_after_exit(Pid, Ref) ->
    Exit = monitor(process, Pid),
    exit(Pid, kill),
    receive {'DOWN', Exit, process, Pid, killed} -> ok end,
    receive {'DOWN', Ref, _, _, _} -> false after 0 -> true end.

start_timer() ->
    Ref = erlang:start_timer(50, self(), fired),
    receive {timeout, Ref, fired} -> true end.

command_port(Port) ->
    port_command(Port, <<"x">>).
