%% Real member recursion keeps the opaque term in Y0. External calls at the
%% base clause execute while the original native parent prefix is nonempty.
-module(jit_retained_recursive).
-export([hold/2, hold_native/2, hold_raise/2, hold_badmatch/2, hold_pause/2,
         hold_zero/2, hold_zero_pause/2, hold_chain/2]).

%% Also exercise a member return followed by an external call during unwind.
hold(0, T) -> T;
hold(N, T) when is_integer(N), N > 0 ->
    _ = hold(N - 1, T),
    _ = jit_retained_external_target:leaf(T),
    T.

hold_native(0, T) ->
    _ = jit_retained_external_target:nested(T), T;
hold_native(N, T) when is_integer(N), N > 0 ->
    _ = hold_native(N - 1, T), T.

hold_raise(0, T) ->
    _ = jit_retained_external_target:raise_leaf(T), T;
hold_raise(N, T) when is_integer(N), N > 0 ->
    _ = hold_raise(N - 1, T), T.

hold_badmatch(0, T) ->
    _ = jit_retained_external_target:badmatch_leaf(T), T;
hold_badmatch(N, T) when is_integer(N), N > 0 ->
    _ = hold_badmatch(N - 1, T), T.

hold_pause(0, T) ->
    _ = jit_retained_external_target:paused(T), T;
hold_pause(N, T) when is_integer(N), N > 0 ->
    _ = hold_pause(N - 1, T), T.

hold_zero(0, T) ->
    _ = jit_retained_external_target:zero(), T;
hold_zero(N, T) when is_integer(N), N > 0 ->
    _ = hold_zero(N - 1, T), T.

%% The callee receives no copy of T. Only the native bank retains its terms.
hold_zero_pause(0, T) ->
    _ = jit_retained_external_target:paused_zero(), T;
hold_zero_pause(N, T) when is_integer(N), N > 0 ->
    _ = hold_zero_pause(N - 1, T), T.

%% A remains retained while B descends and publishes its pending call to C.
hold_chain(0, T) ->
    _ = jit_retained_recursive_callee:hold(8, T),
    T;
hold_chain(N, T) when is_integer(N), N > 0 ->
    _ = hold_chain(N - 1, T),
    T.
