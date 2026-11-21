%% Target of erts_debug_breakpoint_test: calls into it are rerouted to the
%% caller's error handler while erts_debug:breakpoint/2 marks it, and int:i/1
%% interprets it (hence debug_info).
-module(erts_debug_breakpoint_target).
-compile(debug_info).
-export([double/1, outer/1, tail/1, inner/1, sum/1]).

double(X) -> 2 * X.

outer(X) -> {outer, inner(X)}.

tail(X) -> inner(X).

inner(X) -> {inner, X}.

sum(L) -> sum(L, 0).

sum([H | T], Acc) -> sum(T, Acc + H);
sum([], Acc) -> Acc.
