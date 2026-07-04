-module(debug_line_target).
-export([classify/1, sum_list/1, fib/1, run/0]).

classify(N) when N < 0 ->
    negative;
classify(0) ->
    zero;
classify(N) when N rem 2 =:= 0 ->
    {even, N};
classify(N) ->
    {odd, N}.

sum_list(L) ->
    sum_list(L, 0).

sum_list([], Acc) ->
    Acc;
sum_list([H | T], Acc) ->
    sum_list(T, Acc + H).

fib(0) -> 0;
fib(1) -> 1;
fib(N) when N > 1 -> fib(N - 1) + fib(N - 2).

run() ->
    {classify(-5), classify(0), classify(4), classify(7),
     sum_list([1, 2, 3, 4, 5]), fib(10)}.
