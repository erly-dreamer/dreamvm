%% f52_match_spec_and_or: populated-table consumer for selected ETS match-spec
%% evaluation. Each entry reuses one raw match specification across repeated
%% select_count calls; ETS recompiles the raw spec as part of each call.
-module(f52_match_spec_and_or).
-export([and_count/2, or_count/2, control_count/2, semantic_controls/0]).

semantic_controls() ->
    Expected = [
        ['EXIT'],
        ['EXIT'],
        [true],
        [false],
        [true],
        [false],
        [true],
        [true]
    ],
    Expected = [
        run_expression({'and', false, not_boolean}),
        run_expression({'or', true, not_boolean}),
        run_expression({'and', true, {'or', false, true}}),
        run_expression({'or', false, {'and', true, false}}),
        run_expression({'and', true}),
        run_expression({'or', false}),
        run_expression(wide_and()),
        run_expression(wide_or())
    ],
    ok.

run_expression(Expression) ->
    ets:match_spec_run([value],
                       ets:match_spec_compile([{'_', [], [Expression]}])).

wide_and() ->
    list_to_tuple(['and' | lists:duplicate(32, true)]).

wide_or() ->
    list_to_tuple(['or' | lists:duplicate(31, false) ++ [true]]).

and_count(Rows, Repeats) ->
    run(Rows, Repeats,
        [{{'$1', '$2'}, [{'and', {'>=', '$2', 1}, {'=<', '$2', Rows}}], [true]}]).

or_count(Rows, Repeats) ->
    run(Rows, Repeats,
        [{{'$1', '$2'}, [{'or', {'<', '$2', 1}, {'>=', '$2', 1}}], [true]}]).

control_count(Rows, Repeats) ->
    run(Rows, Repeats,
        [{{'$1', '$2'}, [{'=<', '$2', Rows}], [true]}]).

run(Rows, Repeats, MatchSpec) when Rows > 0, Repeats > 0 ->
    Table = ets:new(f52_match_spec_and_or, [set, private]),
    try
        true = ets:insert(Table, [{Key, Key} || Key <- lists:seq(1, Rows)]),
        Expected = Rows * Repeats,
        Expected = count_scans(Table, MatchSpec, Rows, Repeats, 0),
        Expected
    after
        true = ets:delete(Table)
    end.

count_scans(_Table, _MatchSpec, _Rows, 0, Total) ->
    Total;
count_scans(Table, MatchSpec, Rows, Remaining, Total) ->
    Rows = ets:select_count(Table, MatchSpec),
    count_scans(Table, MatchSpec, Rows, Remaining - 1, Total + Rows).
