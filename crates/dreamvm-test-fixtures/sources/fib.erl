%% Naive doubly-recursive Fibonacci.
%%
%% WHY THIS EXISTS: isolates function-call / recursion cost from the bignum
%% confound that factorial carries.  factorial(50000) is a bignum-multiply
%% chain -- DREAM's bignum path is competitive, so factorial flatters DREAM
%% and may mask a plain call/recursion regression.  fib(N) for moderate N
%% (e.g. N=38, result=39088169) stays in fixnum range on 64-bit BEAM and
%% produces exponential call volume (2^N recursive calls) with no bignum
%% arithmetic -- a pure call/recursion stress with small-integer operands.
%% This fixture is the companion workload in scripts/perf-throughput.sh.
-module(fib).
-export([fib/1]).

fib(0) -> 0;
fib(1) -> 1;
fib(N) when is_integer(N), N > 1 -> fib(N - 1) + fib(N - 2).
