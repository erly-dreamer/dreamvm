%% erl_debugger attach / breakpoint hit / suspend / resume differential fixture.
%%
%% Exercises the full OTP 28+ process-debugger protocol end to end:
%%   1. a debugger process registers itself (erl_debugger:register/1);
%%   2. a worker hits a breakpoint -- it calls erts_internal:breakpoint/4
%%      directly, which is EXACTLY what a compiler-instrumented executable line
%%      emits when a breakpoint is enabled on it;
%%   3. erts_internal:breakpoint/4 (pure Erlang) calls notify_breakpoint_hit/3,
%%      which delivers {debugger_event, Session, {breakpoint, Pid, MFA, Line,
%%      Resume}} to the debugger and returns ok;
%%   4. the worker SUSPENDS in `receive ResumeRef` inside breakpoint/4;
%%   5. the debugger observes the event and calls Resume(), releasing the
%%      worker, which then completes.
%%
%% The returned tuple encodes every observable: the hit pid identity, the MFA
%% and line reported to the debugger, that the worker was genuinely suspended
%% (no completion within the window), and that it completed after resume.
%%
%% Differential oracle: run this module on OTP 29 started with `erl +D`
%% (debugger support), which is required for erl_debugger:register/1 to work.
-module(erl_debugger_attach_test).
-export([run/0]).

run() ->
    Parent = self(),
    Dbg = spawn(fun() -> debugger_loop(Parent) end),
    %% Wait until the debugger has registered.
    receive {registered, Dbg, _Session} -> ok end,
    %% Start a worker that hits a breakpoint at {?MODULE, target, 1}, line 42.
    spawn(fun() ->
              Parent ! {worker_started, self()},
              erts_internal:breakpoint(?MODULE, target, 1, 42),
              Parent ! {worker_done, self()}
          end),
    WorkerPid = receive {worker_started, W} -> W end,
    %% The debugger reports the breakpoint event it received.
    {HitPid, HitMFA, HitLine} =
        receive {breakpoint_hit, P, MFA, L} -> {P, MFA, L} end,
    %% The worker must be suspended in breakpoint/4's resume-receive: it must
    %% NOT have sent worker_done yet.
    Suspended = receive {worker_done, _} -> not_suspended after 200 -> suspended end,
    %% Tell the debugger to fire Resume(), releasing the worker.
    Dbg ! do_resume,
    Completed = receive {worker_done, _} -> completed after 2000 -> timed_out end,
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
