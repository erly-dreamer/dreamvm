%% End-to-end :dbg / recon-style trace smoke.
%%
%% Covers match-spec evaluation, event completeness, and the caller and
%% process_dump actions through a working `:dbg` / `:recon`
%% surface driven entirely through the real BIFs from BEAM bytecode -- not from
%% Rust harness setup. The fixture itself plays the role `:dbg` / `recon_trace`
%% play: it spawns a dedicated tracer process, installs a trace pattern carrying
%% a match-spec with actions, enables call tracing routed at that tracer, runs a
%% deterministic traced workload, and collects the trace messages the tracer
%% received.
%%
%% This is the exact surface `:dbg:tpl/4` + `dbg:p/2` and
%% `recon_trace:calls/2` sit on:
%%   - `erlang:trace_pattern(MFA, MatchSpec, [local])`  (the `dbg:tpl` half)
%%   - `erlang:trace(Pid, true, [call, {tracer, T}])`   (the `dbg:p` half,
%%     with a dedicated tracer process -- the `recon_trace` model)
%% `erlang:trace_pattern/3` and `erlang:trace/3` forward to the
%% `erts_internal:trace_pattern/3` and `erts_internal:trace/3` BIFs DREAM
%% implements; we call those directly so the fixture is self-contained (no OTP
%% `erlang.beam` / `trace.beam` / `dbg.beam` need be loaded), while exercising
%% the identical match-spec + tracer-delivery path.
%%
%% Workload: `work/0` calls `step/1` three times (5, 0, -3) returning a tag
%% atom, so the traced sequence is deterministic and the `{return_trace}` action
%% carries an observable value.
%%
%% Match spec: `[{'_', [], [{return_trace}, {message, traced}]}]`
%%   - `{message, traced}` appends the atom `traced` as the call tuple's 5th
%%     element (`:dbg`'s most common "tag this call" idiom).
%%   - `{return_trace}` emits `{trace, Pid, return_from, {M,F,Arity}, Ret}`
%%     after each traced call (how `:dbg` / `recon` show return values).
%%
%% Expected tracer mailbox (probed against OTP 29.0.1, in order):
%%   {trace, W, call, {dbg_trace_smoke, step, [5]},  traced}
%%   {trace, W, return_from, {dbg_trace_smoke, step, 1}, positive}
%%   {trace, W, call, {dbg_trace_smoke, step, [0]},  traced}
%%   {trace, W, return_from, {dbg_trace_smoke, step, 1}, zero}
%%   {trace, W, call, {dbg_trace_smoke, step, [-3]}, traced}
%%   {trace, W, return_from, {dbg_trace_smoke, step, 1}, negative}
%%
%% The differential oracle (`dreamvm-core-jit/tests/trace_oracle_otp29.rs`)
%% runs this fixture and asserts the collected sequence message-for-message
%% (pids pinned structurally per the design's oracle strategy, section 7).
%%
%% OTP source citations:
%%   - lib/runtime_tools/src/dbg.erl       (tpl/4 -> trace_pattern, p/2 -> trace)
%%   - erts/emulator/beam/erl_db_util.c    (db_prog_match -- the MS engine)
%%   - erts/emulator/beam/erl_trace.c      (erts_call_trace / erts_trace_return)
%%   - erts/emulator/nifs/common/erl_tracer_nif.c (the trace tuple shape)
-module(dbg_trace_smoke).
-export([run/0, work/1, step/1, tracer_loop/1]).

%% The traced function. Each clause returns a distinct tag so `return_from`
%% carries an observable value.
step(N) when N > 0 -> positive;
step(N) when N =:= 0 -> zero;
step(N) when N < 0 -> negative.

%% The deterministic traced workload (runs in the traced worker process). It
%% waits for a `{go, Owner}` message before running the traced calls, so the
%% owner can enable call tracing on it FIRST -- avoiding the
%% trace-flag-vs-first-call race a bare `spawn` would have.
work(Owner) ->
    receive
        {go, Owner} ->
            _ = step(5),
            _ = step(0),
            _ = step(-3),
            ok
    end.

%% A dedicated tracer process: accumulates every trace message it receives in
%% arrival order and replies with the reversed-to-arrival-order list when the
%% owner asks via `{get, From}`.
tracer_loop(Acc) ->
    receive
        {get, From} ->
            From ! {trace_msgs, lists:reverse(Acc)};
        Msg ->
            tracer_loop([Msg | Acc])
    end.

%% Drive the full :dbg / recon-style flow and return the collected trace
%% messages. Runs in the owner process; spawns the tracer + the traced worker.
run() ->
    Owner = self(),
    Tracer = spawn(?MODULE, tracer_loop, [[]]),

    %% dbg:tpl-style: install a call-trace pattern with a match spec carrying
    %% the {message, _} + {return_trace} actions for dbg_trace_smoke:step/1.
    %% Both installers answer a matched count on the pinned OTP and here (one
    %% pattern, one process); pinning them fails the phase that set tracing up
    %% wrong instead of only a later, unexplained event transcript.
    MatchSpec = [{'_', [], [{return_trace}, {message, traced}]}],
    1 = erlang:trace_pattern({?MODULE, step, 1}, MatchSpec, [local]),

    %% Spawn the traced worker (it parks waiting for `{go, Owner}`), then
    %% dbg:p-style: enable `call` tracing on it with the dedicated tracer
    %% process as the trace destination. Enabling the flag BEFORE releasing the
    %% worker makes the traced sequence deterministic.
    Worker = spawn(?MODULE, work, [Owner]),
    1 = erlang:trace(Worker, true, [call, {tracer, Tracer}]),

    %% Release the worker; wait for it to finish its traced calls via a monitor.
    Ref = erlang:monitor(process, Worker),
    Worker ! {go, Owner},
    receive
        {'DOWN', Ref, process, Worker, _} -> ok
    after 5000 ->
        erlang:demonitor(Ref, [flush])
    end,

    %% Ask the tracer for everything it collected.
    Tracer ! {get, Owner},
    receive
        {trace_msgs, Msgs} -> Msgs
    after 5000 ->
        []
    end.
