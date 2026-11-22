//! Differential testing for ETS creation status-flag derivation, concurrency retention across setopts, and error_info cause parity.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

error_info(Fun) ->
    try Fun() of
        Value -> {value, Value}
    catch
        error:badarg:Stack ->
            case Stack of
                [{M, F, Args, Info} | _] ->
                    Arity = if is_list(Args) -> length(Args); is_integer(Args) -> Args end,
                    ErrorInfo = case proplists:get_value(error_info, Info) of
                        undefined -> none;
                        Map -> lists:sort(maps:to_list(Map))
                    end,
                    Formatted = erl_stdlib_errors:format_error(badarg, Stack),
                    {M, F, Arity, ErrorInfo, Formatted};
                _ ->
                    {error, badarg}
            end
    end.

test_f0001() ->
    Cases = [
        {os, [ordered_set]},
        {wc_auto, [{write_concurrency, auto}]},
        {wc_true, [{write_concurrency, true}]},
        {wc_locks, [{write_concurrency, {debug_hash_fixed_number_of_locks, 64}}]},
        {os_wc_true, [ordered_set, {write_concurrency, true}]},
        {wc_true_os, [{write_concurrency, true}, ordered_set]},
        {os_dc_false, [ordered_set, {decentralized_counters, false}]},
        {dc_only, [{decentralized_counters, true}]},
        {priv_wc_dc, [private, {write_concurrency, true}, {decentralized_counters, true}]},
        {priv_rc, [private, {read_concurrency, true}]},
        {plain, []}
    ],
    lists:foreach(fun({Tag, Opts}) ->
        T = ets:new(Tag, Opts),
        DC = ets:info(T, decentralized_counters),
        RC = ets:info(T, read_concurrency),
        io:format("f0001_~0p|~0p|~0p~n", [Tag, DC, RC]),
        ets:delete(T)
    end, Cases).

test_f0002() ->
    T = ets:new(pub_setopts, [public, {write_concurrency, true}, {read_concurrency, true}]),
    WcBefore = ets:info(T, write_concurrency),
    RcBefore = ets:info(T, read_concurrency),
    true = ets:setopts(T, {protection, private}),
    WcAfter = ets:info(T, write_concurrency),
    RcAfter = ets:info(T, read_concurrency),
    ProtAfter = ets:info(T, protection),
    io:format("f0002_pub_to_priv|~0p|~0p|~0p|~0p|~0p~n", [WcBefore, RcBefore, WcAfter, RcAfter, ProtAfter]),
    ets:delete(T),

    T2 = ets:new(priv_setopts, [private, {write_concurrency, true}, {read_concurrency, true}]),
    PrivWcBefore = ets:info(T2, write_concurrency),
    PrivRcBefore = ets:info(T2, read_concurrency),
    true = ets:setopts(T2, {protection, public}),
    PrivWcAfter = ets:info(T2, write_concurrency),
    PrivRcAfter = ets:info(T2, read_concurrency),
    PrivProtAfter = ets:info(T2, protection),
    io:format("f0002_priv_to_pub|~0p|~0p|~0p|~0p|~0p~n", [PrivWcBefore, PrivRcBefore, PrivWcAfter, PrivRcAfter, PrivProtAfter]),
    ets:delete(T2).

test_f0003() ->
    Parent = self(),
    PubTab = ets:new(pub_tab, [public, set]),
    PrivTab = ets:new(priv_tab, [private, set]),
    BagTab = ets:new(bag_tab, [public, bag]),
    true = ets:insert(PubTab, [{k1, val1, 10}, {k2, val2, 20}]),
    true = ets:insert(BagTab, [{k1, val1}, {k1, val2}]),

    io:format("f0003_missing_tab|~0p~n", [error_info(fun() -> ets:lookup(missing_tab, k1) end)]),
    io:format("f0003_bad_type_ref|~0p~n", [error_info(fun() -> ets:lookup(make_ref(), k1) end)]),
    io:format("f0003_bad_type_int|~0p~n", [error_info(fun() -> ets:lookup(12345, k1) end)]),

    _AccessRefusal = spawn_link(fun() ->
        Parent ! {access_res, error_info(fun() -> ets:lookup(PrivTab, k1) end)}
    end),
    receive {access_res, Res} -> io:format("f0003_access_refusal|~0p~n", [Res]) end,

    io:format("f0003_info1_badtype|~0p~n", [error_info(fun() -> ets:info(12345) end)]),
    io:format("f0003_info2_badtype|~0p~n", [error_info(fun() -> ets:info(12345, size) end)]),
    io:format("f0003_info2_baditem|~0p~n", [error_info(fun() -> ets:info(PubTab, nonexistent_info_item) end)]),

    _Named = ets:new(already_named, [named_table]),
    io:format("f0003_new_already_exists|~0p~n", [error_info(fun() -> ets:new(already_named, [named_table]) end)]),

    io:format("f0003_give_away_self|~0p~n", [error_info(fun() -> ets:give_away(PubTab, self(), gift) end)]),

    LiveOther = spawn_link(fun() -> receive done -> ok end end),
    spawn_link(fun() ->
        Parent ! {give_away_not_owner, error_info(fun() -> ets:give_away(PubTab, LiveOther, gift) end)}
    end),
    receive {give_away_not_owner, GA1} -> io:format("f0003_give_away_not_owner|~0p~n", [GA1]) end,

    spawn_link(fun() ->
        Parent ! {give_away_priv_access, error_info(fun() -> ets:give_away(PrivTab, LiveOther, gift) end)}
    end),
    receive {give_away_priv_access, GA2} -> io:format("f0003_give_away_priv_access|~0p~n", [GA2]) end,
    LiveOther ! done,

    io:format("f0003_uc_bag|~0p~n", [error_info(fun() -> ets:update_counter(BagTab, k1, 1) end)]),
    io:format("f0003_uc_keypos|~0p~n", [error_info(fun() -> ets:update_counter(PubTab, k1, {1, 1}) end)]),
    io:format("f0003_uc_position|~0p~n", [error_info(fun() -> ets:update_counter(PubTab, k1, {99, 1}) end)]),
    io:format("f0003_uc_keypos_then_badop|~0p~n", [error_info(fun() -> ets:update_counter(PubTab, k1, [{1, 1}, bad_op]) end)]),
    io:format("f0003_uc_pos_then_badop|~0p~n", [error_info(fun() -> ets:update_counter(PubTab, k1, [{99, 1}, bad_op]) end)]),
    io:format("f0003_uc_default|~0p~n", [error_info(fun() -> ets:update_counter(PubTab, missing_k, 1, bad_default) end)]),
    io:format("f0003_uc_badkey|~0p~n", [error_info(fun() -> ets:update_counter(PubTab, missing_k, 1) end)]),

    io:format("f0003_ue_bag|~0p~n", [error_info(fun() -> ets:update_element(BagTab, k1, {2, val}) end)]),
    io:format("f0003_ue_keypos|~0p~n", [error_info(fun() -> ets:update_element(PubTab, k1, {1, val}) end)]),
    io:format("f0003_ue_position|~0p~n", [error_info(fun() -> ets:update_element(PubTab, k1, {99, val}) end)]),
    io:format("f0003_ue_default|~0p~n", [error_info(fun() -> ets:update_element(PubTab, missing_k, {2, val}, bad_default) end)]),

    io:format("f0003_lookup_elem_badkey|~0p~n", [error_info(fun() -> ets:lookup_element(PubTab, missing_k, 2) end)]),

    io:format("f0003_sr_bag|~0p~n", [error_info(fun() -> ets:select_replace(BagTab, [{'_', [], [{const, true}]}]) end)]),

    io:format("f0003_select_bad_cont|~0p~n", [error_info(fun() -> ets:select(bad_continuation) end)]),
    io:format("f0003_select_missing_tab_cont|~0p~n", [error_info(fun() -> ets:select({fake_table, 0, 0, make_ref(), [], 0}) end)]),

    ets:delete(PubTab),
    ets:delete(PrivTab),
    ets:delete(BagTab).

main(_) ->
    test_f0001(),
    test_f0002(),
    test_f0003(),
    halt(0).
"#;

#[test]
fn ets_parity_diff_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("ets-parity-diff", ".escript", PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM ETS parity diverged from pinned OTP",
    );
}
