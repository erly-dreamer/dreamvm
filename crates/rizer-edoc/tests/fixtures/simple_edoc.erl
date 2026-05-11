%%% Hand-rolled EDoc fixture for rizer-edoc tests.
%%% Edit freely; gen-edoc-fixtures does not overwrite this file.
%%% This is a triple-percent banner line; it is NOT EDoc and should be skipped.

%% @doc A module exercising every EDoc tag in the canonical set.
%%
%% This multi-line @doc body continues here.
%% And on this third line.
%% @author Mizu <mizu@example.com>
%% @copyright 2024 rizer contributors
%% @since 1.0
%% @version 1.0.0
%% @title Simple EDoc Fixture
%% @reference See the EDoc user guide for details.
%% @deprecated Use the new API instead.
%% @hidden This module is internal.
%% @private
%% @see lists
%% @todo Finish the implementation.
%% @TODO This is the uppercase alias for todo; should normalise to Todo.
%% @return ok is returned (alias for returns).
%% @returns {ok, term()} | {error, term()}
%% @throws {error, bad_arg}
%% @end
-module(simple_edoc).
-export([greet/1, add/2, start/0]).

%% @spec greet(Name :: string()) -> ok
%% @param Name The name to greet.
%% @returns ok
greet(Name) ->
    io:format("Hello, ~s!~n", [Name]).

%% @type my_int() = non_neg_integer()
%% @equiv greet("world")
add(A, B) ->
    A + B.

%% @docfile "external_doc.edoc"
%% @headerfile "my_header.hrl"
%% @made_up This is an unknown tag and should surface as Unknown.
start() ->
    ok.
