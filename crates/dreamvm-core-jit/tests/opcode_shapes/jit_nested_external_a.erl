%% Alternate modules so every recursive edge uses original external dispatch.
%% The addition after return prevents a tail-call surrogate.
-module(jit_nested_external_a).
-export([descend/1]).

descend(0) -> 0;
descend(N) when is_integer(N), N > 0 ->
    jit_nested_external_b:descend(N - 1) + 1.
