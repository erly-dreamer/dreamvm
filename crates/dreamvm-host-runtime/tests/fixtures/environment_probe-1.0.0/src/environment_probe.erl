-module(environment_probe).

-export([getenv/1, putenv/2, cmd/1]).

getenv(Key) ->
    os:getenv(Key).

putenv(Key, Value) ->
    os:putenv(Key, Value).

cmd(Command) ->
    os:cmd(Command).
