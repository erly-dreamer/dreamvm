%% Verifies that an explicit `-file(...)` attribute in an `.erl` module stays
%% attached only to its own `LineFile::Named(_)` entries and never overrides
%% `LineFile::Source` (`line_file_probe.erl`) for earlier functions.
-module(line_file_probe).
-export([first/1, second/1]).

first(X) ->
    1 div X.

-file("generated.ex", 20).
second(X) ->
    1 div X.
