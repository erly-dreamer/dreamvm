-module(w1t_trace_probe).
-export([event_pattern_error_args/0, erl_tracer_state_must_name_a_tracer/0,
         sequential_tracer_must_be_live/0, ddll_monitor_is_not_send_traced/0,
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

%% `{tracer, erl_tracer, State}` names a process or port. Any other state is
%% refused rather than leaving the caller as the tracer.
erl_tracer_state_must_name_a_tracer() ->
    Self = self(),
    Result =
        try erlang:trace(Self, true, [send, {tracer, erl_tracer, not_a_tracer}])
        catch error:badarg -> badarg end,
    {Result, erlang:trace_info(Self, tracer)} =:= {badarg, {tracer, []}}.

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
