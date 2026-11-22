//! Public ETS identifier, traversal-anchor, and wrapper-error differential.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

outcome(Fun) ->
    try Fun() of
        Value -> {value, Value}
    catch
        Class:Reason -> {Class, Reason}
    end.

stack_outcome(Fun) ->
    try Fun() of
        Value -> {value, Value}
    catch
        Class:Reason:Stack ->
            [{Module, Function, Args, _Location} | _] = Stack,
            {Class, Reason, {Module, Function, Args}}
    end.

info_case(Label, Table) ->
    io:format("info_~s|~0p~n",
              [Label,
               {outcome(fun() -> ets:info(Table) end),
                outcome(fun() -> ets:info(Table, size) end)}]).

terminal_next(Table, Key) ->
    case ets:next(Table, Key) of
        '$end_of_table' -> Key;
        Next -> terminal_next(Table, Next)
    end.

navigation_case(Type) ->
    Table = ets:new(ets_error_navigation, [Type, public]),
    true = ets:insert(Table, [{1, one}, {3, three}]),
    Missing =
        {outcome(fun() -> ets:next(Table, 2) end),
         outcome(fun() -> ets:prev(Table, 2) end),
         outcome(fun() -> ets:next_lookup(Table, 2) end),
         outcome(fun() -> ets:prev_lookup(Table, 2) end)},
    NextEnd = terminal_next(Table, ets:first(Table)),
    PrevEnd = case Type of
                  ordered_set -> ets:first(Table);
                  _ -> NextEnd
              end,
    NoNeighbor =
        {outcome(fun() -> ets:next(Table, NextEnd) end),
         outcome(fun() -> ets:prev(Table, PrevEnd) end),
         outcome(fun() -> ets:next_lookup(Table, NextEnd) end),
         outcome(fun() -> ets:prev_lookup(Table, PrevEnd) end)},
    io:format("navigation_~s|~0p|~0p~n", [Type, Missing, NoNeighbor]),
    true = ets:delete(Table).

navigation_objects_case(Type) ->
    Table = ets:new(ets_navigation_objects, [Type, public]),
    A = {<<1, 2>>, #{nested => [a | tail]}},
    B = {second, [x, y]},
    true = ets:insert(Table, [{1, A}, {1, B}, {1, A},
                              {3, A}, {3, B}, {3, A}]),
    First = ets:first(Table),
    {Key, Objects} = Next = ets:next_lookup(Table, First),
    Expected = case Type of
                   bag -> [{Key, A}, {Key, B}];
                   duplicate_bag -> [{Key, A}, {Key, B}, {Key, A}]
               end,
    Checks = {Key =:= ets:next(Table, First),
              lists:sort(Objects) =:= lists:sort(Expected),
              ets:prev_lookup(Table, First) =:= Next},
    io:format("navigation_objects_~s|~0p~n", [Type, Checks]),
    true = ets:delete(Table).

ordered_navigation_representation_case() ->
    Table = ets:new(ets_navigation_representation, [ordered_set, public]),
    A = {<<1, 2>>, #{nested => [a | tail]}},
    B = {second, [x, y]},
    true = ets:insert(Table, [{1.0, A}, {3.0, B}]),
    Checks = {ets:next_lookup(Table, 0) =:= {1.0, [{1.0, A}]},
              ets:next_lookup(Table, 1) =:= {3.0, [{3.0, B}]},
              ets:prev_lookup(Table, 4) =:= {3.0, [{3.0, B}]},
              ets:prev_lookup(Table, 3) =:= {1.0, [{1.0, A}]}},
    io:format("navigation_numeric_keys|~0p~n", [Checks]),
    true = ets:delete(Table).

hash_sentinel_case() ->
    Results = lists:map(fun(Type) ->
        Table = ets:new(ets_hash_sentinel, [Type, public]),
        true = ets:insert(Table, {'$end_of_table', sentinel}),
        Next = outcome(fun() -> ets:next_lookup(Table, '$end_of_table') end),
        Previous = outcome(fun() -> ets:prev_lookup(Table, '$end_of_table') end),
        true = ets:delete(Table),
        {Next =:= {value, '$end_of_table'},
         Previous =:= {value, '$end_of_table'}}
    end, [set, bag, duplicate_bag]),
    io:format("hash_sentinel|~0p~n", [Results]).

give_away_case() ->
    Parent = self(),
    Table = ets:new(ets_give_away, [set]),
    true = ets:insert(Table, {key, value}),
    Gift = {<<0:1024>>, #{nested => [a | tail]}, fun() -> gift_value end},
    Receiver = spawn(fun() ->
        receive
            {'ETS-TRANSFER', Received, From, {Bin, Map, Fun}} ->
                Parent ! {given, Received =:= Table, From =:= Parent,
                          ets:info(Received, owner) =:= self(),
                          ets:lookup(Received, key) =:= [{key, value}],
                          byte_size(Bin) =:= 128,
                          Map =:= #{nested => [a | tail]},
                          Fun() =:= gift_value},
                true = ets:give_away(Received, Parent, returned)
        end
    end),
    SelfRefusal = outcome(fun() -> ets:give_away(Table, self(), ignored) end),
    InvalidRefusal = outcome(fun() -> ets:give_away(Table, invalid_pid, ignored) end),
    true = ets:give_away(Table, Receiver, Gift),
    Given = receive
        {given, A, B, C, D, E, F, G} -> {A, B, C, D, E, F, G}
    after 5000 -> timeout
    end,
    Returned = receive
        {'ETS-TRANSFER', Table, Receiver, returned} ->
            ets:info(Table, owner) =:= Parent
    after 5000 -> timeout
    end,
    io:format("give_away|~0p~n", [{SelfRefusal, InvalidRefusal, Given, Returned}]),
    true = ets:delete(Table).

endpoint_values_case(Type) ->
    Table = ets:new(ets_endpoint_values, [Type, public]),
    try
        Empty = {ets:first_lookup(Table), ets:last_lookup(Table)},
        A = {<<1, 2>>, #{nested => [a | tail]}},
        B = {second, [x, y]},
        true = ets:insert(Table, [{1.0, A}, {1.0, B}, {1.0, A}]),
        Values = {ets:first_lookup(Table), ets:last_lookup(Table)},
        true = ets:delete_all_objects(Table),
        Cleared = {ets:first_lookup(Table), ets:last_lookup(Table)},
        io:format("endpoint_values_~s|~0p~n", [Type, {Empty, Values, Cleared}])
    after
        ets:delete(Table)
    end.

endpoint_access_case(Access) ->
    Parent = self(),
    Table = ets:new(ets_endpoint_access, [ordered_set, Access]),
    try
        true = ets:insert(Table, [{1.0, first}, {3.0, last}]),
        Owner = {ets:first_lookup(Table), ets:last_lookup(Table)},
        {Pid, Ref} = spawn_monitor(fun() ->
            Parent ! {self(), outcome(fun() -> ets:first_lookup(Table) end),
                      outcome(fun() -> ets:last_lookup(Table) end)}
        end),
        Other = receive {Pid, First, Last} -> {First, Last}
                after 5000 -> error(no_endpoint_read) end,
        receive {'DOWN', Ref, process, Pid, normal} -> ok
        after 5000 -> error(no_endpoint_exit) end,
        io:format("endpoint_access_~s|~0p~n", [Access, {Owner, Other}])
    after
        ets:delete(Table)
    end.

endpoint_fixed_case() ->
    Table = ets:new(ets_endpoint_fixed, [set, public]),
    try
        true = ets:insert(Table, [{K, deleted} || K <- lists:seq(1, 16)]),
        true = ets:safe_fixtable(Table, true),
        lists:foreach(fun(K) -> true = ets:delete(Table, K) end, lists:seq(1, 16)),
        true = ets:insert(Table, {42, <<0:1024>>}),
        Live = {ets:first_lookup(Table), ets:last_lookup(Table)},
        true = ets:delete(Table, 42),
        Empty = {ets:first_lookup(Table), ets:last_lookup(Table)},
        io:format("endpoint_fixed|~0p~n", [{Live, Empty}])
    after
        ets:safe_fixtable(Table, false),
        ets:delete(Table)
    end.

main(["endpoints"]) ->
    lists:foreach(fun endpoint_values_case/1, [set, bag, duplicate_bag, ordered_set]),
    lists:foreach(fun endpoint_access_case/1, [public, protected, private]),
    endpoint_fixed_case(),
    Invalid = [{outcome(fun() -> ets:first_lookup(T) end),
                outcome(fun() -> ets:last_lookup(T) end)}
               || T <- [ets_endpoint_missing, make_ref(), 17, []]],
    io:format("endpoint_invalid|~0p~n", [Invalid]),
    Stale = ets:new(ets_endpoint_stale, []),
    true = ets:delete(Stale),
    io:format("endpoint_stale|~0p~n", [{outcome(fun() -> ets:first_lookup(Stale) end),
                                      outcome(fun() -> ets:last_lookup(Stale) end)}]),
    halt(0);
main(_) ->
    give_away_case(),
    info_case("integer", 123),
    info_case("tuple", {bad, id}),
    info_case("binary", <<1>>),
    info_case("empty_list", []),
    info_case("list", [bad]),
    info_case("ordinary_reference", make_ref()),
    info_case("missing_atom", ets_error_missing),
    Stale = ets:new(ets_error_stale, [set]),
    true = ets:delete(Stale),
    info_case("stale_tid", Stale),

    lists:foreach(fun navigation_case/1,
                  [set, bag, duplicate_bag, ordered_set]),
    hash_sentinel_case(),
    lists:foreach(fun navigation_objects_case/1, [bag, duplicate_bag]),
    ordered_navigation_representation_case(),

    MatchSpec = [{{'$1', '_'}, [], ['$1']}],
    io:format("repair_bad_continuation|~0p~n",
              [stack_outcome(
                 fun() -> ets:repair_continuation(bad_continuation, MatchSpec) end)]),
    HashShape = {fake_table, 0, 0, make_ref(), [], 0},
    io:format("repair_bad_match_spec|~0p~n",
              [stack_outcome(
                 fun() -> ets:repair_continuation(HashShape, bad_match_spec) end)]),
    halt(0).
"#;

#[test]
fn ets_bounded_error_semantics_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("ets-error-semantics", ".escript", PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    assert_eq!(
        otp,
        vec![
            "give_away|{{error,badarg},{error,badarg},{true,true,true,true,true,true,true},true}",
            "info_integer|{{error,badarg},{error,badarg}}",
            "info_tuple|{{error,badarg},{error,badarg}}",
            "info_binary|{{error,badarg},{error,badarg}}",
            "info_empty_list|{{error,badarg},{error,badarg}}",
            "info_list|{{error,badarg},{error,badarg}}",
            "info_ordinary_reference|{{error,badarg},{error,badarg}}",
            "info_missing_atom|{{value,undefined},{value,undefined}}",
            "info_stale_tid|{{value,undefined},{value,undefined}}",
            "navigation_set|{{error,badarg},{error,badarg},{error,badarg},{error,badarg}}|{{value,'$end_of_table'},{value,'$end_of_table'},{value,'$end_of_table'},{value,'$end_of_table'}}",
            "navigation_bag|{{error,badarg},{error,badarg},{error,badarg},{error,badarg}}|{{value,'$end_of_table'},{value,'$end_of_table'},{value,'$end_of_table'},{value,'$end_of_table'}}",
            "navigation_duplicate_bag|{{error,badarg},{error,badarg},{error,badarg},{error,badarg}}|{{value,'$end_of_table'},{value,'$end_of_table'},{value,'$end_of_table'},{value,'$end_of_table'}}",
            "navigation_ordered_set|{{value,3},{value,1},{value,{3,[{3,three}]}},{value,{1,[{1,one}]}}}|{{value,'$end_of_table'},{value,'$end_of_table'},{value,'$end_of_table'},{value,'$end_of_table'}}",
            "hash_sentinel|[{true,true},{true,true},{true,true}]",
            "navigation_objects_bag|{true,true,true}",
            "navigation_objects_duplicate_bag|{true,true,true}",
            "navigation_numeric_keys|{true,true,true,true}",
            "repair_bad_continuation|{error,function_clause,{ets,repair_continuation,[bad_continuation,[{{'$1','_'},[],['$1']}]]}}",
            "repair_bad_match_spec|{error,badarg,{ets,match_spec_compile,[bad_match_spec]}}",
        ],
        "sanity: pinned OTP ETS error baseline changed:\n{otp:#?}\nfull output:\n{otp_out}",
    );
    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM ETS error semantics diverged from pinned OTP",
    );
}

#[test]
fn ets_endpoint_lookup_values_and_access_match_otp() {
    let Some(otp_root) = otp_root() else { return };
    let script = support::executable_tempfile("ets-endpoint-lookups", ".escript", PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &["endpoints"]);
    let dream_out = run_dream_escript(&otp_root, &script, &["endpoints"]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);
    assert_eq!(
        otp.len(),
        10,
        "complete pinned endpoint controls: {otp_out}"
    );
    assert!(
        otp.contains(&"endpoint_stale|{{error,badarg},{error,badarg}}".to_owned()),
        "pinned stale table refusal: {otp_out}"
    );
    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM ETS endpoint lookup values or access differ from pinned OTP",
    );
}
