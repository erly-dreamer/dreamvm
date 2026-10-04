%% Public init subscription boundary used by independent-VM gate tests.
-module(init_started_gate).
-export([run/1, duplicate/0, late_name/0, arbitrary_started/0]).

run(Wait) ->
    Result = init:notify_when_started(self()),
    case Wait of
        true -> receive Message -> Message end;
        false -> Result
    end.

%% Repeated subscriptions each carry their own eventual notification.
duplicate() ->
    ok = init:notify_when_started(self()),
    ok = init:notify_when_started(self()),
    true = register(init_notify_duplicate_ready, self()),
    receive {init, started} -> ok end,
    receive {init, started} -> true end.

%% The name does not exist until after init has accepted its subscription.
late_name() ->
    ok = init:notify_when_started(init_notify_late_target),
    true = register(init_notify_late_target, self()),
    receive {init, started} -> true end.

%% Once started, init does not validate or send to the authored target.
arbitrary_started() ->
    init:notify_when_started({not_a_destination, #{nested => [1, {two, <<3>>}]}}).
