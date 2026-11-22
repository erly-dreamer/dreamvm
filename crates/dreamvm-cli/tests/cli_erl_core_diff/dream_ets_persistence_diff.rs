//! Public ETS snapshot identifier and validation differential against pinned OTP.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript, tempdir,
};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

outcome(Fun) ->
    try Fun() of
        Value -> {value, Value}
    catch
        Class:Reason -> {Class, Reason}
    end.

option_case(Label, Table, Path, Options) ->
    ok = file:write_file(Path, <<"sentinel">>),
    Result = outcome(fun() -> ets:tab2file(Table, Path, Options) end),
    Preserved = file:read_file(Path) =:= {ok, <<"sentinel">>},
    ok = file:delete(Path),
    io:format("~s|~0p|~0p~n", [Label, Result, Preserved]).

table_case(Label, Table, Path) ->
    _ = file:delete(Path),
    Result = outcome(fun() -> ets:tab2file(Table, Path) end),
    Absent = file:read_file(Path) =:= {error, enoent},
    io:format("~s|~0p|~0p~n", [Label, Result, Absent]).

main([Dir]) ->
    NamedPath = filename:join(Dir, "named.ets"),
    Named = ets:new(ets_persistence_named, [named_table, set, public]),
    true = ets:insert(Named, {named_key, named_value}),
    ok = ets:tab2file(Named, NamedPath),
    true = ets:delete(Named),
    {ok, NamedRestored} = ets:file2tab(NamedPath),
    io:format("named_restore|~0p~n",
              [{NamedRestored, is_atom(NamedRestored),
                NamedRestored =:= ets_persistence_named,
                ets:lookup(NamedRestored, named_key)}]),
    true = ets:delete(NamedRestored),
    ok = file:delete(NamedPath),

    UnnamedPath = filename:join(Dir, "unnamed.ets"),
    Unnamed = ets:new(ets_persistence_unnamed, [set, public]),
    true = ets:insert(Unnamed, {unnamed_key, unnamed_value}),
    ok = ets:tab2file(Unnamed, UnnamedPath),
    true = ets:delete(Unnamed),
    {ok, UnnamedRestored} = ets:file2tab(UnnamedPath),
    io:format("unnamed_restore|~0p~n",
              [{is_reference(UnnamedRestored), is_integer(UnnamedRestored),
                ets:lookup(UnnamedRestored, unnamed_key),
                ets:info(UnnamedRestored, name)}]),
    true = ets:delete(UnnamedRestored),
    ok = file:delete(UnnamedPath),

    OptionTable = ets:new(ets_persistence_options, [set, public]),
    OptionPath = filename:join(Dir, "options.ets"),
    option_case("option_bare_sync", OptionTable, OptionPath, [sync]),
    option_case("option_sync_value", OptionTable, OptionPath, [{sync, bad_sync}]),
    option_case("option_extended_value", OptionTable, OptionPath,
                [{extended_info, [bogus]}]),
    option_case("option_mixed", OptionTable, OptionPath,
                [{sync, true}, bogus, {extended_info, [md5sum]}]),
    option_case("option_duplicate_extended", OptionTable, OptionPath,
                [{extended_info, [object_count]}, {extended_info, [md5sum]}]),
    option_case("option_extended_improper", OptionTable, OptionPath,
                [{extended_info, [object_count | bad_tail]}]),
    option_case("option_outer_improper", OptionTable, OptionPath,
                [{sync, true} | bad_tail]),
    option_case("option_non_list", OptionTable, OptionPath, bad_options),
    true = ets:delete(OptionTable),

    MissingPath = filename:join(Dir, "missing.ets"),
    table_case("missing_atom", ets_persistence_missing, MissingPath),
    table_case("invalid_tuple", {bad, id}, MissingPath),
    table_case("invalid_integer", 123, MissingPath),
    table_case("ordinary_reference", make_ref(), MissingPath),
    Stale = ets:new(ets_persistence_stale, [set]),
    true = ets:delete(Stale),
    table_case("stale_ets_tid", Stale, MissingPath),
    halt(0).
"#;

#[test]
fn ets_persistence_handles_and_validation_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let directory = tempdir("ets-persistence-parity");
    let directory_arg = directory.to_string_lossy().into_owned();
    let script = support::executable_tempfile("ets-persistence-parity", ".escript", PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[&directory_arg]);
    let dream_out = run_dream_escript(&otp_root, &script, &[&directory_arg]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    assert_eq!(
        otp,
        vec![
            "named_restore|{ets_persistence_named,true,true,[{named_key,named_value}]}",
            "unnamed_restore|{true,false,[{unnamed_key,unnamed_value}],ets_persistence_unnamed}",
            "option_bare_sync|{value,{error,{unknown_option,sync}}}|true",
            "option_sync_value|{value,{error,{unknown_option,{sync,bad_sync}}}}|true",
            "option_extended_value|{value,{error,{unknown_option,[{extended_info,[bogus]}]}}}|true",
            "option_mixed|{value,{error,{unknown_option,bogus}}}|true",
            "option_duplicate_extended|{value,{error,{unknown_option,{extended_info,[md5sum]}}}}|true",
            "option_extended_improper|{value,{error,{malformed_option,bad_tail}}}|true",
            "option_outer_improper|{value,{error,{malformed_option,bad_tail}}}|true",
            "option_non_list|{error,function_clause}|true",
            "missing_atom|{value,{error,badtab}}|true",
            "invalid_tuple|{error,badarg}|true",
            "invalid_integer|{error,badarg}|true",
            "ordinary_reference|{error,badarg}|true",
            "stale_ets_tid|{value,{error,badtab}}|true",
        ],
        "sanity: pinned OTP ETS persistence baseline changed:\n{otp:#?}\nfull output:\n{otp_out}",
    );
    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM public ETS persistence behavior diverged from pinned OTP",
    );
}
