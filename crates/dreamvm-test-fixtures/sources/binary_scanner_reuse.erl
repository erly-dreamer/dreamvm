%% Exact match/matches/split outcomes across resumed search boundaries.
-module(binary_scanner_reuse).
-export([run/0]).

run() ->
    check(<<>>, <<"a">>, nomatch, [], [<<>>], [<<>>]),
    check(<<"abc">>, <<"zz">>, nomatch, [], [<<"abc">>], [<<"abc">>]),
    check(<<"aaa">>, <<"a">>, {0,1}, [{0,1},{1,1},{2,1}],
          [<<>>,<<>>,<<>>,<<>>], [<<>>,<<"aa">>]),
    check(<<"ababa">>, [<<"a">>,<<"ab">>], {0,2}, [{0,2},{2,2},{4,1}],
          [<<>>,<<>>,<<>>,<<>>], [<<>>,<<"aba">>]),
    check(<<"aaaaaa">>, [<<"aa">>,<<"aaa">>], {0,3}, [{0,3},{3,3}],
          [<<>>,<<>>,<<>>], [<<>>,<<"aaa">>]),
    check(<<"abcxabcda">>, [<<"a">>,<<"abcd">>], {0,1}, [{0,1},{4,4},{8,1}],
          [<<>>,<<"bcx">>,<<>>,<<>>], [<<>>,<<"bcxabcda">>]),
    Prefix = binary:copy(<<"x">>, 39999),
    Middle = binary:copy(<<"x">>, 39996),
    Subject = <<Prefix/binary,"abab",Middle/binary,"abz">>,
    check(Subject, [<<"a">>,<<"ab">>], {39999,2},
          [{39999,2},{40001,2},{79999,2}],
          [Prefix,<<>>,Middle,<<"z">>],
          [Prefix,<<"ab",Middle/binary,"abz">>]),
    pass.

check(Subject, Pattern, First, Matches, Parts, FirstParts) ->
    check_pattern(Subject, Pattern, First, Matches, Parts, FirstParts),
    Compiled = binary:compile_pattern(Pattern),
    check_pattern(Subject, Compiled, First, Matches, Parts, FirstParts).

check_pattern(Subject, Pattern, First, Matches, Parts, FirstParts) ->
    First = binary:match(Subject, Pattern),
    Matches = binary:matches(Subject, Pattern),
    Parts = binary:split(Subject, Pattern, [global]),
    FirstParts = binary:split(Subject, Pattern),
    ok.
