//! Public ETS `stats` and refc-binary introspection differential.

mod support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

kind(Value) when is_integer(Value) -> integer;
kind(Value) when is_float(Value) -> float.

stats_shape(false) -> false;
stats_shape(Stats) ->
    {Active, Average, RealDeviation, ExpectedDeviation,
     Minimum, Maximum, Kept, Locks} = Stats,
    {tuple_size(Stats),
     [kind(Value) || Value <- tuple_to_list(Stats)],
     Active >= 0,
     Average >= 0.0,
     RealDeviation >= 0.0,
     ExpectedDeviation >= 0.0,
     Minimum =< Maximum,
     Kept =:= 0,
     Locks > 0}.

stats_case(ordered_set) ->
    Table = ets:new(ets_info_stats, [ordered_set]),
    Empty = ets:info(Table, stats),
    true = ets:insert(Table, [{I, I} || I <- lists:seq(1, 600)]),
    Grown = ets:info(Table, stats),
    lists:foreach(fun(I) -> true = ets:delete(Table, I) end,
                  lists:seq(1, 300)),
    Deleted = ets:info(Table, stats),
    io:format("stats_ordered_set|~0p~n", [{Empty, Grown, Deleted}]);
stats_case(Type) ->
    Table = ets:new(ets_info_stats, [Type]),
    Empty = ets:info(Table, stats),
    true = ets:insert(Table, [{I, I} || I <- lists:seq(1, 600)]),
    Grown = ets:info(Table, stats),
    lists:foreach(fun(I) -> true = ets:delete(Table, I) end,
                  lists:seq(1, 300)),
    Deleted = ets:info(Table, stats),
    {EmptyActive, _, _, _, _, _, _, _} = Empty,
    {GrownActive, GrownAverage, _, _, _, _, _, _} = Grown,
    {DeletedActive, DeletedAverage, _, _, _, _, _, _} = Deleted,
    Summary =
        {stats_shape(Empty), stats_shape(Grown), stats_shape(Deleted),
         GrownActive > EmptyActive,
         DeletedActive =:= GrownActive,
         DeletedAverage < GrownAverage},
    io:format("stats_~s|~0p~n", [Type, Summary]).

binary_shape(Descriptors) ->
    Sizes = lists:sort([Size || {_Id, Size, _Refc} <- Descriptors]),
    Ids = lists:usort([Id || {Id, _Size, _Refc} <- Descriptors]),
    Refcs = lists:usort([Refc || {_Id, _Size, Refc} <- Descriptors]),
    Types = lists:all(
              fun({Id, Size, Refc}) ->
                      is_integer(Id) andalso Id >= 0 andalso
                      is_integer(Size) andalso Size >= 0 andalso
                      is_integer(Refc) andalso Refc > 0
              end,
              Descriptors),
    {length(Descriptors), Sizes, length(Ids), length(Refcs), Types}.

binary_case(Type) ->
    Table = ets:new(ets_info_binary, [Type]),
    Empty = binary_shape(ets:info(Table, binary)),
    Small = list_to_binary([1, 2, 3]),
    true = ets:insert(Table, {small, Small}),
    SmallOnly = binary_shape(ets:info(Table, binary)),
    true = ets:delete_all_objects(Table),
    Large = list_to_binary(lists:duplicate(1000, 7)),
    SmallSub = binary:part(Large, 100, 60),
    LargeSub = binary:part(Large, 100, 100),
    true = ets:insert(Table, {mixed, Small, Large, SmallSub, LargeSub}),
    Mixed = binary_shape(ets:info(Table, binary)),
    true = ets:delete(Table, mixed),
    Deleted = binary_shape(ets:info(Table, binary)),
    io:format("binary_~s|~0p~n", [Type, {Empty, SmallOnly, Mixed, Deleted}]).

main(_) ->
    Types = [set, bag, duplicate_bag, ordered_set],
    lists:foreach(fun stats_case/1, Types),
    lists:foreach(fun binary_case/1, Types),
    halt(0).
"#;

#[test]
fn ets_info_stats_and_binary_match_otp_contracts() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("ets-info-stats-binary", ".escript", PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    assert_eq!(
        otp,
        vec![
            "stats_set|{{8,[integer,float,float,float,integer,integer,integer,integer],true,true,true,true,true,true,true},{8,[integer,float,float,float,integer,integer,integer,integer],true,true,true,true,true,true,true},{8,[integer,float,float,float,integer,integer,integer,integer],true,true,true,true,true,true,true},true,true,true}",
            "stats_bag|{{8,[integer,float,float,float,integer,integer,integer,integer],true,true,true,true,true,true,true},{8,[integer,float,float,float,integer,integer,integer,integer],true,true,true,true,true,true,true},{8,[integer,float,float,float,integer,integer,integer,integer],true,true,true,true,true,true,true},true,true,true}",
            "stats_duplicate_bag|{{8,[integer,float,float,float,integer,integer,integer,integer],true,true,true,true,true,true,true},{8,[integer,float,float,float,integer,integer,integer,integer],true,true,true,true,true,true,true},{8,[integer,float,float,float,integer,integer,integer,integer],true,true,true,true,true,true,true},true,true,true}",
            "stats_ordered_set|{false,false,false}",
            "binary_set|{{0,[],0,0,true},{0,[],0,0,true},{2,[1000,1000],1,1,true},{0,[],0,0,true}}",
            "binary_bag|{{0,[],0,0,true},{0,[],0,0,true},{2,[1000,1000],1,1,true},{0,[],0,0,true}}",
            "binary_duplicate_bag|{{0,[],0,0,true},{0,[],0,0,true},{2,[1000,1000],1,1,true},{0,[],0,0,true}}",
            "binary_ordered_set|{{0,[],0,0,true},{0,[],0,0,true},{2,[1000,1000],1,1,true},{0,[],0,0,true}}",
        ],
        "sanity: pinned OTP ETS info baseline changed:\n{otp:#?}\nfull output:\n{otp_out}",
    );
    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM ETS stats/binary info diverged from pinned OTP",
    );
}
