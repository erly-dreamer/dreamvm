%% Curated oracle input: records.erl
%% Exercises c_record, c_record_pair.
-module(records).
-export([make/2, name/1]).

-record(person, {name, age}).

make(Name, Age) ->
    #person{name = Name, age = Age}.

name(#person{name = N}) ->
    N.
