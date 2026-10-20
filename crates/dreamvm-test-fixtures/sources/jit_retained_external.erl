%% Retain an opaque current Y value across admitted acyclic external calls.
%% Recursive members still have a stricter typed-hot admission gate.
-module(jit_retained_external).
-export([hold/2, hold_native/2, hold_raise/2, hold_pause/2]).

hold(_N, T) ->
    _ = jit_retained_external_target:leaf(T),
    T.

hold_native(_N, T) ->
    _ = jit_retained_external_target:nested(T),
    T.

hold_raise(_N, T) ->
    _ = jit_retained_external_target:raise_leaf(T),
    T.

hold_pause(_N, T) ->
    _ = jit_retained_external_target:paused(T),
    T.
