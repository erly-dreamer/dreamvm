%% Preserve an opaque caller value and real local native parents across a
%% non-tail user-module call. The independent target can remain interpreted.
-module(jit_retained_external).
-export([hold/2, hold_native/2, hold_raise/2, hold_pause/2]).

hold(0, T) ->
    _ = jit_retained_external_target:leaf(T),
    T;
hold(N, T) when is_integer(N), N > 0 ->
    _ = hold(N - 1, T),
    T.

hold_native(0, T) ->
    _ = jit_retained_external_target:nested(T),
    T;
hold_native(N, T) when is_integer(N), N > 0 ->
    _ = hold_native(N - 1, T),
    T.

hold_raise(0, T) ->
    _ = jit_retained_external_target:raise_leaf(T),
    T;
hold_raise(N, T) when is_integer(N), N > 0 ->
    _ = hold_raise(N - 1, T),
    T.

hold_pause(0, T) ->
    _ = jit_retained_external_target:paused(T),
    T;
hold_pause(N, T) when is_integer(N), N > 0 ->
    _ = hold_pause(N - 1, T),
    T.
