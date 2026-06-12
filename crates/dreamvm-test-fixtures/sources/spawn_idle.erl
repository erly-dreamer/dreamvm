%% spawn_idle -- idle-process memory-footprint fixture.
%%
%% PURPOSE
%%   Spawns N processes each blocked in `receive after infinity -> ok end`
%%   (truly idle: holding only a register file + minimal heap floor, no
%%   mailbox contents, no pending timers).  Once all N workers are alive,
%%   the coordinator sleeps for SLEEP_MS milliseconds then returns N.
%%
%%   The sleep window is the RSS-sampling opportunity: during that interval
%%   all N idle workers are alive simultaneously, so peak RSS of the VM
%%   process includes N * per-process floor.
%%
%%   BEAM compatibility: `receive after infinity` is the canonical deep-park
%%   primitive.  The `receive after SLEEP_MS` on the coordinator is a finite
%%   wait (no message arrives so the timeout fires); `erlang:system_time/1` +
%%   integer arithmetic avoids any OTP module dependencies beyond `erts`.
%%
%% USAGE (via `dream run` or `erl -noshell -eval`):
%%
%%   spawn_idle:run(N, SleepMs)
%%     Spawn N idle workers, sleep SleepMs ms, return N.
%%     The harness can sample /proc/<pid>/status VmHWM during the sleep.
%%
%%   spawn_idle:run(N)
%%     Convenience: run(N, 3000).
%%
%% N >= 0; SleepMs >= 0.  N=0 provides the baseline (VM floor with no
%% idle workers).

-module(spawn_idle).
-export([run/1, run/2, idle_worker/0]).

run(N) ->
    run(N, 3000).

run(N, SleepMs) when N >= 0, SleepMs >= 0 ->
    _Workers = spawn_n(N),
    receive after SleepMs -> ok end,
    N.

%% Spawn N idle worker processes and return the list of their pids.
spawn_n(0) ->
    [];
spawn_n(N) when N > 0 ->
    Pid = spawn(spawn_idle, idle_worker, []),
    [Pid | spawn_n(N - 1)].

%% Worker body: block indefinitely with no pending message.
%% This is the canonical deep-park form.  The process holds:
%%   - one stack frame (the receive instruction)
%%   - an empty mailbox
%%   - a minimal heap (no live data beyond the frame itself)
%%   - a full register file at whatever the VM's floor is
idle_worker() ->
    receive after infinity -> ok end.
