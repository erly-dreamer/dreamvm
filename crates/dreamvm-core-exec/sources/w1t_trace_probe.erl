-module(w1t_trace_probe).
-export([event_pattern_error_args/0, erl_tracer_state_without_a_tracer_is_inert/0,
         last_tracer_option_wins/0, inert_tracer_keeps_a_live_tracer/0,
         sequential_tracer_must_be_live/0, inert_tracer_ignores_a_closed_tracer_port/1, ddll_monitor_is_not_send_traced/0,
         arm_breakpoint/0, clear_breakpoint_reports_inactive/0, bp_target/1]).

%% A rejected event pattern reports the arguments the entry point was called
%% with: three for the legacy form, and the session handle ahead of them for
%% a dynamic session.
event_pattern_error_args() ->
    Session = erts_internal:trace_session_create(w1t_pattern, undefined, []),
    Legacy = badarg_args(fun() -> erts_internal:trace_pattern(send, bad, []) end),
    Dynamic = badarg_args(fun() -> erts_internal:trace_pattern(Session, send, bad, []) end),
    true = erts_internal:trace_session_destroy(Session),
    {Legacy, Dynamic} =:= {[send, bad, []], [Session, send, bad, []]}.

badarg_args(Fun) ->
    try Fun() of
        Result -> {no_error, Result}
    catch
        error:badarg:Stack ->
            [{erts_internal, trace_pattern, Args, _} | _] = Stack,
            Args
    end.

%% `{tracer, erl_tracer, State}` whose state is no process or port is accepted
%% and counts its tracee, but traces nothing: no flag is set and no tracer is
%% reported.
erl_tracer_state_without_a_tracer_is_inert() ->
    Self = self(),
    Result = erlang:trace(Self, true, [call, {tracer, erl_tracer, not_a_tracer}]),
    {Result, erlang:trace_info(Self, tracer), erlang:trace_info(Self, flags)}
        =:= {1, {tracer, []}, {flags, []}}.

%% Of several `{tracer, _}` options the last one counts, whether it names a process
%% or an `erl_tracer` state that names no tracer.
last_tracer_option_wins() ->
    Self = self(),
    Tracer = spawn(fun() -> receive stop -> ok end end),
    1 = erlang:trace(Self, true, [call, {tracer, erl_tracer, not_a_tracer}, {tracer, Tracer}]),
    Process = {erlang:trace_info(Self, tracer), erlang:trace_info(Self, flags)},
    1 = erlang:trace(Self, false, [call]),
    1 = erlang:trace(Self, true, [call, {tracer, Tracer}, {tracer, erl_tracer, not_a_tracer}]),
    Inert = {erlang:trace_info(Self, tracer), erlang:trace_info(Self, flags)},
    Tracer ! stop,
    {Process, Inert} =:= {{{tracer, Tracer}, {flags, [call]}}, {{tracer, []}, {flags, []}}}.

%% Turning tracing on with an inert tracer still refuses a process that another live
%% tracer traces, and leaves that tracer in place.
inert_tracer_keeps_a_live_tracer() ->
    Self = self(),
    Tracer = spawn(fun() -> receive stop -> ok end end),
    1 = erlang:trace(Self, true, [call, {tracer, Tracer}]),
    Refused =
        try erlang:trace(Self, true, [call, {tracer, erl_tracer, not_a_tracer}])
        catch error:badarg -> badarg end,
    Kept = erlang:trace_info(Self, tracer),
    1 = erlang:trace(Self, false, [call]),
    Tracer ! stop,
    {Refused, Kept} =:= {badarg, {tracer, Tracer}}.

%% A port whose earlier tracer is a port that has since closed is traced by nobody, so an
%% inert tracer is accepted rather than refused (`start_trace`, `erts_is_tracer_enabled`).
%% The caller supplies the open port, already carrying the closed tracer port.
inert_tracer_ignores_a_closed_tracer_port(Port) ->
    1 = erlang:trace(Port, true, [send, {tracer, erl_tracer, not_a_tracer}]),
    true.

%% The system sequential tracer is a live local process.
sequential_tracer_must_be_live() ->
    Dead = spawn(fun() -> ok end),
    Mon = erlang:monitor(process, Dead),
    receive {'DOWN', Mon, process, Dead, _} -> ok end,
    Refused =
        try erlang:system_flag(sequential_tracer, Dead)
        catch error:badarg -> badarg end,
    Unchanged = erlang:system_info(sequential_tracer),
    Self = self(),
    false = erlang:system_flag(sequential_tracer, Self),
    Installed = erlang:system_info(sequential_tracer),
    Self = erlang:system_flag(sequential_tracer, false),
    {Refused, Unchanged, Installed}
        =:= {badarg, {sequential_tracer, false}, {sequential_tracer, Self}}.

%% A driver monitor's answer is a system message: send tracing does not see it.
ddll_monitor_is_not_send_traced() ->
    Self = self(),
    Tracer = spawn(fun() -> collect([]) end),
    1 = erlang:trace(Self, true, [send, {tracer, Tracer}]),
    Ref = erl_ddll:monitor(driver, {tcp_inet, loaded}),
    receive {'UP', Ref, driver, tcp_inet, permanent} -> ok end,
    Self ! plain,
    receive plain -> ok end,
    erlang:trace(Self, false, [send]),
    Tracer ! {report, Self},
    Traced = receive {traced, List} -> List end,
    Sent = [Msg || {trace, _, send, Msg, _} <- Traced],
    lists:member(plain, Sent) andalso not any_driver_answer(Sent).

%% Local, as the probe runs without the `lists` module loaded.
any_driver_answer([{'UP', _, driver, _, _} | _]) -> true;
any_driver_answer([_ | Rest]) -> any_driver_answer(Rest);
any_driver_answer([]) -> false.

collect(Acc) ->
    receive
        {report, From} -> From ! {traced, lists:reverse(Acc)};
        Trace -> collect([Trace | Acc])
    end.

%% A breakpoint set while the module is loaded, then kept across a reload.
arm_breakpoint() ->
    {ok, Line} = dreamvm_debug:breakpoint(?MODULE, bp_target_line(), true),
    {ok, #{instrumented := true, lines := [Line]}} = dreamvm_debug:breakpoints(?MODULE),
    Line.

%% Once the last line is cleared nothing runs instrumented, however the module
%% was loaded.
clear_breakpoint_reports_inactive() ->
    {ok, #{lines := [Line]}} = dreamvm_debug:breakpoints(?MODULE),
    {ok, _} = dreamvm_debug:breakpoint(?MODULE, Line, false),
    {ok, #{instrumented := false, lines := []}} = dreamvm_debug:breakpoints(?MODULE),
    true.

bp_target_line() -> ?LINE + 2.
bp_target(X) ->
    A = X + 10,
    A * 2.
