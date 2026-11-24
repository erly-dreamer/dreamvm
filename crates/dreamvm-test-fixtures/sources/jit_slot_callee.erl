%% Gate-2 A0 dispatch-slot bench: the REAL, NON-INLINABLE leaf callee.
%%
%% The A0 checkpoint (retired Gate-2 JIT benchmark, historical doc in Git history) measures "a hot
%% compiled caller invoking a real, non-inlinable callee through its own
%% frame". `jit_callext_b:add/2` cannot serve that role: its body is a single
%% guarded `+`, which the caller-side `ExtRawFixnumOp` density path INLINES
%% (no call at all), so a bench over it measures inlined arithmetic, not the
%% slot-resolved call boundary. `mix/2` is deliberately a MULTI-op integer
%% body (band/bxor/+/band chained through intermediates): still a pure,
%% module-agnostic, ext_callable leaf, but past the raw-fixnum summary, so a
%% native caller must genuinely CALL it -- entry through its own native frame
%% via the dispatch slot (A0) or the baked FuncId (pre-A0 comparison leg).
%%
%% The masks keep every intermediate and the result comfortably in fixnum
%% range for any integer input, so a long driver loop never leaves the
%% small-integer lattice.
-module(jit_slot_callee).
-export([mix/2]).

mix(A, B) when is_integer(A), is_integer(B) ->
    X = A band 16#FFFF,
    Y = X bxor (B band 16#FFFF),
    (X + Y) band 16#3FFF.
