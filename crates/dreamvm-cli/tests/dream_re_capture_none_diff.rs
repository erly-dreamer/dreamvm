//! Differential: `re:run/3` with a capture spec that captures nothing answers
//! the bare atom `match`, DREAM vs the pinned OTP 29.
//!
//! ## What it proves
//!
//! OTP's contract has one sentence and no exceptions: "If the capture options
//! describe that no substring capturing is to be done (`{capture, none}`), the
//! function returns the single atom `match` upon successful matching,
//! otherwise the tuple `{match, ValueList}`. Disabling capturing can be done
//! either by specifying `none` **or an empty list** as `ValueSpec`"
//! (`lib/stdlib/src/re.erl`, the `run/3` docs). The implementation is one
//! clause that sits above every other post-processing clause and is therefore
//! reached by the `global` and non-`global` paths alike:
//!
//! ```erlang
//! postprocess({match,[]},_,_,_,_) -> nomatch;
//! postprocess({match,_},none,_,_,_) -> match;
//! ```
//!
//! DREAM applied it in only one of the two places, and recognised only one of
//! the two ways to ask for it:
//!
//! | call | OTP | DREAM before |
//! | --- | --- | --- |
//! | `[{capture,none}]` | `match` | `match` |
//! | `[global,{capture,none}]` | `match` | `{match,[[],[]]}` |
//! | `[{capture,[]}]` | `match` | `{match,[]}` |
//! | `[global,{capture,[]}]` | `match` | `{match,[[],[]]}` |
//!
//! The `global` arm returned a list of empty capture lists -- one per match --
//! because it built the reply before asking whether anything was being
//! captured, and the empty-list spelling parsed into an empty *named* group
//! set rather than into "no capture" at all.
//!
//! ## What it cost in practice
//!
//! `logger_formatter_SUITE:single_line` asserts
//! `match = re:run(String,"\\[1,2,3,\n",[global,{capture,none}])`, which is a
//! `badmatch` against `{match,[[]]}`. It is the suite's only failing case, and
//! the pattern -- "did this appear at all?" over a whole subject -- is the
//! ordinary reason to ask for `global` with no captures, so the blast radius
//! is any code that tests for presence rather than position.
//!
//! ## Skips when the reference toolchain is unavailable
//!
//! Without OTP on `PATH` or at `DREAM_OTP_ROOT`, the test prints an actionable
//! skip reason and exits cleanly.

mod support;

use support::{
    normalize_escript_module_names, otp_root, run_dream_escript, run_otp_escript, tempdir,
};

/// Every combination of the two "capture nothing" spellings with and without
/// `global`, plus the neighbours that must NOT collapse to `match`.
///
/// The `nomatch` rows matter as much as the `match` ones: OTP's first
/// post-processing clause turns an empty match list into `nomatch` before the
/// `none` clause can see it, so "no captures" must not be allowed to report a
/// successful match where there was none.
const PROBE_SRC: &str = "#!/usr/bin/env escript\n\
    %%! -noshell\n\
    main(_) ->\n\
    \x20   S = <<\"a=>\\nb=>\\n\">>,\n\
    \x20   P = <<\"=>\\n\">>,\n\
    \x20   Miss = <<\"zzz\">>,\n\
    \x20   Cases =\n\
    \x20     [{\"ng_none\",       S,    P,    [{capture,none}]},\n\
    \x20      {\"g_none\",        S,    P,    [global,{capture,none}]},\n\
    \x20      {\"ng_empty\",      S,    P,    [{capture,[]}]},\n\
    \x20      {\"g_empty\",       S,    P,    [global,{capture,[]}]},\n\
    \x20      {\"ng_none_list\",  S,    P,    [{capture,none,list}]},\n\
    \x20      {\"g_none_list\",   S,    P,    [global,{capture,none,list}]},\n\
    \x20      {\"ng_none_bin\",   S,    P,    [{capture,none,binary}]},\n\
    \x20      {\"g_none_bin\",    S,    P,    [global,{capture,none,binary}]},\n\
    \x20      {\"ng_none_miss\",  S,    Miss, [{capture,none}]},\n\
    \x20      {\"g_none_miss\",   S,    Miss, [global,{capture,none}]},\n\
    \x20      {\"g_all\",         S,    P,    [global,{capture,all}]},\n\
    \x20      {\"g_first\",       S,    P,    [global,{capture,first}]},\n\
    \x20      {\"ng_all\",        S,    P,    [{capture,all}]},\n\
    \x20      {\"g_group\",       <<\"cacb\">>, <<\"c(a|b)\">>, [global,{capture,[1]}]}],\n\
    \x20   lists:foreach(\n\
    \x20     fun({Name, Subj, Pat, Opts}) ->\n\
    \x20             io:format(\"~s=~p~n\", [Name, re:run(Subj, Pat, Opts)])\n\
    \x20     end, Cases),\n\
    \x20   halt(0).\n";

#[test]
fn re_run_with_no_captures_answers_the_bare_match_atom_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("re-capture-none");
    let script = dir.join("probe.escript");
    std::fs::write(&script, PROBE_SRC).expect("write probe escript");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);

    let otp_norm = normalize_escript_module_names(&otp);
    let dream_norm = normalize_escript_module_names(&dream);

    // Oracle sanity: if these do not hold, the probe is not measuring the
    // contract the comment quotes and DREAM matching it would mean nothing.
    for expected in [
        "ng_none=match",
        "g_none=match",
        "ng_empty=match",
        "g_empty=match",
        "g_none_miss=nomatch",
        "g_all={match,[[{1,3}],[{5,3}]]}",
    ] {
        assert!(
            otp_norm.contains(expected),
            "OTP oracle drifted: expected a `{expected}` line\nOTP output:\n{otp}"
        );
    }

    assert_eq!(
        dream_norm, otp_norm,
        "DREAM's re:run/3 reply for a capture spec that captures nothing does \
         not match OTP-29.\nDREAM output:\n{dream}\n---\nOTP output:\n{otp}"
    );
}
