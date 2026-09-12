%% Selected lexical process-BIF oracle for erlang:whereis/1 and
%% erlang:function_exported/3.
%%
%% The argument-taking functions keep both calls as ordinary external BIF
%% sites in real OTP bytecode. The caught functions pin the exact badarg
%% terminals without asking the Rust harness to inspect an exception carrier.
-module(selected_name_export_observation).
-export([whereis_value/1,
         whereis_badarg/0,
         function_exported_value/3,
         function_exported_nonsmall/0]).

whereis_value(Name) ->
    erlang:whereis(Name).

whereis_badarg() ->
    try erlang:whereis(42) of
        Value -> {unexpected, Value}
    catch
        error:badarg -> badarg
    end.

function_exported_value(Module, Function, Arity) ->
    erlang:function_exported(Module, Function, Arity).

function_exported_nonsmall() ->
    try erlang:function_exported(erlang, self, 9223372036854775807) of
        Value -> {unexpected, Value}
    catch
        error:badarg -> badarg
    end.
