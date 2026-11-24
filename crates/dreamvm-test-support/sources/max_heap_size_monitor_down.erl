%% max_heap_size_monitor_down: regression test for F2 -- max_heap_size kill
%% reason propagated to monitor DOWN messages.
%%
%% OTP `erl_gc.c::reached_max_heap_size` (line 3771) returns non-zero when
%% MAX_HEAP_SIZE_KILL is set; the caller at line 1177 invokes
%% `erts_set_self_exiting(c_p, am_killed)`.  The exit reason is the atom
%% `killed` (NOT `{max_heap_size, N}` and NOT the `kill` signal).
%% OTP gc_SUITE.erl:202 and :230 both assert `{'DOWN', ..., killed}`.
%%
%% What this tests:
%%   1. A monitored process that exceeds its max_heap_size (kill=true) MUST
%%      deliver a DOWN message to the monitor observer.
%%   2. The DOWN reason MUST be the atom `killed`.
%%
%% Returns `pass` on success.
-module(max_heap_size_monitor_down).
-export([run/0, allocate_and_die/0]).

run() ->
    %% spawn_monitor/1 atomically spawns a process and installs a monitor.
    %% The child sets its own max_heap_size via process_flag (map form),
    %% then allocates a large list to trigger the GC kill.
    {Pid, Ref} = spawn_monitor(fun allocate_and_die/0),
    receive
        {'DOWN', Ref, process, Pid, killed} ->
            pass;
        {'DOWN', Ref, process, Pid, Reason} ->
            error({wrong_down_reason, Reason})
    after 5000 ->
        error({timeout, no_down_message, Pid})
    end.

%% Set a tight max_heap_size via process_flag (map form: #{size => N, kill =>
%% true}) then build a 500-element list.  The list takes >500 cons-cell words,
%% well above the 100-word limit, so the GC enforcer fires and kills this
%% process with reason `killed` before the function returns.
allocate_and_die() ->
    process_flag(max_heap_size, #{size => 100, kill => true, error_logger => false}),
    _Big = build_list(500),
    ok.

build_list(0) -> [];
build_list(N) -> [N | build_list(N - 1)].
