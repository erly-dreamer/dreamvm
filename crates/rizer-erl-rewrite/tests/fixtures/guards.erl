-module(guards).
-export([test/1]).

test(X) when is_integer(X), X > 0;
             is_atom(X) ->
    {ok, X};
test(_) -> error.
