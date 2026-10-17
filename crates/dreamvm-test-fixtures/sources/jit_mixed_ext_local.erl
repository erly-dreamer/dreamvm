%% A recursive body with a non-tail remote call ahead of its local recursive
%% call. The native integer product admits both call-return kinds in one body,
%% so its parent-record bookkeeping must tell them apart.
-module(jit_mixed_ext_local).
-export([f/1]).

f(0) -> 0;
f(N) when is_integer(N), N > 0 ->
    M = jit_callext_b:add(N, 0),
    M + f(N - 1).
