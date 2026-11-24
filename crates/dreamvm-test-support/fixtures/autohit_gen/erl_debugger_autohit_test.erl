%% erl_debugger AUTO-HIT differential fixture (OTP 28+ line-breakpoint debugger).
%%
%% Unlike erl_debugger_attach_test -- which calls erts_internal:breakpoint/4
%% directly -- this exercises the AUTO-HIT path: a line breakpoint installed
%% purely via erl_debugger:breakpoint/3 must suspend a worker that RUNS the
%% instrumented line, with NO explicit erts_internal:breakpoint/4 anywhere in
%% the source. That is exactly what a +beam_debug_info-compiled module's
%% executable line does in OTP: the emulator's i_enabled_line_breakpoint calls
%% erts_internal:breakpoint(M, F, A, Line) with the current function's MFA
%% (beam_bp.c erts_line_breakpoint_hit__prepare_call). DREAM has no per-line
%% instruction flag; its instrumented body-marker hook checks the debugger's
%% line-breakpoint registry and fires the identical notify + suspend path.
%%
%% Line 26 is target/1's body -- the breakpoint line (keep it in sync with the
%% erl_debugger:breakpoint/3 call below if the layout changes).
%%
%% Differential oracle (OTP 29.0.5, `erlc +beam_debug_info` + `erl +D`):
%%   erl_debugger_autohit_test:run/0 ->
%%     {true, {erl_debugger_autohit_test, target, 1}, 26, suspended, 43}
%%
%% Compiled with +beam_debug_info via fixtures/autohit_gen/gen.escript.
-module(erl_debugger_autohit_test).
-export([run/0, target/1, badkey/0, live_roots/0, live_target/3, traced_live_roots/0]).

target(X) ->
    X * 2 + 1.

run() ->
    Parent = self(),
    Dbg = spawn(fun() -> debugger_loop(Parent) end),
    receive {registered, Dbg, _Session} -> ok end,
    %% AUTO-HIT: install a LINE breakpoint at target/1's body (line 26). No
    %% explicit erts_internal:breakpoint/4 is ever called by this module.
    ok = erl_debugger:breakpoint(?MODULE, 26, true),
    spawn(fun() ->
              Parent ! {worker_started, self()},
              Result = ?MODULE:target(21),
              Parent ! {worker_done, self(), Result}
          end),
    WorkerPid = receive {worker_started, W} -> W end,
    {HitPid, HitMFA, HitLine} =
        receive {breakpoint_hit, P, MFA, L} -> {P, MFA, L} end,
    Suspended = receive {worker_done, _, _} -> not_suspended after 200 -> suspended end,
    Dbg ! do_resume,
    Completed = receive {worker_done, _, R} -> R after 2000 -> timed_out end,
    receive resumed -> ok after 2000 -> ok end,
    {HitPid =:= WorkerPid, HitMFA, HitLine, Suspended, Completed}.

debugger_loop(Parent) ->
    {ok, Session} = erl_debugger:register(self()),
    Parent ! {registered, self(), Session},
    receive
        {debugger_event, Session, {breakpoint, Pid, MFA, Line, Resume}} ->
            Parent ! {breakpoint_hit, Pid, MFA, Line},
            receive do_resume -> ok end,
            Resume(),
            Parent ! resumed
    end.

%% breakpoint/3 error taxonomy: a line breakpoint on a NOT-LOADED module fails
%% with {error, {badkey, Module}} (OTP erl_debugger.c:359-368). Exercised by the
%% dreamvm-interp erl_debugger_autohit test; no debugger registration required
%% (the module-code check precedes it).
badkey() ->
    erl_debugger:breakpoint(no_such_module_xyzzy, 5, true).

%% All arguments remain live at this body's debug_line. Collection while the
%% wrapper waits for Resume must move their roots before restoring X registers.
live_target(A, B, C) ->
    {A, B, C}.

live_roots() ->
    Parent = self(),
    Dbg = spawn(fun() -> debugger_loop(Parent) end),
    receive {registered, Dbg, _Session} -> ok end,
    ok = erl_debugger:breakpoint(?MODULE, 70, true),
    Worker = spawn(fun() ->
                           A = lists:seq(1, 64),
                           B = #{payload => list_to_binary(A)},
                           C = {A, B, 1 bsl 80},
                           Result = ?MODULE:live_target(A, B, C),
                           Parent ! {worker_done, self(), Result}
                   end),
    {HitPid, HitMFA, HitLine} =
        receive {breakpoint_hit, P, MFA, L} -> {P, MFA, L} end,
    Suspended = receive {worker_done, _, _} -> false after 200 -> true end,
    Collected = erlang:garbage_collect(Worker),
    Dbg ! do_resume,
    Completed = receive {worker_done, Worker, R} -> R after 2000 -> timed_out end,
    receive resumed -> ok after 2000 -> ok end,
    ExpectedA = lists:seq(1, 64),
    ExpectedB = #{payload => list_to_binary(ExpectedA)},
    ExpectedC = {ExpectedA, ExpectedB, 1 bsl 80},
    {HitPid =:= Worker,
     HitMFA =:= {?MODULE, live_target, 3},
     HitLine =:= 70,
     Suspended, Collected,
     Completed =:= {ExpectedA, ExpectedB, ExpectedC}}.

%% The automatically entered loaded helper is a genuine globally traced call.
traced_live_roots() ->
    Parent = self(),
    Tracer = spawn(fun() -> helper_trace(Parent) end),
    1 = erlang:trace_pattern({erts_internal, breakpoint, 4},
                            [{'_', [], [{return_trace}]}], []),
    _ = erlang:trace(new, true, [call, {tracer, Tracer}]),
    Roots = live_roots(),
    Trace = receive {helper_trace, Tracer, Verdict} -> Verdict
            after 2000 -> timed_out
            end,
    _ = erlang:trace(new, false, [call]),
    1 = erlang:trace_pattern({erts_internal, breakpoint, 4}, false, []),
    {Roots, Trace, future_disable()}.

helper_trace(Parent) ->
    receive
        {trace, Worker, call,
         {erts_internal, breakpoint, [?MODULE, live_target, 3, 70]}} ->
            receive
                {trace, Worker, return_from, {erts_internal, breakpoint, 4}, ok} ->
                    Parent ! {helper_trace, self(), {true, true}}
            end
    end.

future_disable() ->
    Me = self(),
    0 = erlang:trace(new_processes, true, [call, procs, {tracer, Me}]),
    0 = erlang:trace(new_processes, false, [call]),
    First = spawn(fun() -> receive stop -> ok end end),
    WithoutTracer = erlang:trace_info(First, flags) =:= {flags, []}
                    andalso erlang:trace_info(First, tracer) =:= {tracer, []},
    First ! stop,
    0 = erlang:trace(new_processes, true, [call, procs, {tracer, Me}]),
    0 = erlang:trace(new_processes, false, [call, {tracer, Me}]),
    Second = spawn(fun() -> receive stop -> ok end end),
    WithTracer = erlang:trace_info(Second, flags) =:= {flags, [procs]}
                 andalso erlang:trace_info(Second, tracer) =:= {tracer, Me},
    Second ! stop,
    0 = erlang:trace(new_processes, false, [procs]),
    {WithoutTracer, WithTracer}.
