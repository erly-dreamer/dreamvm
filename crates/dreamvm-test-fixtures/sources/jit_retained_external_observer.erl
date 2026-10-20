%% The target waits at the bottom of its real interpreted stack. Read both
%% scalar stack accounting and canonical frames before releasing its call.
-module(jit_retained_external_observer).
-export([inspect/1, repeat/2]).

inspect(Pid) ->
    {stack_size, Size} = process_info(Pid, stack_size),
    {current_stacktrace, Stack} = process_info(Pid, current_stacktrace),
    Pid ! continue,
    {Size, Stack}.

repeat(0, T) -> T;
repeat(N, T) ->
    _ = jit_retained_external:hold(64, T),
    repeat(N - 1, T).
