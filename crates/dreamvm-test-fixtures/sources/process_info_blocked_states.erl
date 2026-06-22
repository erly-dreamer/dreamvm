%% process_info_blocked_states: cross-process `process_info/2` over a HIBERNATED
%% target and a plain receive-parked (WAITING) target, exercising the
%% introspection serve path (observability O4, ADR 0016).
%%
%% Why this fixture exists: `erlang:hibernate/3` collapses the call stack and
%% points the process at its resume MFA's entry, then DREAM parks it `Waiting`.
%% Before the fix, `process_info(HibernatedPid, current_function)` reported the
%% resume MFA (e.g. `{?MODULE, sleeper, 0}`) instead of OTP's `{erlang,
%% hibernate, 3}`, and `process_info(HibernatedPid, status)` reported
%% `suspended` instead of OTP's `waiting`.
%%
%% The two value divergences this pins against OTP 29.0.1 (verified live):
%%
%%   * HIBERNATE: a truly-hibernated process reports
%%       {status, waiting}                            (NOT `suspended`)
%%       {current_function, {erlang, hibernate, 3}}   (the BIF, NOT the resume MFA)
%%       {current_stacktrace, []}                     (the stack is discarded)
%%       {message_queue_len, 0}
%%     OTP `bif.c::hibernate_3` sets `c_p->current = BIF_TRAP_EXPORT(3)`; the
%%     stack is collapsed, so `current_stacktrace` is empty.
%%
%% The receive-infinity (plain WAITING) case is the baseline that was always
%% correct: {status, waiting}, {current_function, {?MODULE, looper, 0}} with a
%% non-empty stacktrace carrying the parked frame.
%%
%% No stdlib dependency (`lists`/`timer` are not autoloaded by the bare
%% scheduler test harness): the spin-wait + result assembly are hand-rolled,
%% matching the self-contained `process_info_*` sibling fixtures. `run/0`
%% returns `{ok, HibInfo, WaitInfo}` where each `*Info` is the `[{Key, Value}]`
%% proplist of the four probed keys, so the Rust oracle pins the values
%% structurally.
-module(process_info_blocked_states).
-export([run/0, hib_worker/1, sleeper/0, looper/0]).

%% Hibernate worker: announce readiness to the parent, then hibernate. On the
%% next (never-arriving) message it would resume at `sleeper/0`, which simply
%% re-hibernates -- so the process stays hibernated for the whole test.
hib_worker(Parent) ->
    Parent ! {hib_ready, self()},
    erlang:hibernate(?MODULE, sleeper, []).

sleeper() ->
    erlang:hibernate(?MODULE, sleeper, []).

%% A plain receive loop: parked in WAITING until a message arrives. Used for the
%% receive-infinity (plain WAITING) baseline.
looper() ->
    receive
        stop -> done;
        _ -> looper()
    end.

run() ->
    Parent = self(),

    %% --- HIBERNATE ---------------------------------------------------------
    H = spawn(?MODULE, hib_worker, [Parent]),
    receive
        {hib_ready, H} -> ok
    end,
    %% Spin until H has actually hibernated: its `current_function` flips to
    %% `{erlang, hibernate, 3}` only once the hibernate BIF has parked it.
    %% Bounded so a regression cannot loop forever (a wedge would surface as a
    %% harness "drained" panic anyway).
    ok = wait_hibernated(H, 2000),
    HibInfo = probe(H),

    %% --- RECEIVE-INFINITY (plain WAITING) ----------------------------------
    W = spawn(?MODULE, looper, []),
    ok = wait_status(W, waiting, 2000),
    WaitInfo = probe(W),
    W ! stop,

    {ok, HibInfo, WaitInfo}.

%% Probe the four blocked-state keys, returning a `[{Key, Value}]` proplist.
probe(Pid) ->
    [process_info(Pid, current_function),
     process_info(Pid, current_stacktrace),
     process_info(Pid, status),
     process_info(Pid, message_queue_len)].

%% Spin until `process_info(Pid, current_function) == {current_function,
%% {erlang, hibernate, 3}}` or the budget runs out.
wait_hibernated(_Pid, 0) ->
    timeout;
wait_hibernated(Pid, N) ->
    case process_info(Pid, current_function) of
        {current_function, {erlang, hibernate, 3}} -> ok;
        _ -> wait_hibernated(Pid, N - 1)
    end.

%% Spin until `process_info(Pid, status) == {status, Want}` or budget runs out.
wait_status(_Pid, _Want, 0) ->
    timeout;
wait_status(Pid, Want, N) ->
    case process_info(Pid, status) of
        {status, Want} -> ok;
        _ -> wait_status(Pid, Want, N - 1)
    end.
