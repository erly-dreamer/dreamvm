%% Keep the original opaque term in the caller Y bank across the sole
%% external call. The child has only local recursion and returns that term.
-module(jit_machine_child).
-export([hold/2, run/2]).

hold(N, T) ->
    _ = rec_hold:hold(N, T),
    T.

%% The harness leaves this prefix interpreted so the real child starts near
%% the end of an actual slot. Equality reads both values inside the process.
run(N, T) ->
    _ = burn(3900),
    R = hold(N, T),
    true = R =:= T,
    R.

burn(0) -> ok;
burn(N) -> burn(N - 1).
