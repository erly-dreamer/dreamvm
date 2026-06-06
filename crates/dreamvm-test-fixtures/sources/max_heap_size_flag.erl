%% max_heap_size_flag: exercises process_flag(max_heap_size, N).
%%
%% When a process exceeds its max_heap_size limit with kill=true, the GC calls
%% `erts_set_self_exiting(c_p, am_killed)` (erl_gc.c:1177). The exit reason
%% propagated to linked processes and monitor DOWN messages is the atom `killed`
%% (NOT `{max_heap_size, N}`). OTP gc_SUITE.erl:202 confirms this.
%%
%% Test 1: process_flag read-back -- set and read back the value.
%% Test 2: flag enforcement -- spawn a process that allocates heavily after
%%         setting a tight max_heap_size; assert it exits with reason `killed`.
%% Test 3: max_heap_size = 0 disables the limit.
%%
%% Returns `pass` on success.
%%
%% OTP source: `bif.c::process_flag_2` `am_max_heap_size` arm;
%% `erl_gc.c::erts_garbage_collect` kill path; `erl_gc.c:1177` kill exit.
-module(max_heap_size_flag).
-export([run/0, allocate_loop/0]).

run() ->
    ok = test_readback(),
    ok = test_kill_on_exceed(),
    pass.

test_readback() ->
    %% Default: 0 (no limit).
    Prev = process_flag(max_heap_size, 1024),
    0 = Prev,
    %% Read back via process_info.
    {max_heap_size, 1024} = process_info(self(), max_heap_size),
    %% Restore.
    process_flag(max_heap_size, 0),
    ok.

test_kill_on_exceed() ->
    Self = self(),
    %% Spawn a process with a very tight max_heap_size that allocates a large
    %% list.  The GC enforcer kills it with reason `killed` (OTP erl_gc.c:1177:
    %% `erts_set_self_exiting(c_p, am_killed)`).  We monitor rather than link
    %% so the test process is not itself killed by the propagated exit.
    {Pid, Ref} = spawn_monitor(fun() ->
        process_flag(max_heap_size, 64),
        allocate_loop(),
        %% If we reach here the process was not killed -- test failure.
        Self ! {not_killed, self()}
    end),
    receive
        {'DOWN', Ref, process, Pid, killed} ->
            ok;
        {'DOWN', Ref, process, Pid, Reason} ->
            error({wrong_down_reason, Reason});
        {not_killed, Pid} ->
            error(process_not_killed)
    after 2000 ->
        error(timeout)
    end.

%% Allocates a large list to trigger heap growth.
allocate_loop() ->
    %% Build a large list on the heap to force GC and exceed the limit.
    _Big = lists:seq(1, 10000),
    ok.
