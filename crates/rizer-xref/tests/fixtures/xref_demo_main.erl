-module(xref_demo_main).
-export([start/0, helper/1, unused_export/0]).

start() ->
    R = xref_demo_util:double(21),
    xref_demo_dep:run(),
    xref_demo_dep:legacy(),
    L = lists:reverse([1,2,3]),
    A = erlang:atom_to_list(foo),
    {R, L, A}.

helper(X) ->
    xref_demo_main:does_not_exist(X, bar).

unused_export() ->
    ok.
