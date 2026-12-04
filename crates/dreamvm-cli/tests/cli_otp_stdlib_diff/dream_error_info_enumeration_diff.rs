//! Differential: EEP-54 `error_info` for `erlang`, `unicode`, `os`, `re`,
//! `atomics`, `counters` and `persistent_term`, DREAM vs the pinned OTP 29.
//!
//! ## How this set was chosen
//!
//! By ENUMERATION, not by sampling. Eighteen upstream suites define an
//! `error_info/1` case; eleven of them drive it through `error_info_lib`, and
//! the rest carry a private copy of the same helper. That enumeration -- 828
//! calls across the thirteen suites that run without a live peer node -- is
//! what selected the surface; it is the only way to tell a fixed function from
//! a fixed *shape*.
//!
//! The committed probe is the selected outcome, not those suites re-run: it
//! stages one module (`dream_error_info_probe`, fixture-staged below) whose
//! case lists are derived from the upstream suites (minus entries such as the
//! fd-exhaustion and compile-diagnostic controls) plus explicit controls, and
//! renders each selected `{Module, Function, Args}` triple's exception on both
//! engines.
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

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

fn run(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path) -> String {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    let out = command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", "dream_error_info_probe:main()."])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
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
fn dream_bif_error_info_rendered_diagnostics_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("error-info-enumeration");
    std::fs::write(
        dir.join("dream_error_info_probe.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("dream_error_info_probe"),
    )
    .expect("write committed probe without exposing unrelated fixture modules");

    let oracle = run(otp_root.join("bin").join("erl"), false, &otp_root, &dir);
    let oracle_verdicts = support::verdicts(&oracle, "=>");

    // State the oracle's own claim explicitly, so a future OTP that stopped
    // attaching a marker or a cause fails here rather than quietly turning the
    // comparison into a tautology. Each cause is bound to one call that
    // produces it: the rendered line for that call must carry the cause.
    // Shape 1 is the Erlang-implemented wrappers' marker; shape 2 is the
    // `badopt` cause selecting the other formatter branch; the remainder are
    // validation the enumeration found missing and multi-argument blame.
    for (heading, call, cause) in [
        (
            "unicode:characters_to_binary/1",
            "unicode:characters_to_binary(abc)",
            "*** argument 1: not valid character data (an iodata term)",
        ),
        (
            "os:cmd/1",
            "os:cmd({no,string})",
            "*** argument 1: not a list of characters",
        ),
        (
            "re:replace/3",
            "re:replace({a,b},{x,y},{z,z})",
            "*** argument 3: not a valid replacement",
        ),
        (
            "atomics:info/1",
            "atomics:info(abc)",
            "*** argument 1: invalid atomics reference",
        ),
        (
            "atomics:new/2",
            "atomics:new(18446744073709551616,[])",
            "*** argument 1: atomics array size reached a system limit",
        ),
        (
            "persistent_term:get/1",
            "persistent_term:get(",
            "*** argument 1: no persistent term stored with this key",
        ),
        (
            "os:cmd/2",
            "os:cmd({no,string},no_map)",
            "*** argument 2: not a map",
        ),
        (
            "os:set_signal/2",
            "os:set_signal(bad_signal,bad_handling)",
            "*** argument 2: invalid signal handling option",
        ),
        (
            "re:compile/2",
            "re:compile(not_iodata,not_list)",
            "*** argument 2: invalid options",
        ),
        (
            "re:run/3",
            "re:run({a,b},\".*\",bad_options)",
            "*** argument 3: invalid options",
        ),
        (
            "re:replace/4",
            "re:replace([],[],{z,z},not_a_list)",
            "*** argument 4: invalid options",
        ),
        (
            "erlang:decode_packet/3",
            "erlang:decode_packet(xyz,not_binary,not_list)",
            "*** argument 1: invalid packet type",
        ),
        (
            "erlang:system_flag/2",
            "erlang:system_flag(bad_flag,some_value)",
            "*** argument 1: invalid system flag",
        ),
        (
            "erlang:monitor/2",
            "monitor(moon,whatever)",
            "*** argument 1: invalid monitor type",
        ),
        (
            "erlang:check_process_code/2",
            "check_process_code(#Pid,{no,module})",
            "*** argument 2: not an atom",
        ),
        (
            "erlang:spawn_opt/2",
            "spawn_opt(#Fun<",
            "*** argument 2: invalid spawn option",
        ),
        (
            "erlang:trace_pattern/2",
            "erlang:trace_pattern(a,b)",
            "*** argument 2: invalid match specification",
        ),
        (
            "erlang:trace_info/2",
            "erlang:trace_info(bad_tracee_spec,flags)",
            "*** argument 1: not a valid tracee specification",
        ),
        (
            "erlang:hibernate/3",
            "erlang:hibernate(1,2,a)",
            "in function  erlang:hibernate/3",
        ),
        (
            "erlang:resume_process/1",
            "erlang:resume_process(#Pid)",
            "*** argument 1: process is not suspended or is not alive",
        ),
        (
            "erlang:system_flag/2",
            "erlang:system_flag(backtrace_depth,bad_depth)",
            "*** argument 2: invalid value for this system flag",
        ),
        (
            "os:getenv/1",
            "os:getenv(\"abc=\")",
            r#"*** argument 1: "=" characters is not allowed in environment variable names"#,
        ),
        (
            "erlang:append/2",
            "erlang:append(a,b)",
            "*** argument 1: not a list",
        ),
        (
            "erlang:element/2",
            "element(bad,bad)",
            "*** argument 1: not an integer",
        ),
        (
            "erlang:element/2",
            "element(1,bad)",
            "*** argument 2: not a tuple",
        ),
        (
            "erlang:binary_part/2",
            "binary_part(bad,{0,1})",
            "*** argument 1: not a binary",
        ),
        (
            "erlang:binary_part/2",
            "binary_part(<<\"abc\">>,bad)",
            "*** argument 2: not a valid {Pos,Length} tuple",
        ),
        (
            "erlang:binary_part/3",
            "binary_part(bad,bad,bad)",
            "*** argument 3: not an integer",
        ),
        (
            "erlang:element/2",
            "element(0,{a})",
            "*** argument 1: out of range",
        ),
        (
            "erlang:iolist_to_binary/1",
            "iolist_to_binary(bad)",
            "*** argument 1: not an iodata term",
        ),
        (
            "erlang:list_to_binary/1",
            "list_to_binary(bad)",
            "*** argument 1: not an iolist term",
        ),
        (
            "erlang:list_to_bitstring/1",
            "list_to_bitstring(bad)",
            "*** argument 1: not a bitstring list",
        ),
    ] {
        let head = format!("{heading} =>");
        let called = format!("called as {call}");
        assert!(
            oracle_verdicts.lines().any(|line| line.starts_with(&head)
                && line.contains(&called)
                && line.contains(cause)),
            "the pinned OTP oracle must report {cause:?} for {heading} {call}; it said:\n{oracle_verdicts}"
        );
    }
    // Summary rows and the direct-call headings carry their own identity.
    for expected in [
        "spawn_request_options => {true,low,normal}",
        "suspend_resume_order => {nested,normal}",
        "direct:bif:element/2 =>",
        "direct:gcbif:binary_part/2 =>",
        "direct:callext:insert_element/3 =>",
        "direct:apply2:element/2 =>",
        "direct:apply3:binary_part/2 =>",
    ] {
        assert!(
            oracle_verdicts.lines().any(|line| line.contains(expected)),
            "the pinned OTP oracle must report {expected:?}; it said:\n{oracle_verdicts}"
        );
    }

    let dream = run(support::dream_bin(), true, &otp_root, &dir);
    assert_eq!(
        support::verdicts(&dream, "=>"),
        oracle_verdicts,
        "DREAM's rendered `error_info` diagnostics must match OTP's (each exception \
         rendered through erl_error:format_exception with opaque identities \
         normalised; raw map equality is not compared).\nDREAM raw output:\n{dream}"
    );
}
