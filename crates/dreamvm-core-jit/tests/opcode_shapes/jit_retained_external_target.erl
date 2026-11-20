%% This module stays interpreted in the retained-caller consumer. Its local
%% frames consume more storage than the native caller originally admitted.
-module(jit_retained_external_target).
-export([leaf/1, nested/1, raise_leaf/1, badmatch_leaf/1, retire_nested/1, paused/1,
         zero/0, paused_zero/0]).

leaf(T) -> grow(2048, T).

nested(T) -> rec_hold:hold_unwind(224, T).

raise_leaf(T) ->
    _ = grow(2048, T),
    erlang:error(T).

grow(0, T) -> T;
grow(N, T) when is_tuple(T) ->
    _ = grow(N - 1, T),
    T.

paused(T) -> grow_pause(2048, T).

grow_pause(0, T) ->
    receive continue -> T end;
grow_pause(N, T) ->
    _ = grow_pause(N - 1, T),
    T.

%% An ordinary bytecode failure reaches exception unwind with the bank intact.
badmatch_leaf(T) ->
    _ = grow(2048, T),
    {expected} = T,
    T.

%% The original BIF funnel materializes the caller before put/2 effects.
%% Following native work must reach a real stop before quiet refill can defer
%% retirement of that original caller's executable owner indefinitely.
retire_nested(T) ->
    _ = put(retained_value, T),
    rec_hold:hold_unwind(224, T).

zero() -> ok.

paused_zero() -> receive continue -> ok end.
