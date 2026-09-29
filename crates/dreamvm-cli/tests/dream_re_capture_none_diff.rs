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
const PROBE_SRC: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    S = <<"a=>\nb=>\n">>,
    P = <<"=>\n">>,
    Miss = <<"zzz">>,
    Cases =
      [{"ng_none",       S,    P,    [{capture,none}]},
       {"g_none",        S,    P,    [global,{capture,none}]},
       {"ng_empty",      S,    P,    [{capture,[]}]},
       {"g_empty",       S,    P,    [global,{capture,[]}]},
       {"ng_none_list",  S,    P,    [{capture,none,list}]},
       {"g_none_list",   S,    P,    [global,{capture,none,list}]},
       {"ng_none_bin",   S,    P,    [{capture,none,binary}]},
       {"g_none_bin",    S,    P,    [global,{capture,none,binary}]},
       {"ng_none_miss",  S,    Miss, [{capture,none}]},
       {"g_none_miss",   S,    Miss, [global,{capture,none}]},
       {"g_all",         S,    P,    [global,{capture,all}]},
       {"g_first",       S,    P,    [global,{capture,first}]},
       {"ng_all",        S,    P,    [{capture,all}]},
       {"g_group",       <<"cacb">>, <<"c(a|b)">>, [global,{capture,[1]}]}],
    lists:foreach(
      fun({Name, Subj, Pat, Opts}) ->
              io:format("~s=~p~n", [Name, re:run(Subj, Pat, Opts)])
      end, Cases),
    Bg = fun(F) -> try F() catch error:badarg -> badarg end end,
    Pr = fun(Name, Value) -> io:format("~s=~w~n", [Name, Value]) end,
    {ok, MP} = re:compile(<<"(a)(b)">>),
    Recovered = binary_to_term(term_to_binary(MP)),
    Pr("live_etf", {re:run(<<"ab">>, Recovered),
                    re:inspect(Recovered,namelist),
                    re:replace(<<"ab">>,Recovered,<<"X">>,[{return,binary}]),
                    re:split(<<"ab">>,Recovered,[{return,binary}])}),
    Parent = self(),
    {StalePid, StaleMonitor} = spawn_monitor(fun() ->
        {ok, StaleMP} = re:compile(<<"a">>),
        Parent ! {stale_bytes,term_to_binary(StaleMP)}
    end),
    StaleBytes = receive {stale_bytes,Bytes} -> Bytes end,
    receive {'DOWN',StaleMonitor,process,StalePid,normal} -> ok end,
    Pr("stale_etf", Bg(fun() -> re:run(<<"a">>,binary_to_term(StaleBytes)) end)),
    {LivePid, LiveMonitor} = spawn_monitor(fun() ->
        {ok, LiveMP} = re:compile(<<"a">>), Parent ! {live_pattern,LiveMP}
    end),
    Live = receive {live_pattern,Value} -> Value end,
    receive {'DOWN',LiveMonitor,process,LivePid,normal} -> ok end,
    Pr("transferred", re:run(<<"a">>,Live)),
    Pr("bad_metadata", Bg(fun() -> re:run(<<"ab">>,setelement(2,MP,0.0)) end)),
    Pr("bad_magic", Bg(fun() -> re:run(<<"ab">>,setelement(5,MP,make_ref())) end)),
    Pr("count_zero", re:run(<<"ab">>,setelement(2,MP,0))),
    Pr("count_three", re:run(<<"ab">>,setelement(2,MP,3))),
    {ok, ByteDot} = re:compile(<<".">>),
    {ok, UnicodeDot} = re:compile(<<".">>,[unicode]),
    Pr("byte_utf8", re:run(<<195,169>>,ByteDot)),
    Pr("unicode_chars", re:run([233],UnicodeDot,[{capture,all,list}])),
    ModifiedUnicode = setelement(3,ByteDot,2),
    Pr("modified_unicode", re:run([233],ModifiedUnicode)),
    Pr("modified_unicode_list", re:run(<<195,169>>,ModifiedUnicode,[{capture,all,list}])),
    {ok, CRLF} = re:compile(<<"a">>,[{newline,anycrlf}]),
    Pr("crlf_metadata", element(4,CRLF)),
    Original = [<<"abc">>|<<>>],
    Pr("replace_nomatch_original", re:replace(Original,<<"z">>,<<"X">>) =:= Original),
    Deep = lists:foldl(fun(_,Acc) -> [Acc] end,<<"a">>,lists:seq(1,2048)),
    Pr("deep_iodata", re:run(Deep,Live)),
    {match,[LongCapture]} = re:run(lists:duplicate(5000,$a),<<"a+">>,[{capture,all,list}]),
    Pr("long_list_capture", length(LongCapture)),
    halt(0).
"#;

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
        "live_etf={{match,[{0,2},{0,1},{1,1}]},{namelist,[]},<<88>>,[<<>>,<<97>>,<<98>>,<<>>]}",
        "stale_etf=badarg",
        "transferred={match,[{0,1}]}",
        "bad_metadata=badarg",
        "bad_magic=badarg",
        "count_zero=nomatch",
        "count_three={match,[{0,2},{0,1},{1,1}]}",
        "byte_utf8={match,[{0,1}]}",
        "unicode_chars={match,[[233]]}",
        "modified_unicode={match,[{0,1}]}",
        "modified_unicode_list={match,[{incomplete,[],<<195>>}]}",
        "crlf_metadata=1",
        "replace_nomatch_original=true",
        "deep_iodata={match,[{0,1}]}",
        "long_list_capture=5000",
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
