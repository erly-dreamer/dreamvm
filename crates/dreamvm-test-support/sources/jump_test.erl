%% Exercises: jump (unconditional branch).
%%
%% select_val already emits jump instructions internally, but this module
%% uses an explicit if/case to force a jump opcode in isolation.
-module(jump_test).
-export([branch/1]).

%% Returns 'yes' if N > 0, 'no' otherwise.
%% The compiler emits a conditional + jump to the 'no' branch.
branch(N) when N > 0 -> yes;
branch(_) -> no.
