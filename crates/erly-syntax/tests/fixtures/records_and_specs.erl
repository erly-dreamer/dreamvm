-module(records_and_specs).
-export([make/1, classify/1]).

-record(rec, {a, b}).

%% The multi-field wildcard initialiser fills every field the record
%% declaration declares beyond the explicitly named ones (`b` here).
make(V) ->
    #rec{a = V, _ = none}.

-spec classify(integer()) -> ok;
             (binary()) -> error.
classify(_) ->
    ok.
