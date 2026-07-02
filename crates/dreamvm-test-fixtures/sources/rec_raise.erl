%% NON-tail self-recursion that RAISES deep in the tree, for the JIT Shape-1
%% recursion-unwind validation gate. `r(N, Bad)` descends N non-tail self-calls
%% (the trailing `+ 1` keeps each activation live across its callee), saving the
%% heap-or-atom `Bad` in a Y slot; at the base clause `Bad + 1` raises `badarith`
%% (Bad is not a number). A correct JIT must UNWIND the native recursion to the
%% interpreter and re-raise with the faithful `error:badarith` class/reason AND a
%% stacktrace that matches the pure interpreter (rec_raise:r/2 repeated).
-module(rec_raise).
-export([r/2]).

r(0, Bad) -> Bad + 1;
r(N, Bad) when is_integer(N), N > 0 -> r(N - 1, Bad) + 1.
