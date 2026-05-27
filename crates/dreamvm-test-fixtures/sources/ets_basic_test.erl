%% ets_basic_test: minimal ETS round-trip fixture.
%%
%% Exercises ets:new/2, ets:insert/2, and ets:lookup/2 from interpreted
%% bytecode via Vm::run_scheduled.  Used by the A5 fix-pass acceptance test
%% in dreamvm/src/lib.rs.
%%
%% run/0: create a set table, insert {key, 42}, look up key, return the
%%        value field (position 2) of the first result.
-module(ets_basic_test).
-export([run/0]).

run() ->
    Tid = ets:new(test_table, [set]),
    ets:insert(Tid, {key, 42}),
    [{key, Value}] = ets:lookup(Tid, key),
    ets:delete(Tid),
    Value.
