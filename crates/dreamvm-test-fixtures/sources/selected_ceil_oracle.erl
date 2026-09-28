-module(selected_ceil_oracle).
-export([run/1]).

%% Keep operands at the call boundary so the compiler emits real ceil/1 calls.
run({Small, Big, Positive, Negative, Boundary, Bad}) ->
    {erlang:ceil(Small),
     erlang:ceil(Big),
     erlang:ceil(Positive),
     erlang:ceil(Negative),
     erlang:ceil(Boundary),
     try erlang:ceil(Bad) of
         Unexpected -> {unexpected, Unexpected}
     catch
         error:badarg -> badarg
     end}.
