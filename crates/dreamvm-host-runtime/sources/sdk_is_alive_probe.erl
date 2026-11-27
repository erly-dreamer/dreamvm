%% Standalone SDK `erlang:is_alive/0` agreement probe: verifies that loaded
%% `.beam` bytecode sees `is_alive/0` callable (`false`), exported (`true`),
%% and non-builtin (`false`) on a standalone VM.
-module(sdk_is_alive_probe).
-export([run/0]).

run() ->
    {erlang:is_alive(),
     erlang:function_exported(erlang, is_alive, 0),
     erlang:is_builtin(erlang, is_alive, 0)}.
