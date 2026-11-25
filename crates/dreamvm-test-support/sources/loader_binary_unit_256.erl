-module(loader_binary_unit_256).
-export([take/2]).

take(N, Bin) ->
    <<X:N/binary-unit:256, _/bits>> = Bin,
    X.
