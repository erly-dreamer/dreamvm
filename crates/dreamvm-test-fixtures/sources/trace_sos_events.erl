%% set_on_spawn / set_on_first_spawn trace-flag inheritance fixture
%% (observability: complete the SOS/SOS1 inheritance the design's section-1
%% flag rows call out as "parsed; inheritance partial").
%%
%% The parent is traced with `[procs, set_on_spawn]` (resp.
%% `[procs, set_on_first_spawn]`) and a dedicated tracer. It spawns TWO
%% children in order. Each child registers a unique name then unregisters it,
%% which emits `register` / `unregister` procs sub-events ON THE CHILD -- but
%% only if the child INHERITED the parent's `procs` flag + tracer at spawn.
%%
%% Expected (probed against OTP 29.0.1):
%%
%%   [procs, set_on_spawn]        -- BOTH children inherit:
%%     {trace, C1, register,   sos_child_a}
%%     {trace, C1, unregister, sos_child_a}
%%     {trace, C1, exit,       normal}
%%     {trace, C2, register,   sos_child_b}
%%     {trace, C2, unregister, sos_child_b}
%%     {trace, C2, exit,       normal}
%%   (the parent also emits its own two `spawn` events + final `exit`.)
%%
%%   [procs, set_on_first_spawn]  -- ONLY the FIRST child inherits:
%%     {trace, C1, register,   sos_child_a}
%%     {trace, C1, unregister, sos_child_a}
%%     {trace, C1, exit,       normal}
%%   (C2 emits NOTHING -- the parent's SOS1|SOS cleared after the first spawn.)
%%
%% Pids are pinned structurally (asserted as "a pid", not an exact number);
%% the oracle keys on the CHILD's own register/unregister/exit events, which
%% appear iff inheritance fired. See `trace_sos_oracle.rs`.
%%
%% OTP source citations:
%%   - erts/emulator/beam/erl_process.c:12684 (erl_create_process: the
%%     F_TRACE_SOS|SOS1 inheritance + the SOS1 self-clearing on both sides)
%%   - erts/emulator/beam/register.c          (register/unregister proc events)
%%   - erts/emulator/beam/erl_trace.c         (trace_proc shapes)
-module(trace_sos_events).
-export([run/1, child/1]).

%% Spawn two children in order. `_Other` is unused but kept so the harness
%% entry-point signature matches the other procs fixtures (single arg).
run(_Other) ->
    spawn(?MODULE, child, [sos_child_a]),
    spawn(?MODULE, child, [sos_child_b]),
    ok.

%% A child emits a register/unregister procs pair on ITSELF, then exits normal.
%% If it inherited `procs` + the tracer at spawn, these events reach the tracer.
child(Name) ->
    register(Name, self()),
    unregister(Name),
    ok.
