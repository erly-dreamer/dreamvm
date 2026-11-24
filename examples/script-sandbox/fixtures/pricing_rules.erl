-module(pricing_rules).
-export([quote/2, fib/1, spin/1, try_forbidden_os/0, try_forbidden_self/0, try_binary_bomb/1]).

quote(Subtotal, Credits) when is_integer(Subtotal), is_integer(Credits), Subtotal >= 0, Credits >= 0 ->
    Net = case Subtotal - Credits of
        Diff when Diff >= 0 -> Diff;
        _ -> 0
    end,
    Fee = Net div 10,
    {ok, Net, Fee, Net + Fee}.

fib(N) when is_integer(N), N >= 0 ->
    fib_loop(N, 0, 1).

fib_loop(0, A, _B) ->
    A;
fib_loop(N, A, B) ->
    fib_loop(N - 1, B, A + B).

spin(N) ->
    spin(N + 1).

try_forbidden_os() ->
    os:cmd("id").

try_forbidden_self() ->
    erlang:self().

try_binary_bomb(Bytes) when is_integer(Bytes), Bytes > 0 ->
    binary:copy(<<1>>, Bytes).
