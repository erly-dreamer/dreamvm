%% Exact hibernate entry and continuation cases for the scheduler tests.
%% OTP 29.0.5: hibernate/3 abandons its caller; hibernate/0 resumes it.
-module(hibernate_entry).
-export([start/0, wake/1, ghost/0, bad_module/0, zero/0]).

start() ->
    erlang:hibernate(?MODULE, wake, [awake]),
    -1.

wake(Value) -> Value.

ghost() -> erlang:hibernate(ghost, wake, [7]).

bad_module() -> erlang:hibernate(42, wake, []).

zero() ->
    erlang:hibernate(),
    ok.
