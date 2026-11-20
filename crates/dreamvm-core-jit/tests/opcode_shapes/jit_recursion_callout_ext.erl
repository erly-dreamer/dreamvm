%% Gate-2 A1 regression: a recursion SCC whose non-member CALL-OUT makes a
%% multi-arg CROSS-MODULE call must not be miscompiled.
%%
%% `wrap_all/1` is a self-recursion SCC; its non-member call-out `wrap/1` makes a
%% 2-arg cross-module call whose FIRST argument is a fresh literal (`tag`), so
%% staging that call OVERWRITES the call-out's input register (X0 = the byte)
%% before the ext call -- exactly `inet_dns`'s
%% `hexd(X) -> io_lib:format("~2.16.0b", [X])`. When such a call-out was admitted
%% as a native recursion call-out, a cold-callee dispatch-slot trampoline deopt
%% re-executed the `Call` reading the clobbered X0 and passed the literal as the
%% byte -- a silent wrong result. DREAM now keeps an ext-calling recursion
%% call-out on the interpreter leaf path, so `run/1` must return the exact
%% element count (every element `{tag, x}`) the interpreter produces.
-module(jit_recursion_callout_ext).
-export([warm/1, run/1]).

wrap(A) -> jit_recursion_callout_leaf:combine(tag, A).

wrap_all([]) -> [];
wrap_all([A | T]) -> [wrap(A) | wrap_all(T)].

warm(0) ->
    ok;
warm(N) ->
    _ = wrap_all([a, b, c, d]),
    warm(N - 1).

run(Len) ->
    L = lists:duplicate(Len, x),
    scan(wrap_all(L), 0).

scan([], N) -> N;
scan([{tag, x} | T], N) -> scan(T, N + 1);
scan([Other | _], _N) -> {bug, Other}.
