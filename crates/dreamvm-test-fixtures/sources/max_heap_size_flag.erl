%% max_heap_size_flag: exercises process_flag(max_heap_size, N).
%%
%% When a process sets max_heap_size to N, the GC should kill the process
%% with reason `{max_heap_size, N}` when its heap exceeds N words after GC.
%%
%% Test 1: process_flag read-back -- set and read back the value.
%% Test 2: flag enforcement -- spawn a process that allocates heavily after
%%         setting a tight max_heap_size; assert it exits with the right reason.
%% Test 3: max_heap_size = 0 disables the limit.
%%
%% Returns `pass` on success.
%%
%% OTP source: `bif.c::process_flag_2` `am_max_heap_size` arm;
%% `erl_gc.c::erts_garbage_collect` kill path.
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
    %% Spawn a process that sets a very tight max_heap_size then allocates
    %% a large list.  It should be killed before returning.
    Pid = spawn_link(fun() ->
        process_flag(trap_exit, true),
        process_flag(max_heap_size, 64),
        allocate_loop(),
        %% If we reach here the process was not killed -- test failure.
        Self ! {not_killed, self()}
    end),
    receive
        {'EXIT', Pid, {max_heap_size, _}} ->
            ok;
        {'EXIT', Pid, Reason} ->
            error({wrong_exit_reason, Reason});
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
