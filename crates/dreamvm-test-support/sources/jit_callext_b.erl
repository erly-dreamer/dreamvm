%% CROSS-MODULE call loop (the "B" / callee half) -- the shared leaf callee for
%% both `callext` perf-harness legs.
%%
%% The leaf half of the `jit_callext_a` cross-module loop (the deopt leg) AND of
%% `jit_callext_native_a:hot/1` (the native lowering leg). `add/2` is a trivial
%% integer leaf (its guard accepts any integers and the harness feeds it
%% small fixnums); the point is not its body but that reaching it costs a `call_ext`
%% (cross-module) dispatch. Keeping it a leaf means the measured delta is the
%% boundary-cross cost, not callee work. See `jit_callext_a.erl` and
%% `jit_callext_native_a.erl` for each leg's rationale.
-module(jit_callext_b).
-export([add/2]).

add(A, B) when is_integer(A), is_integer(B) -> A + B.
