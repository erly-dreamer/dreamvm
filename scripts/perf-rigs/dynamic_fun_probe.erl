%% Keep the callback opaque at the exported entry so OTP cannot replace its
%% application with a direct local call, as it can for a private known fun.
-module(dynamic_fun_probe).
-export([run/2, local_fun/0, external_fun/0, identity/1]).

local_fun() -> fun(Value) -> Value end.
external_fun() -> fun ?MODULE:identity/1.
identity(Value) -> Value.

run(Count, Function) when is_integer(Count), Count >= 0, is_function(Function, 1) ->
    loop(Count, Function, 0).

loop(0, _, Result) -> Result;
loop(Count, Function, _) -> loop(Count - 1, Function, Function(Count)).
