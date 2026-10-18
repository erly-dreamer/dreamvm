//! Differential: EEP-54 `error_info` for `erlang`, `unicode`, `os`, `re`,
//! `atomics`, `counters` and `persistent_term`, DREAM vs the pinned OTP 29.
//!
//! ## How this set was chosen
//!
//! By ENUMERATION, not by sampling. Eighteen upstream suites define an
//! `error_info/1` case; eleven of them drive it through `error_info_lib`, and
//! the rest carry a private copy of the same helper. Replacing that helper with
//! one that PRINTS each `{Module, Function, Args}` triple's rendered exception
//! instead of asserting on it turns every one of those suites into a probe that
//! runs unchanged on both engines. Across the thirteen suites that run without
//! a live peer node that is 828 calls, and it is the only way to tell a fixed
//! function from a fixed *shape*.
//!
//! Two shapes accounted for every divergence closed here, and both are about
//! the MAP rather than the class or reason -- DREAM raised `badarg` with the
//! right reason throughout:
//!
//! 1. **The `error_info` marker was missing** on functions OTP implements in
//!    ERLANG. `save_stacktrace` stamps `#{module => FormatModule}` onto
//!    `bif.tab` entries; OTP's own stdlib and kernel sources produce the same
//!    shape by hand via `badarg_with_info/1` and `error_with_info/2`. DREAM
//!    implements those functions natively, so nothing supplied the marker and
//!    every `*** argument N: ...` line disappeared. `unicode:characters_to_*`'s
//!    `/1` and `/3` shells, `os:cmd/1,2`, `os:getenv/2`, `os:perf_counter/1`,
//!    `re:replace/3,4`, `re:split/2,3`, `atomics:new/2`, `atomics:sub/3`,
//!    `atomics:sub_get/3` and all six exported `counters` functions were in
//!    that set. `persistent_term` was the same hole reached differently: its
//!    BIFs are served by a dedicated intercept that returned the exception
//!    without passing the stamping site at all.
//!
//! 2. **The `cause` key was missing.** `erl_kernel_errors:format_os_error/3`
//!    and `erl_stdlib_errors:format_re_error/3` branch on `cause => badopt`,
//!    and the branches are not additive: `os:cmd/2` explains argument 2 under
//!    it and argument 1 without it, `os:set_signal/2` argument 2 under it and
//!    argument 1 without it. A missing cause does not lose a line, it blames
//!    the wrong argument.
//!
//! Enumeration also found what a message-shaped reading would have missed:
//! `os:getenv/1`, `os:putenv/2` and `os:unsetenv/1` ACCEPTED binaries, `=` in a
//! name, and NUL bytes, where OTP raises; and `re:run/3` silently ignored an
//! unrecognised option list, answering a match where OTP raises. Those are
//! behaviour bugs that happened to surface through an `error_info` case.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

/// The probe. Every line prints one verdict; nothing else is compared.
///
/// The triples are the upstream suites' own, minus the calls whose divergence
/// is not an `error_info` one (the regex engine's compile-diagnostic wording,
/// `re:import/1` over a corrupted export, and `os:cmd/1` under the suite's
/// file-descriptor-exhaustion wrapper, which needs a peer node).
const PROBE_SRC: &str = r##"-module(dream_error_info_probe).
-export([main/0]).

%% unicode_SUITE:error_info/1.
unicode_cases() ->
    [{characters_to_binary, [abc]},
     {characters_to_binary, [abc, utf8]},
     {characters_to_binary, [abc, bad_encoding]},
     {characters_to_binary, [abc, pqr, xyz]},
     {characters_to_binary, [abc, latin1, utf8]},
     {characters_to_binary, [<<1:1>>, utf8, latin1]},
     {characters_to_list, [abc]},
     {characters_to_list, [<<1:1>>]},
     {characters_to_list, [<<"abc">>, xyz]},
     {characters_to_list, [<<"abc",1:1>>, utf8]}].

%% os_SUITE:error_info/1, minus the file-descriptor-exhaustion entries.
os_cases() ->
    [{cmd, [{no, string}]},
     {cmd, [["echo 1", 0, 0, 0, 1]]},
     {cmd, [{no, string}, #{}]},
     {cmd, [{no, string}, no_map]},
     {cmd, [<<"echo hello">>, no_map]},
     {getenv, [{no, string}]},
     {getenv, ["abc="]},
     {getenv, [[97,98,99,0,120,121,122]]},
     {getenv, [<<"PATH">>]},
     {getenv, [a, default]},
     {perf_counter, [bad_time_unit]},
     {putenv, [<<"bad_key">>, <<"bad_value">>]},
     {putenv, ["key", <<"bad_value">>]},
     {putenv, [<<"bad_key">>, "value"]},
     {putenv, ["k=1", "value"]},
     {putenv, ["key", [0]]},
     {set_signal, [bad_signal, bad_handling]},
     {set_signal, [{bad, signal}, bad_handling]},
     {set_signal, [{bad, signal}, ignore]},
     {set_signal, [bad_signal, ignore]},
     {set_signal, [sigint, ignore]},
     {system_time, [bad_time_unit]},
     {unsetenv, [{bad, key}]},
     {unsetenv, [<<"bad_key">>]}] ++
    case os:type() of
        {unix, linux} -> [{set_signal, [siginfo, ignore]}];
        _ -> []
    end.

%% re_SUITE:error_info/1, minus the compile-diagnostic and `import/1` entries.
re_cases() ->
    [{compile, [not_iodata]},
     {compile, [not_iodata, not_list]},
     {compile, [<<".*">>, [a|b]]},
     {compile, [<<".*">>, [bad_option]]},
     {compile, [{a,b}, [bad_option]]},
     {inspect, [{re_pattern,0,0,0,<<"xyz">>}, namelist]},
     {replace, [{a,b}, {x,y}, {z,z}]},
     {replace, [{a,b}, {re_pattern,0,0,0,<<"xyz">>}, {z,z}]},
     {replace, [{a,b}, {x,y}, {z,z}, [a|b]]},
     {replace, [{a,b}, {re_pattern,0,0,0,<<"xyz">>}, [bad_option]]},
     {replace, [[], [], {z,z}, not_a_list]},
     {replace, ["abc", ".*", "x", [bad_option]]},
     {run, [{a,b}, {x,y}]},
     {run, [{a,b}, ".*", [a|b]]},
     {run, [{a,b}, ".*", bad_options]},
     {run, ["abc", {x,y}, [bad_option]]},
     {run, ["abc", {re_pattern,0,0,0,<<"xyz">>}, 9999]},
     {run, ["abc", ".*", [bad_option]]},
     {run, ["abc", ".*", 9999]},
     {split, ["abc", {re_pattern,0,0,0,<<"xyz">>}]},
     {split, [{a,b}, ".*"]},
     {split, ["abc", {re_pattern,0,0,0,<<"xyz">>}, [a|b]]},
     {split, [{a,b}, ".*", [bad_option]]},
     {split, ["abc", ".*", [bad_option]]}].

%% atomics_SUITE / counters_SUITE:error_info/1, minus the `new/2` option and
%% system-limit entries.
atomics_cases(Ref) ->
    [{add, [Ref, bad_index, bad_value]},
     {add, [Ref, 0, 99]},
     {add, [Ref, 11, 99]},
     {add_get, [Ref, bad_index, bad_value]},
     {add_get, [Ref, 0, 99]},
     {compare_exchange, [Ref, bad_index, 50, 99]},
     {exchange, [Ref, bad_index, 50]},
     {get, [Ref, 0]},
     {get, [Ref, bad_index]},
     {info, [abc]},
     {new, [0, []]},
     {new, [11, bad_option_list]},
     {new, [11, [bad_option]]},
     {new, [1 bsl 64, []]},
     {put, [Ref, 0, 42]},
     {put, [Ref, 0, abc]},
     {sub, [Ref, 0, 99]},
     {sub, [Ref, 11, 99]},
     {sub_get, [Ref, 0, 99]}].

counters_cases(Ref) ->
    [{add, [bad_ref, 1, 99]},
     {add, [Ref, bad_index, bad_value]},
     {add, [Ref, 0, 99]},
     {add, [Ref, 11, 99]},
     {get, [Ref, 0]},
     {get, [Ref, bad_index]},
     {info, [abc]},
     {new, [0, []]},
     {put, [Ref, 0, 42]},
     {sub, [Ref, 0, 99]}].

persistent_term_cases() ->
    [{get, [{?MODULE, certainly_not_existing}]},
     {get, [{?MODULE, certainly_not_existing}, default]},
     {erase, [{?MODULE, certainly_not_existing}]}].

%% `exception_SUITE:error_info/1` distinguishes an invalid discriminator from
%% invalid remaining arguments through the BIF's `badopt` cause. Ordinary
%% value validation keeps its argument-specific branch. The time_offset flag
%% is recognized only with finalize, so other values select badopt too.
erlang_cases() ->
    [{decode_packet, [xyz, not_binary, not_list]},
     {decode_packet, [xyz, <<>>, []]},
     {decode_packet, [xyz, not_binary, [bad_option]]},
     {decode_packet, [-1, <<>>, []]},
     {decode_packet, [3, <<>>, []]},
     {decode_packet, [<<>>, <<>>, []]},
     {decode_packet, [raw, not_binary, []]},
     {decode_packet, [raw, <<0:1>>, []]},
     {decode_packet, [raw, <<>>, not_list]},
     {decode_packet, [asn1, <<"abc">>, [bad_option]]},
     {decode_packet, [raw, <<>>, [{packet_size, -1}]]},
     {decode_packet, [raw, <<"body">>, []]},
     {decode_packet, [line, <<"hello\nrest">>, []]},
     {system_flag, [bad_flag, some_value]},
     {system_flag, [{bad, flag}, whatever]},
     {system_flag, [42, whatever]},
     {system_flag, [time_offset, invalid]},
     {system_flag, [time_offset, 42]},
     {system_flag, [backtrace_depth, bad_depth]},
     {system_flag, [min_heap_size, bad_size]},
     {system_flag, [trace_control_word, -1]},
     {system_flag, [error_logger, false]}].

%% The rendered exception: what a user sees, and what the error_info map's
%% marker and cause unlock.
render(M, F, Args) ->
    R = try apply(M, F, Args) of
            V -> io_lib:format("ok ~P", [V, 4])
        catch error:Reason:Stk ->
            erl_error:format_exception(error, Reason, prune(M, Stk), #{})
        end,
    Flat = unicode:characters_to_binary(R),
    %% `~p` inside `called as ...` wraps at a width that shifts with the printed
    %% length of an opaque identity, so unwrap after a comma before joining.
    One = re:replace(re:replace(Flat, ",\\s*\n\\s*", ",", [global, unicode, {return, binary}]),
                     "\\s*\n\\s*", " | ", [global, unicode, {return, binary}]),
    io:format("~p:~p/~p => ~ts~n", [M, F, length(Args), scrub(One)]).

%% Keep the faulting frame only: everything under it is this probe's own.
prune(M, [{M,_,_,_} = Top|_]) -> [Top];
prune(_, Stk) -> Stk.

%% An opaque identity prints differently on every run of ONE engine, so it
%% cannot take part in a cross-engine diff. Nothing else is normalised.
scrub(Bin) ->
    re:replace(Bin, "#Ref<[0-9.]+>", "#Ref", [global, unicode, {return, binary}]).

main() ->
    [render(erlang, F, A) || {F, A} <- erlang_cases()],
    [render(unicode, F, A) || {F, A} <- unicode_cases()],
    [render(os, F, A) || {F, A} <- os_cases()],
    [render(re, F, A) || {F, A} <- re_cases()],
    Atomics = atomics:new(10, []),
    [render(atomics, F, A) || {F, A} <- atomics_cases(Atomics)],
    Counters = counters:new(10, [write_concurrency]),
    [render(counters, F, A) || {F, A} <- counters_cases(Counters)],
    [render(persistent_term, F, A) || {F, A} <- persistent_term_cases()],
    io:format("done~n"),
    halt(0).
"##;

fn run(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path) -> String {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    let out = command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", "dream_error_info_probe:main()."])
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off")
        .output()
        .expect("run probe");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn dream_bif_error_info_maps_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("error-info-enumeration");
    let erlc = otp_root.join("bin").join("erlc");
    support::erlc(&erlc, &dir, &[("dream_error_info_probe", PROBE_SRC)]);

    let oracle = run(otp_root.join("bin").join("erl"), false, &otp_root, &dir);
    let oracle_verdicts = support::verdicts(&oracle, "=>");

    // State the oracle's own claim explicitly, so a future OTP that stopped
    // attaching a marker or a cause fails here rather than quietly turning the
    // comparison into a tautology. One line per shape the fix restored.
    for expected in [
        // Shape 1: the Erlang-implemented wrappers' marker.
        "*** argument 1: not valid character data (an iodata term)",
        "*** argument 1: not a list of characters",
        "*** argument 3: not a valid replacement",
        "*** argument 1: invalid atomics reference",
        "*** argument 1: atomics array size reached a system limit",
        "*** argument 1: no persistent term stored with this key",
        // Shape 2: the `badopt` cause selecting the other formatter branch.
        "*** argument 2: not a map",
        "*** argument 2: invalid signal handling option",
        "*** argument 2: invalid options",
        "*** argument 3: invalid options",
        "*** argument 4: invalid options",
        "*** argument 1: invalid packet type",
        "*** argument 1: invalid system flag",
        "*** argument 2: invalid value for this system flag",
        // Validation the enumeration found missing outright.
        r#"*** argument 1: "=" characters is not allowed in environment variable names"#,
        "*** argument 1: not a list",
    ] {
        assert!(
            oracle_verdicts.contains(expected),
            "the pinned OTP oracle must report {expected:?}; it said:\n{oracle_verdicts}"
        );
    }

    let dream = run(support::dream_bin(), true, &otp_root, &dir);
    assert_eq!(
        support::verdicts(&dream, "=>"),
        oracle_verdicts,
        "DREAM's BIF `error_info` maps must match OTP.\nDREAM raw output:\n{dream}"
    );
}
