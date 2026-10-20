%% The target waits at the bottom of its real interpreted stack. Read both
%% scalar stack accounting and canonical frames before releasing its call.
-module(jit_retained_external_observer).
-export([inspect/1, inspect_deep/1, repeat/2, repeat_retire/2,
         hold/2, hold_native/2, hold_raise/2, hold_badmatch/2, hold_retire/2,
         hold_pause/2,
         recursive_hold/2, recursive_hold_native/2, recursive_hold_raise/2,
         recursive_hold_badmatch/2, recursive_hold_pause/2,
         recursive_hold_zero/2, recursive_hold_zero_pause/2, recursive_hold_chain/2]).

inspect(Pid) ->
    {stack_size, Size} = process_info(Pid, stack_size),
    {current_stacktrace, Stack} = process_info(Pid, current_stacktrace),
    Pid ! continue,
    {Size, Stack}.

repeat(0, T) -> T;
repeat(N, T) ->
    _ = jit_retained_external:hold(64, T),
    repeat(N - 1, T).

repeat_retire(0, T) -> T;
repeat_retire(N, T) ->
    _ = jit_retained_external:hold_retire(64, T),
    repeat_retire(N - 1, T).

%% Initial boot bytecode is interpreted. Actual calls into these distinct
%% caller MFAs nominate their already published native heads.
hold(N, T) -> jit_retained_external:hold(N, T).
hold_native(N, T) -> jit_retained_external:hold_native(N, T).
hold_raise(N, T) -> jit_retained_external:hold_raise(N, T).
hold_badmatch(N, T) -> jit_retained_external:hold_badmatch(N, T).
hold_retire(N, T) -> jit_retained_external:hold_retire(N, T).
hold_pause(N, T) -> jit_retained_external:hold_pause(N, T).

recursive_hold(N, T) -> jit_retained_recursive:hold(N, T).

recursive_hold_native(N, T) -> jit_retained_recursive:hold_native(N, T).

recursive_hold_raise(N, T) -> jit_retained_recursive:hold_raise(N, T).

recursive_hold_badmatch(N, T) -> jit_retained_recursive:hold_badmatch(N, T).

recursive_hold_pause(N, T) -> jit_retained_recursive:hold_pause(N, T).

recursive_hold_zero(N, T) -> jit_retained_recursive:hold_zero(N, T).

recursive_hold_zero_pause(N, T) -> jit_retained_recursive:hold_zero_pause(N, T).

recursive_hold_chain(N, T) -> jit_retained_recursive:hold_chain(N, T).

%% Include older A frames beyond B's recursive prefix in the real observer.
inspect_deep(Pid) ->
    Old = erlang:system_flag(backtrace_depth, 64),
    {stack_size, Size} = process_info(Pid, stack_size),
    {current_stacktrace, Stack} = process_info(Pid, current_stacktrace),
    _ = erlang:system_flag(backtrace_depth, Old),
    Pid ! continue,
    {Size, Stack}.
