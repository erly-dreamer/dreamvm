-module(trivial_SUITE).

-export([all/0]).
-export([pass_one/1, pass_two/1, fail_one/1, fail_two/1]).

all() ->
    [pass_one, pass_two, fail_one, fail_two].

pass_one(_Config) ->
    io:format("trivial_SUITE pass_one~n", []),
    ok.

pass_two(_Config) ->
    io:format("trivial_SUITE pass_two~n", []),
    ok.

fail_one(_Config) ->
    erlang:error({ct_expected_failure, fail_one}).

fail_two(_Config) ->
    erlang:error({ct_expected_failure, fail_two}).
