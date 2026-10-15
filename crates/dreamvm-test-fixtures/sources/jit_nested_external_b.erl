%% See jit_nested_external_a: both halves must have real native text admitted.
-module(jit_nested_external_b).
-export([descend/1]).

descend(0) -> 0;
descend(N) when is_integer(N), N > 0 ->
    jit_nested_external_a:descend(N - 1) + 1.
