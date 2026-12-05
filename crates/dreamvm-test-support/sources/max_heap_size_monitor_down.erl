%% max_heap_size_monitor_down: the `killed` reason of a max_heap_size kill
%% reaches monitors as the DOWN reason.
%%
%% OTP `erl_gc.c::reached_max_heap_size` (defined at :3741) returns non-zero
%% when MAX_HEAP_SIZE_KILL is set (the kill-flag return at :3803); the
%% collection caller at :1205-1207 then invokes
%% `erts_set_self_exiting(p, am_killed)` at :1208.  The exit reason is the atom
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
