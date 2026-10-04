%% Public init subscription boundary used by independent-VM gate tests.
-module(init_started_gate).
-export([run/1]).

run(Wait) ->
    Result = init:notify_when_started(self()),
    case Wait of
        true -> receive Message -> Message end;
        false -> Result
    end.
