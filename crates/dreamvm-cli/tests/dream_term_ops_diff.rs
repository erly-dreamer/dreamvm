//! Differential test for the pure `erlang` term operations the BIF gap sweep
//! found missing on DREAM: `append_element/2`, `insert_element/3`,
//! `delete_element/2`, `append/2`, `subtract/2` and `list_to_ref/1`.
//!
//! Every probe runs through the `dreamvm` binary and OTP's own `escript`; the
//! assertion is that DREAM's stdout equals OTP's, line for line, including the
//! exception class and reason of each error case.
//!
//! Skips when the mise-pinned OTP is not installed.

mod support;

use std::path::Path;
use std::process::{Command, Stdio};
use support::{TempFile, executable_tempfile};

/// `Tag=Outcome` per probe, where `Outcome` is `{ok, Value}` or `{Class, Reason}`.
const PROBE_BODY: &str = r##"
    Pr = fun(K, V) -> io:format("~s=~w~n", [K, V]) end,
    Try = fun(F) -> try {ok, F()} catch C:E -> {C, E} end end,
    Big = lists:seq(1, 5000),
    %% append_element/2
    Pr("append_empty", Try(fun() -> erlang:append_element({}, x) end)),
    Pr("append_some", Try(fun() -> erlang:append_element({a, b}, {c}) end)),
    Pr("append_not_tuple", Try(fun() -> erlang:append_element([a], x) end)),
    %% insert_element/3
    Pr("insert_front", Try(fun() -> erlang:insert_element(1, {a, b}, x) end)),
    Pr("insert_middle", Try(fun() -> erlang:insert_element(2, {a, b}, x) end)),
    Pr("insert_end", Try(fun() -> erlang:insert_element(3, {a, b}, x) end)),
    Pr("insert_empty", Try(fun() -> erlang:insert_element(1, {}, x) end)),
    Pr("insert_zero", Try(fun() -> erlang:insert_element(0, {a}, x) end)),
    Pr("insert_past_end", Try(fun() -> erlang:insert_element(3, {a}, x) end)),
    Pr("insert_negative", Try(fun() -> erlang:insert_element(-1, {a}, x) end)),
    Pr("insert_not_integer", Try(fun() -> erlang:insert_element(a, {a}, x) end)),
    Pr("insert_bignum", Try(fun() -> erlang:insert_element(1 bsl 80, {a}, x) end)),
    Pr("insert_not_tuple", Try(fun() -> erlang:insert_element(1, [a], x) end)),
    %% delete_element/2
    Pr("delete_first", Try(fun() -> erlang:delete_element(1, {a, b, c}) end)),
    Pr("delete_middle", Try(fun() -> erlang:delete_element(2, {a, b, c}) end)),
    Pr("delete_last", Try(fun() -> erlang:delete_element(3, {a, b, c}) end)),
    Pr("delete_only", Try(fun() -> erlang:delete_element(1, {a}) end)),
    Pr("delete_from_empty", Try(fun() -> erlang:delete_element(1, {}) end)),
    Pr("delete_zero", Try(fun() -> erlang:delete_element(0, {a}) end)),
    Pr("delete_past_end", Try(fun() -> erlang:delete_element(2, {a}) end)),
    Pr("delete_not_integer", Try(fun() -> erlang:delete_element(1.0, {a}) end)),
    Pr("delete_not_tuple", Try(fun() -> erlang:delete_element(1, a) end)),
    %% append/2 (the function behind ++)
    Pr("append_lists", Try(fun() -> erlang:append([1, 2], [3]) end)),
    Pr("append_empty_front", Try(fun() -> erlang:append([], [3]) end)),
    Pr("append_empty_back", Try(fun() -> erlang:append([1], []) end)),
    Pr("append_improper_tail", Try(fun() -> erlang:append([1], 2) end)),
    Pr("append_improper_front", Try(fun() -> erlang:append([1 | 2], [3]) end)),
    Pr("append_not_list", Try(fun() -> erlang:append(a, [3]) end)),
    Pr("append_big", Try(fun() -> length(erlang:append(Big, Big)) end)),
    %% subtract/2 (the function behind --)
    Pr("subtract_first_match", Try(fun() -> erlang:subtract([1, 2, 1, 3], [1]) end)),
    Pr("subtract_each_once", Try(fun() -> erlang:subtract([1, 1, 1], [1, 1]) end)),
    Pr("subtract_unmatched", Try(fun() -> erlang:subtract([1, 2], [3]) end)),
    Pr("subtract_exact", Try(fun() -> erlang:subtract([1, 1.0, 2], [1.0]) end)),
    Pr("subtract_nested", Try(fun() -> erlang:subtract([{a, [1]}, {a, [2]}], [{a, [2]}]) end)),
    Pr("subtract_empty_left", Try(fun() -> erlang:subtract([], [1]) end)),
    Pr("subtract_empty_right", Try(fun() -> erlang:subtract([1], []) end)),
    Pr("subtract_improper_left", Try(fun() -> erlang:subtract([1 | 2], [1]) end)),
    Pr("subtract_improper_right", Try(fun() -> erlang:subtract([1], [1 | 2]) end)),
    Pr("subtract_not_list", Try(fun() -> erlang:subtract(a, [1]) end)),
    Pr("subtract_big", Try(fun() -> erlang:subtract(Big, lists:reverse(Big)) end)),
    Pr("subtract_big_dups",
       Try(fun() -> length(erlang:subtract(Big ++ Big, Big)) end)),
    %% list_to_ref/1: a printed reference round-trips; malformed text is badarg.
    Pr("list_to_ref_round_trip",
       Try(fun() -> R = make_ref(), R =:= erlang:list_to_ref(erlang:ref_to_list(R)) end)),
    %% Every kind of local reference reads back to itself, aliases included.
    Pr("list_to_ref_round_trip_kinds",
       Try(fun() ->
               Kinds = [make_ref(), alias(), alias([reply]),
                        monitor(process, self()),
                        erlang:start_timer(60000, self(), tick)],
               [R =:= erlang:list_to_ref(erlang:ref_to_list(R)) || R <- Kinds]
           end)),
    Pr("list_to_ref_is_ref",
       Try(fun() -> is_reference(erlang:list_to_ref("#Ref<0.1.2.3>")) end)),
    Pr("list_to_ref_prints_back",
       Try(fun() -> erlang:ref_to_list(erlang:list_to_ref("#Ref<0.1.2.3>")) end)),
    Pr("list_to_ref_garbage", Try(fun() -> erlang:list_to_ref("hello") end)),
    Pr("list_to_ref_empty", Try(fun() -> erlang:list_to_ref("") end)),
    Pr("list_to_ref_one_number", Try(fun() -> erlang:list_to_ref("#Ref<0>") end)),
    Pr("list_to_ref_no_close", Try(fun() -> erlang:list_to_ref("#Ref<0.1.2.3") end)),
    Pr("list_to_ref_trailing", Try(fun() -> erlang:list_to_ref("#Ref<0.1.2.3>x") end)),
    Pr("list_to_ref_not_list", Try(fun() -> erlang:list_to_ref(a) end)),
    Pr("list_to_ref_binary", Try(fun() -> erlang:list_to_ref(<<"#Ref<0.1.2.3>">>) end)),
    Pr("list_to_ref_improper", Try(fun() -> erlang:list_to_ref([$# | a]) end)),
    halt(0).
"##;

fn write_probe_escript() -> TempFile {
    let src = format!("#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->{PROBE_BODY}\n");
    executable_tempfile("term-ops", ".escript", src)
}

/// The `key=value` probe lines a runtime printed for `script`.
fn probe_lines(command: &mut Command) -> String {
    let out = command
        .stdin(Stdio::null())
        .output()
        .expect("spawn probe runtime");
    support::tagged_lines(&String::from_utf8_lossy(&out.stdout), '=')
        .into_iter()
        .map(|line| line + "\n")
        .collect()
}

fn run_otp(otp_root: &Path, script: &Path) -> String {
    probe_lines(Command::new(support::tool_bin(otp_root, "escript")).arg(script))
}

fn run_dream(otp_root: &Path, script: &Path) -> String {
    probe_lines(
        Command::new(support::dream_bin())
            .arg("escript")
            .arg(script)
            .env("DREAM_OTP_ROOT", otp_root)
            .env("RUST_LOG", "off"),
    )
}

#[test]
fn term_operations_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_term_ops_diff requires mise OTP 29.0.5");
        return;
    };
    let script = write_probe_escript();

    let otp = run_otp(&otp_root, &script);
    // Sanity: the oracle ran the whole battery and exercised both outcomes.
    assert!(
        otp.contains("insert_middle={ok,{a,x,b}}\n")
            && otp.contains("delete_first={ok,{b,c}}\n")
            && otp.contains("subtract_first_match={ok,[2,1,3]}\n")
            && otp.contains("append_not_tuple={error,badarg}\n"),
        "OTP sanity: the probe battery did not run; got:\n{otp}"
    );

    let dream = run_dream(&otp_root, &script);
    assert_eq!(
        dream, otp,
        "DREAM term operations diverged from OTP-29.\n--- DREAM ---\n{dream}\n--- OTP ---\n{otp}"
    );
}
