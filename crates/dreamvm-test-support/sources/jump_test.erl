%% Exercises: guarded clause selection.
%%
%% branch/1 compiles to an is_lt comparison test with a fail label and two
%% return paths (pinned OTP 29.1.2 emits no jump opcode here).
-module(jump_test).
-export([branch/1]).

%% Returns 'yes' if N > 0, 'no' otherwise.
branch(N) when N > 0 -> yes;
branch(_) -> no.
