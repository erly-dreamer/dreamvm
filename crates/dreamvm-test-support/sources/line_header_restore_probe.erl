%% Verifies that a module header entering `-file("generated.ex", 1)` and
%% restoring `-file("line_header_restore_probe.erl", 40)` before the first
%% function leaves `Line` wire index 0 on `line_header_restore_probe.erl`
%% even under `+deterministic` (empty `Line` `fname_table` + `Dbgi` forms).
-module(line_header_restore_probe).
-file("generated.ex", 1).
-file("line_header_restore_probe.erl", 40).
-export([boom/1]).

boom(X) ->
    1 div X.
