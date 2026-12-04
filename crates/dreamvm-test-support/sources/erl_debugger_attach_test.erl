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
%% and line reported to the debugger, completion measured before and after
%% the resume request (the before-measurement is the window itself).
%%
%% Differential oracle: run this module on OTP 29 started with `erl +D`
%% (debugger support), which is required for erl_debugger:register/1 to work.
-module(erl_debugger_attach_test).
-export([run/0, registration_probe/0, breakpoint_probe/2]).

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
    %% Completion is measured before and after the resume request: no
    %% worker_done in the window means the worker had not completed when the
    %% breakpoint fired; the trailing ack receive is an unasserted drain.
    Suspended = receive {worker_done, _} -> not_suspended after 200 -> suspended end,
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

%% Normalize random session values while preserving each registration verdict.
%% Re-registration checks only the replacement token's integer type: token
%% values are runtime-generated, so token equality can be neither asserted
%% nor denied. OTP erl_debugger.c accepts a dead local target, then permits
%% replacement.
registration_probe() ->
    {ok, Session} = erl_debugger:register(self()),
    SmallSession = is_integer(Session),
    Already = erl_debugger:register(self()) =:= {error, already_exists},
    Wrong = registration_badarg(fun() ->
        erl_debugger:unregister(self(), Session bxor 1)
    end) andalso erl_debugger:whereis() =:= self(),
    {Other, Ref} = spawn_monitor(fun() -> receive stop -> ok end end),
    Noop = erl_debugger:unregister(Other, Session bxor 1) =:= ok
        andalso erl_debugger:whereis() =:= self(),
    ok = erl_debugger:unregister(self(), Session),
    Cleared = erl_debugger:whereis() =:= undefined,
    {ok, Again} = erl_debugger:register(self()),
    ReRegistered = is_integer(Again),
    ok = erl_debugger:unregister(self(), Again),
    Other ! stop,
    receive {'DOWN', Ref, process, Other, normal} -> ok end,
    {ok, DeadSession} = erl_debugger:register(Other),
    Dead = is_integer(DeadSession) andalso erl_debugger:whereis() =:= undefined,
    {ok, Replacement} = erl_debugger:register(self()),
    Replaced = is_integer(Replacement) andalso erl_debugger:whereis() =:= self(),
    ok = erl_debugger:unregister(self(), Replacement),
    {SmallSession, Already, Wrong, Noop, Cleared, ReRegistered, Dead, Replaced}.

registration_badarg(Fun) ->
    try Fun() of _ -> false
    catch error:badarg -> true
    end.

%% OTP narrows a Small line to C int for search, but returns the original
%% term in a failed line verdict. The supplied fixture remains instrumented.
breakpoint_probe(Module, Line) ->
    InvalidModule = registration_badarg(fun() ->
        erl_debugger:breakpoint([], Line, true)
    end),
    NegativeAfterNarrowing = registration_badarg(fun() ->
        erl_debugger:breakpoint(Module, 2147483648, true)
    end),
    InvalidFlag = registration_badarg(fun() ->
        erl_debugger:breakpoint(Module, Line, invalid)
    end),
    WideLine = 4294967296 + Line,
    Armed = erl_debugger:breakpoint(Module, WideLine, true) =:= ok,
    ok = erl_debugger:breakpoint(Module, Line, false),
    WideMissing = 4294967296 + 9999,
    OriginalError = erl_debugger:breakpoint(Module, WideMissing, true)
        =:= {error, {badkey, WideMissing}},
    {InvalidModule, NegativeAfterNarrowing, InvalidFlag, Armed, OriginalError}.
