%% Trace-event completeness fixture (observability O2).
%%
%% Exercises the procs sub-events beyond the spawn/exit pair that O1 covered:
%% `register`, `link`, `unlink`, `unregister`. A single-tracee, deterministic
%% workload so the trace message sequence is reproducible (design section 7:
%% single-order workloads, pids pinned structurally). The O2 differential
%% oracle (`dreamvm-core-jit/tests/trace_oracle_otp29.rs`) drives this fixture and
%% asserts the exact sequence -- plus the `{trace_ts, ...}` 5-tuple shape under
%% the timestamp flags and the `{trace, Pid, in|out, MFA}` scheduler events.
%%
%% Expected procs sequence (probed against OTP 29.0.1, [procs] on the tracee):
%%   {trace, W, register,   o2_worker}
%%   {trace, W, link,       Other}
%%   {trace, W, unlink,     Other}
%%   {trace, W, unregister, o2_worker}
%%   {trace, W, exit,       normal}
%%
%% Under [procs, timestamp] every tuple gains a trailing `{MS, S, US}` element
%% and the head atom flips to `trace_ts` (OTP `erl_tracer_nif.c:214-235`).
%%
%% OTP source citations:
%%   - erts/emulator/beam/register.c            (register/unregister proc events)
%%   - erts/emulator/beam/erl_proc_sig_queue.c  (link/unlink proc events)
%%   - erts/emulator/beam/erl_trace.c           (trace_proc / trace_sched shapes)
%%   - erts/emulator/nifs/common/erl_tracer_nif.c (trace_ts timestamp append)
-module(trace_o2_events).
-export([run/1]).

%% Perform the deterministic procs-event sequence against `Other` (a live pid
%% to link to), then exit normally so the `exit` event fires too.
run(Other) ->
    register(o2_worker, self()),
    link(Other),
    unlink(Other),
    unregister(o2_worker),
    ok.
