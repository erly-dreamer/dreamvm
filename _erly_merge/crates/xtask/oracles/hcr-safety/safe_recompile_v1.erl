%% safe_recompile_v1.erl -- v1 of the safe-recompile fixture pair.
%%
%% This module is compiled twice; the two .beam files form the "safe-recompile"
%% pair for rizer-hcr-safety fixture testing. The diff should be empty.
-module(safe_recompile_v1).

-export([hello/0, add/2]).

-vsn(1).

-spec hello() -> ok.
hello() -> ok.

-spec add(integer(), integer()) -> integer().
add(X, Y) -> X + Y.
