%% Call-trace patterns are a strict WHITELIST (observability O5 / `dbg:tpl`).
%%
%% This is the differential repro for the `dbg:tpl` end-to-end divergence: the
%% `call` trace flag enables call tracing, but a `{trace,_,call,_}` message is
%% only emitted for functions that carry a trace pattern (a breakpoint). A
%% process with `call` set but NO pattern installed traces NOTHING.
%%
%% DREAM previously implemented a "trace-all when no pattern" simplification:
%% with the `call` flag set and no trace pattern anywhere, EVERY call was
%% traced. That made the real `dbg` server flood its own tracer with traces of
%% dbg's internal functions (`dbg:do_tp`, `dbg:req`, `lists:foreach`, ...)
%% called between `dbg:p(self(), call)` and the `dbg:tpl(M,F,A)` pattern
%% install -- the window where no pattern yet exists. OTP delivers nothing in
%% that window: the `call` flag alone is not sufficient, a breakpoint must be
%% installed first.
%%
%% This fixture reproduces that window directly through the real BIFs (no OTP
%% `dbg.beam` need be loaded): it enables `call` tracing on a worker but
%% installs NO trace pattern, then runs a workload that makes two local calls.
%% OTP delivers ZERO trace messages (no breakpoint = no trace). Before the fix
%% DREAM delivered a `call` message for every call.
%%
%% Expected tracer mailbox (probed against OTP, in order):
%%   (empty) -- no breakpoint installed, so the `call` flag traces nothing.
%%
%% OTP source citations:
%%   - lib/runtime_tools/src/dbg.erl   (tpl/4 -> trace_pattern, p/2 -> trace)
%%   - erts/emulator/beam/beam_bp.c    (erts_generic_breakpoint -- per-MFA bp)
%%   - erts/emulator/beam/erl_trace.c  (erts_call_trace -- requires a breakpoint)
-module(tpl_whitelist).
-export([run/0, work/1, step/1, tracer_loop/1]).

%% A function with NO trace pattern. Calling it under the `call` flag (but with
%% no breakpoint installed) must produce no trace message.
step(N) when N > 0 -> positive;
step(_N) -> nonpositive.

%% Deterministic workload: make two local calls. No pattern is installed for
%% step/1, so neither call may be traced. Parks until released so the owner can
%% arm call tracing before the first call.
work(Owner) ->
    receive
        {go, Owner} ->
            _ = step(5),
            _ = step(-1),
            ok
    end.

%% Dedicated tracer: accumulate every trace message; reply on `{get, From}`.
tracer_loop(Acc) ->
    receive
        {get, From} -> From ! {trace_msgs, lists:reverse(Acc)};
        Msg -> tracer_loop([Msg | Acc])
    end.

%% Drive the `dbg:p(W, call)`-without-`dbg:tpl` flow and return the collected
%% messages -- the window where the `call` flag is armed but no pattern exists.
run() ->
    Owner = self(),
    Tracer = spawn(?MODULE, tracer_loop, [[]]),

    %% Spawn the parked worker, then dbg:p-style: enable `call` tracing routed
    %% at the dedicated tracer. Crucially, install NO trace pattern -- this is
    %% the no-breakpoint window the `dbg` server hits before `do_tp` stores the
    %% pattern.
    Worker = spawn(?MODULE, work, [Owner]),
    erlang:trace(Worker, true, [call, {tracer, Tracer}]),

    Ref = erlang:monitor(process, Worker),
    Worker ! {go, Owner},
    receive
        {'DOWN', Ref, process, Worker, _} -> ok
    after 5000 ->
        erlang:demonitor(Ref, [flush])
    end,

    Tracer ! {get, Owner},
    receive
        {trace_msgs, Msgs} -> Msgs
    after 5000 ->
        []
    end.
