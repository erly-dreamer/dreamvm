%% jit_ytuple: JIT recursion-admission W3 fixtures -- Y-register tuple ops.
%%
%% Each function is a NON-tail self-recursion (recursion mode) that saves a tuple
%% or a tuple element in a Y slot across the recursive call, so the compiler
%% emits a `get_tuple_element` / `put_tuple2` with a Y-register operand -- the
%% shapes W3 admits (the tuple analog of the list saved-head cons that lane S
%% already admitted). Before W3 these forced the whole recursion onto the
%% interpreter.
-module(jit_ytuple).
-export([firstsum/1, pairbuild/1, nest/1]).

%% get_tuple_element with a Y-register DEST: the head pattern `{E, _}` proves the
%% tuple shape and extracts E, which is live across the non-tail `firstsum(T)`,
%% so E is spilled to a Y slot (`get_tuple_element {x,P}, 0, {y,E}`).
firstsum([]) ->
    0;
firstsum([{E, _} | T]) ->
    E + firstsum(T).

%% put_tuple2 with a Y-register SOURCE: H is saved across `pairbuild(T)`, then the
%% tuple `{H, R}` is built with H read from its Y slot
%% (`put_tuple2 {x,0}, [{y,0}, {x,0}]`).
pairbuild([]) ->
    done;
pairbuild([H | T]) ->
    R = pairbuild(T),
    {H, R}.

%% put_tuple2 with a Y-register DEST: the tuple `P` is built, then saved across
%% the non-tail `nest(T)`, so `put_tuple2` writes into a Y slot; the outer tuple
%% then reads P back from Y (a Y source too).
nest([]) ->
    nil;
nest([H | T]) ->
    P = {H, ok},
    R = nest(T),
    {P, R}.
