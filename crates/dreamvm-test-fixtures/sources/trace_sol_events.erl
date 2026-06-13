%% set_on_link / set_on_first_link trace-flag inheritance fixture
%% (observability: complete the SOL/SOL1 inheritance the design's section-1
%% flag rows call out as "parsed; inheritance partial").
%%
%% The linker is traced with `[procs, set_on_link]` (resp.
%% `[procs, set_on_first_link]`) and a dedicated tracer. It spawns TWO targets
%% (NOT linked at spawn -- plain `spawn`, so set_on_spawn does not apply), each
%% of which parks on a `receive go -> ...`. The linker then `link/1`s each
%% target in order; at link time a target traced via SOL inherits the linker's
%% `procs` flag + tracer. The linker then sends each target `go`, and the target
%% performs a register/unregister procs pair ON ITSELF -- observable iff it
%% inherited at link time.
%%
%% Expected (probed against OTP 29.0.1):
%%
%%   [procs, set_on_link]         -- BOTH targets inherit at link:
%%     {trace, T1, register,   sol_target_a}
%%     {trace, T1, unregister, sol_target_a}
%%     {trace, T2, register,   sol_target_b}
%%     {trace, T2, unregister, sol_target_b}
%%
%%   [procs, set_on_first_link]   -- ONLY the FIRST linked target inherits:
%%     {trace, T1, register,   sol_target_a}
%%     {trace, T1, unregister, sol_target_a}
%%   (T2 emits NOTHING -- the linker's SOL1|SOL cleared after the first link.)
%%
%% Pids pinned structurally; the oracle keys on each target's own
%% register/unregister events, which appear iff link-inheritance fired.
%% See `trace_sos_oracle.rs` (covers both the SOS and SOL fixtures).
%%
%% OTP source citations:
%%   - erts/emulator/beam/erl_proc_sig_queue.c:602 (sig_enqueue_trace,
%%     ERTS_SIG_Q_OP_LINK: the F_TRACE_SOL|SOL1 inheritance + the SOL1
%%     self-clearing on both linker and target)
%%   - erts/emulator/beam/register.c               (register/unregister events)
-module(trace_sol_events).
-export([run/1, target/1]).

run(_Other) ->
    T1 = spawn(?MODULE, target, [sol_target_a]),
    T2 = spawn(?MODULE, target, [sol_target_b]),
    %% Link in order: SOL1 inheritance fires for T1 only; SOL fires for both.
    link(T1),
    link(T2),
    %% Release the targets so they run their register/unregister pair AFTER the
    %% link-time inheritance has been applied to their trace flags. The targets
    %% are independent processes; the scheduler drains them after the linker
    %% returns. The linker's `normal` exit is ignored by the linked targets
    %% (a `normal` link-exit signal does not kill a non-trapping process), so
    %% both targets survive to run their procs pair.
    T1 ! go,
    T2 ! go,
    ok.

target(Name) ->
    receive
        go ->
            register(Name, self()),
            unregister(Name),
            ok
    end.
