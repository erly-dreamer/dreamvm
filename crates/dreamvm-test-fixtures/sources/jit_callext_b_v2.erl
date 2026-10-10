%% Alternate callee generation for actual generated-caller frame retirement.
%% Small inputs qualify the caller before ordinary external resolution selects
%% this throwing generation. The original add/2 fixture remains unchanged.
-module(jit_callext_b).
-export([add/2]).

add(A, B) when is_integer(A), is_integer(B) ->
    erlang:error(parked_caller).
