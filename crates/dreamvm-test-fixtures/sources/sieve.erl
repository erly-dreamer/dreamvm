%% Sieve of Eratosthenes -- compute all primes up to N.
%%
%% Classic BEAM micro-benchmark. Implements trial-division sieve over a list.
%% Used as a compute-bound, list-allocation stress for the scheduler.
%%
%% API:
%%   sieve:run(N) -> list of primes up to N, in ascending order.
%%
%% OTP citation: standard Erlang list comprehension and recursive patterns.
%% No BIFs beyond arithmetic and list construction.
-module(sieve).
-export([run/1]).

%% Return all primes up to N via Sieve of Eratosthenes on a list.
run(N) when N >= 2 ->
    Candidates = lists:seq(2, N),
    sieve(Candidates);
run(_N) ->
    [].

sieve([]) -> [];
sieve([P | Rest]) ->
    [P | sieve([X || X <- Rest, X rem P =/= 0])].
