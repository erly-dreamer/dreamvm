%% CROSS-MODULE call loop (the "B" / callee half) -- the S7 CallExt workload.
%%
%% The leaf half of the `jit_callext_a` cross-module loop. `add/2` is a trivial
%% fixnum leaf; the point is not its body but that reaching it from
%% `jit_callext_a:run/2` costs a `call_ext` (cross-module) dispatch every
%% iteration. Keeping it a leaf means the measured delta is the boundary-cross
%% cost, not callee work. See `jit_callext_a.erl` for the rationale.
-module(jit_callext_b).
-export([add/2]).

add(A, B) when is_integer(A), is_integer(B) -> A + B.
