%% NON-tail self-recursion that keeps a HEAP term live in a Y slot across every
%% self-call, for the JIT Shape-1 recursion-unwind GC-survival gate. Each
%% activation of `hold(N, T)` saves the heap term `T` in a Y register while it
%% recurses (the trailing `T` is the clause's return value, so `T` must stay live
%% across the self-call -- caller-saved X1 is clobbered by the callee), then
%% returns `T` unchanged. When the native recursion unwinds mid-flight, every
%% activation's Y frame -- holding a live heap root -- must be spilled and
%% reconstructed into the process heap so a slot-boundary GC across the
%% yield/resume cannot lose or corrupt it. `hold(N, T)` returns `T` for all N; a
%% corrupted or dropped Y root shows up as a wrong/garbage return term.
-module(rec_hold).
-export([hold/2, hold_unwind/2]).

hold(0, T) -> T;
hold(N, T) when is_integer(N), N > 0 ->
    _ = hold(N - 1, T),
    T.

%% Keep the opaque Y0 live across non-tail calls on descent and unwind. Each
%% returning level runs a bounded second member cycle, so a depth below the
%% native parent cap still crosses real reduction turns during unwind.
hold_unwind(0, T) -> T;
hold_unwind(N, T) when is_integer(N), N > 0 ->
    _ = hold_unwind(N - 1, T),
    _ = spin_unwind(24, T),
    T.

spin_unwind(0, T) ->
    _ = hold_unwind(0, T),
    T;
spin_unwind(N, T) when is_integer(N), N > 0 ->
    _ = spin_unwind(N - 1, T),
    T.
