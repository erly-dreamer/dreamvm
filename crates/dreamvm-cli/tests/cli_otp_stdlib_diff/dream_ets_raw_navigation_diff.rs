//! Differential for exported `erts_internal:ets_raw_first/1` and
//! `ets_raw_next/2`. Hash traversal has an internal order, so only its key
//! set, duplicate handling, and invalid-anchor terminal are compared.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

capture(Fun) ->
    try Fun() of
        Value -> {ok, Value}
    catch
        error:badarg -> error_badarg;
        Class:Reason -> {Class, Reason}
    end.

raw_keys(_Table, '$end_of_table', _Left, Acc) ->
    lists:reverse(Acc);
raw_keys(_Table, _Key, 0, _Acc) ->
    overflow;
raw_keys(Table, Key, Left, Acc) ->
    raw_keys(Table, erts_internal:ets_raw_next(Table, Key),
             Left - 1, [Key | Acc]).

hash_case(Type) ->
    Table = ets:new(ets_raw_keys, [Type]),
    true = ets:insert(Table, [{a, 1}, {a, 2}, {b, 3}, {c, 4}]),
    Keys = raw_keys(Table, erts_internal:ets_raw_first(Table), 16, []),
    Summary = {lists:sort(Keys),
               length(Keys) =:= length(lists:usort(Keys)),
               capture(fun() -> erts_internal:ets_raw_next(Table, absent) end)},
    true = ets:delete_all_objects(Table),
    io:format("hash_~s|~0p~n",
              [Type, {Summary, erts_internal:ets_raw_first(Table)}]).

ordered_case() ->
    Table = ets:new(ets_raw_ordered, [ordered_set]),
    true = ets:insert(Table, [{5, a}, {1, b}, {3, c}]),
    io:format("ordered|~0p~n",
              [{erts_internal:ets_raw_first(Table),
                erts_internal:ets_raw_next(Table, 2),
                erts_internal:ets_raw_next(Table, 3),
                erts_internal:ets_raw_next(Table, 5),
                raw_keys(Table, erts_internal:ets_raw_first(Table), 16, [])}]).

main(_) ->
    hash_case(set),
    hash_case(bag),
    ordered_case(),
    halt(0).
"#;

#[test]
fn exported_raw_ets_navigation_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("ets-raw-navigation", ".escript", PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    assert_eq!(
        otp,
        vec![
            "hash_set|{{[a,b,c],true,error_badarg},'$end_of_table'}",
            "hash_bag|{{[a,b,c],true,error_badarg},'$end_of_table'}",
            "ordered|{1,3,5,'$end_of_table',[1,3,5]}",
        ],
        "sanity: pinned OTP raw ETS navigation changed:\n{otp:#?}\nfull output:\n{otp_out}",
    );
    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM exported raw ETS navigation diverged from pinned OTP",
    );
}
