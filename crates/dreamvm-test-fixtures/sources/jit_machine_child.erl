%% Keep the original opaque term in the caller Y bank across the sole
%% external call. The child has only local recursion and returns that term.
-module(jit_machine_child).
-export([hold/2]).

hold(N, T) ->
    _ = rec_hold:hold(N, T),
    T.
