%% MUTUAL (SCC) non-tail recursion fixtures for the JIT increment-2 validation
%% gate. Increment 1 handled depth-1 SELF-recursion; this module exercises the
%% strongly-connected-component extension: a set of mutually-recursive local
%% functions batch-compiled into one native region, each member's cross-call a
%% reduction-charged native call that unwinds to the interpreter on
%% budget/burst exhaustion, spec-miss, or raise.
%%
%% Every clause does work AFTER the recursive call (`+ 1`, or a trailing term),
%% so each activation's frame stays LIVE across the call -- a genuine NON-TAIL
%% SCC, never a tail loop (a tail call compiles to `call_only`, which recursion
%% mode rejects). All arithmetic is fixnum (Tier-2 fast path).
%%
%% Shapes:
%%   ev/od           -- 2-function pure-cross SCC (neither self-calls). ev(N)=N.
%%   ta/tb/tc        -- 3-function cycle a->b->c->a. ta(N)=N.
%%   mf/mg           -- mixed SCC (fib-like): each of mf/mg makes BOTH a self-
%%                      call and a cross-call, each non-tail with a Y-saved
%%                      intermediate across the second call. Args stay opaque so
%%                      the optimiser cannot specialise a member away.
%%   hev/hod         -- 2-function SCC holding a HEAP term in a Y slot across
%%                      every cross-call (GC-survival gate). hev(N,T)=T.
%%   deopt_ev/deopt_od
%%                   -- 2-function SCC whose base multiplication overflows the
%%                      native i64 specialization after mutual-call descent.
%%   rev/rod         -- 2-function SCC that RAISES badarith at the base
%%                      (`Bad + 1`, Bad not a number); the reconstructed
%%                      stacktrace must interleave rev/rod exactly as the
%%                      interpreter produces.
-module(rec_mutual).
-export([ev/1, od/1, ta/1, mf/1, hev/2, traced_hev/2]).
-export([deopt_ev/2, deopt_call_ev/2, rev/2]).

%% --- 2-function pure-cross SCC. ev(N) = od(N) = N (each step adds 1). ---
ev(0) -> 0;
ev(N) when is_integer(N), N > 0 -> od(N - 1) + 1.

od(0) -> 0;
od(N) when is_integer(N), N > 0 -> ev(N - 1) + 1.

%% --- 3-function cycle a -> b -> c -> a. ta(N) = N. ---
ta(0) -> 0;
ta(N) when is_integer(N), N > 0 -> tb(N - 1) + 1.

tb(0) -> 0;
tb(N) when is_integer(N), N > 0 -> tc(N - 1) + 1.

tc(0) -> 0;
tc(N) when is_integer(N), N > 0 -> ta(N - 1) + 1.

%% --- Mixed self + cross SCC (fib-like). Each member makes a SELF-call and a
%% CROSS-call, the first result saved in a Y slot across the second (so both
%% members have live Y frames AND both self- and cross-edges). Opaque args keep
%% the optimiser from folding a member away. ---
mf(0) -> 0;
mf(1) -> 0;
mf(N) when is_integer(N), N > 1 -> mf(N - 2) + mg(N - 1).

mg(0) -> 0;
mg(1) -> 1;
mg(N) when is_integer(N), N > 1 -> mg(N - 2) + mf(N - 1).

%% --- Heap-in-Y mutual recursion (GC-survival). Each activation saves the heap
%% term T in a Y slot across the cross-call (the call result is discarded, T is
%% the return value), so a mid-flight unwind must spill + reconstruct every
%% activation's Y root. hev(N, T) = T for all N. ---
hev(0, T) -> T;
hev(N, T) when is_integer(N), N > 0 ->
    _ = hod(N - 1, T),
    T.

hod(0, T) -> T;
hod(N, T) when is_integer(N), N > 0 ->
    _ = hev(N - 1, T),
    T.

traced_hev(N, T) ->
    1 = erlang:trace(self(), true, [call]),
    hev(N, T).

%% --- Mid-chain specialization miss. The wrapper supplies a large fixnum that
%% native recursion carries to the base, where `T * T` overflows i64. The whole
%% fused group must unwind and replay in bytecode, which produces the bignum.
deopt_ev(0, T) -> T * T;
deopt_ev(N, T) when is_integer(N), N > 0 ->
    deopt_od(N - 1, T) + 1.

deopt_od(0, T) -> T * T;
deopt_od(N, T) when is_integer(N), N > 0 ->
    deopt_ev(N - 1, T) + 1.

deopt_call_ev(N, T) ->
    _ = deopt_ev(N, 1099511627776),
    T.

%% --- Deep mutual RAISE. Descends N non-tail cross-calls holding Bad in Y; at
%% the base `Bad + 1` raises badarith (Bad is not a number). The JIT must unwind
%% the whole native chain and re-raise with the interleaved rev/rod stacktrace
%% the interpreter produces. ---
rev(0, Bad) -> Bad + 1;
rev(N, Bad) when is_integer(N), N > 0 -> rod(N - 1, Bad) + 1.

rod(0, Bad) -> Bad + 1;
rod(N, Bad) when is_integer(N), N > 0 -> rev(N - 1, Bad) + 1.
