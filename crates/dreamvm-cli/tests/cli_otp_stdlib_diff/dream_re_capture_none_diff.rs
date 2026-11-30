//! Differential: selected regex capabilities, retained output, and OTP wrappers.
//! `re:run/3` with a capture spec that captures nothing answers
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
//! Without OTP on `PATH` or at `DREAMVM_OTP_ROOT`, the test prints an actionable
//! skip reason and exits cleanly.

#[allow(unused_imports)]
use crate::support;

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
    Pr("partial_subject", Bg(fun() -> re:run(<<1:1>>, ByteDot) end)),
    <<_:1,UnalignedSubject:2/binary,_:1>> = <<0:1,97,98,0:1>>,
    Pr("unaligned_subject", re:run(UnalignedSubject, <<"b">>)),
    LongSubject = <<(binary:copy(<<"a">>,65536))/binary,$b>>,
    <<_:1,LongUnaligned:65537/binary,_:1>> = <<0:1,LongSubject/binary,0:1>>,
    Pr("unaligned_windows", re:run(LongUnaligned, <<"b">>)),
    Pr("unicode_chars", re:run([233],UnicodeDot,[{capture,all,list}])),
    ModifiedUnicode = setelement(3,ByteDot,2),
    {ok, OptionalGroup} = re:compile(<<"(a)?b">>),
    Pr("count_cast", {re:run(<<"a">>,setelement(2,ByteDot,-1)),
                      re:run(<<"ab">>,setelement(2,MP,-2)),
                      re:run(<<"ab">>,setelement(2,MP,4294967295)),
                      re:run(<<"b">>,setelement(2,OptionalGroup,0))}),
    Pr("internal_boolean", Bg(fun() -> re:internal_run(<<"a">>,ByteDot,[],invalid) end)),
    Pr("internal_unknown_option", Bg(fun() -> re:internal_run(<<"a">>,ByteDot,[unknown],true) end)),
    Pr("internal_valid", {re:internal_run(<<"a">>,ByteDot,[],true),re:internal_run(<<"a">>,ByteDot,[],false)}),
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
    %% Unique runtime cases from the retired synchronous regex BIF fixtures.
    Pr("trailing_unset", re:run(<<"a">>,<<"(a)(b)?">>,[{capture,all,index}])),
    Pr("named_unset", re:run(<<"a">>,<<"(?<a>a)(?<b>b)?">>,[{capture,[b,a],index}])),
    Pr("all_but_first", re:run(<<"abc">>,<<"(a)(b)(c)">>,[{capture,all_but_first,index}])),
    Pr("offset", re:run(<<"abcabc">>,<<"abc">>,[{offset,1}])),
    Pr("offset_negative", Bg(fun() -> re:run(<<"abc">>,<<"b">>,[{offset,-1}]) end)),
    Pr("offset_past_end", Bg(fun() -> re:run(<<"abc">>,<<"b">>,[{offset,4}]) end)),
    Pr("global_empty", re:run(<<"abc">>,<<"a*">>,[global])),
    {ok, AlternativeMP} = re:compile(<<"(|at)">>),
    Pr("global_alternative", re:run(<<"cat">>,AlternativeMP,[global,{capture,first}])),
    Pr("global_nonempty", re:run(<<"cat">>,AlternativeMP,[global,notempty,{capture,first}])),
    Pr("global_nonempty_atstart", re:run(<<"cat">>,AlternativeMP,[global,notempty_atstart,{capture,first}])),
    Pr("nonempty_alternative", re:run(<<"cat">>,AlternativeMP,[notempty])),
    Pr("nonempty_anchored", re:run(<<"cat">>,AlternativeMP,[notempty_atstart,anchored,{offset,1}])),
    Pr("nonempty_later_empty", re:run(<<"cat">>,AlternativeMP,[notempty_atstart])),
    Pr("nonempty_both", re:run(<<"cat">>,AlternativeMP,[notempty_atstart,notempty])),
    Pr("nonempty_impossible", re:run(<<"cat">>,<<>>,[notempty])),
    Pr("nonempty_empty_pattern", re:run(<<"cat">>,<<>>,[notempty_atstart])),
    Pr("nonempty_empty_anchored", re:run(<<"cat">>,<<>>,[notempty_atstart,anchored])),
    Pr("nonempty_offset", re:run(<<"cat">>,<<>>,[notempty_atstart,{offset,2}])),
    Pr("nonempty_unicode", re:run(<<195,169,$x>>,<<"(|x)">>,[unicode,notempty_atstart])),
    Pr("anchored_global", re:run(<<"aaa">>,<<"a">>,[anchored,global,{capture,first,index}])),
    {ok, CompiledAnchor} = re:compile(<<"a">>,[anchored]),
    Pr("compiled_anchor_global", re:run(<<"aaa">>,CompiledAnchor,[global,{capture,first}])),
    Pr("compiled_anchor_offset", re:run(<<"aaa">>,CompiledAnchor,[{offset,1}])),
    {ok, AbsoluteAnchor} = re:compile(<<"\\Aa">>,[anchored]),
    Pr("compiled_absolute_anchor", re:run(<<"aaa">>,AbsoluteAnchor,[{offset,1}])),
    Pr("firstline", re:run(<<"a\nb">>,<<"b">>,[firstline])),
    Pr("anchored_firstline_offset", re:run(<<"a\nb">>,<<"b">>,[anchored,firstline,{offset,2}])),
    {ok, AnchoredFirstline} = re:compile(<<"b">>,[anchored,firstline]),
    Pr("compiled_anchored_firstline_offset", re:run(<<"a\nb">>,AnchoredFirstline,[{offset,2}])),
    {ok, Firstline} = re:compile(<<"b">>,[firstline]),
    Pr("runtime_anchored_firstline_offset", re:run(<<"a\nb">>,Firstline,[anchored,{offset,2}])),
    {ok, FirstlineAlternative} = re:compile(<<"(|b)">>,[firstline]),
    Pr("runtime_anchored_firstline_nonempty", re:run(<<"a\nb">>,FirstlineAlternative,[anchored,notempty,{offset,2}])),
    {ok, LineMP} = re:compile(<<"^a$">>),
    Pr("notbol", re:run(<<"a">>,LineMP,[notbol])),
    Pr("noteol", re:run(<<"a">>,LineMP,[noteol])),
    {ok, AnchoredMP} = re:compile(<<"abc">>),
    Pr("compiled_anchored", re:run(<<"ABCabcdABC">>,AnchoredMP,[anchored])),
    Pr("inline_anchored", re:run(<<"ABCabcdABC">>,<<"abc">>,[anchored])),
    Pr("compiled_anchored_offset", re:run(<<"ABCabcdABC">>,AnchoredMP,[anchored,{offset,3}])),
    Pr("anchored_keep", re:run(<<"foobar">>,<<"foo\\Kbar">>,[anchored])),
    {ok, KeepRuntime} = re:compile(<<"foo\\Kbar">>),
    Pr("runtime_anchored_keep_offset", re:run(<<"xfoobar">>,KeepRuntime,[anchored,{offset,1}])),
    {ok, KeepAnchor} = re:compile(<<"foo\\Kbar">>,[anchored]),
    Pr("compiled_anchored_keep_offset", re:run(<<"xfoobar">>,KeepAnchor,[{offset,1}])),
    Pr("anchored_keep_global", re:run(<<"foobarfoobar">>,KeepAnchor,[global,{capture,first}])),
    Pr("atstart_keep_alternative", re:run(<<"foobar">>,<<"(|foo\\Kbar)">>,[notempty_atstart,{capture,first}])),
    Pr("anchored_keep_alternative", re:run(<<"xfoobar">>,<<"foo\\Kbar|x">>,[anchored,{offset,1}])),
    Pr("anchored_invalid_group", Bg(fun() -> re:run(<<"a">>,<<")(">>,[anchored]) end)),
    Pr("anchored_extended_tail", re:run(<<"foo">>,<<"(?x)foo # tail">>,[anchored])),
    Pr("anchored_quote_tail", re:run(<<"a.b">>,<<"\\Qa.b">>,[anchored])),
    Pr("compiled_newline_conflict", Bg(fun() -> re:run(<<"a">>,CRLF,[{newline,lf}]) end)),
    Pr("compiled_newline_same", re:run(<<"a">>,CRLF,[{newline,anycrlf}])),
    Pr("global_export_entry", global_export_entry()),
    Pr("global_tail_cp", global_non_tail(<<"aba">>, <<"a">>, [global],
                                         #{kept => [<<"original-root">>]})),
    PairOptions = [global,{newline,lf}],
    Pr("global_pair_error_source", global_error_source(
         fun() -> global_tail(<<"a">>,CRLF,PairOptions) end, CRLF, PairOptions)),
    SourcePattern = <<".">>,
    TripleOptions = [global,unicode,{offset,1}],
    Pr("global_triple_error_source", global_error_source(
         fun() -> global_tail(<<195,169>>,SourcePattern,TripleOptions) end,
         SourcePattern, TripleOptions)),
    {ok, BsrMP} = re:compile(<<"a">>,[bsr_anycrlf]),
    Pr("compiled_bsr_conflict", Bg(fun() -> re:run(<<"a">>,BsrMP,[bsr_unicode]) end)),
    Pr("compiled_bsr_same", re:run(<<"a">>,BsrMP,[bsr_anycrlf])),
    Pr("unique_compile_option", Bg(fun() -> re:run(<<"ab">>,MP,[caseless]) end)),
    Pr("capture_negative", Bg(fun() -> re:run(<<"ab">>,MP,[{capture,[-1,0],index}]) end)),
    Pr("capture_integer_range", Bg(fun() -> re:run(<<"ab">>,MP,[{capture,[2147483648]}]) end)),
    Pr("match_limit_range", Bg(fun() -> re:run(<<"ab">>,MP,[{match_limit,2147483648}]) end)),
    Pr("capture_element", Bg(fun() -> re:run(<<"ab">>,MP,[{capture,[{}]}]) end)),
    Pr("bad_inline", Bg(fun() -> re:run(<<"a">>,<<"(a">>) end)),
    {error,{CompileMessage,CompilePosition}} = re:compile(<<"(a">>),
    Pr("compile_error_shape", {is_list(CompileMessage),CompileMessage =/= [],is_integer(CompilePosition)}),
    {error,{compile,{ReportMessage,ReportPosition}}} = re:run(<<"a">>,<<"(a">>,[report_errors]),
    Pr("report_error_shape", {is_list(ReportMessage),ReportMessage =/= [],is_integer(ReportPosition)}),
    Pr("invalid_unicode_subject", Bg(fun() -> re:run(<<255>>,UnicodeDot) end)),
    Pr("split_trim", re:split(<<"a,b,,">>,<<",">>,[{return,binary},trim])),
    Pr("split_group", re:split(<<"a1b2c">>,<<"(\\d)">>,[{return,binary},group])),
    Pr("split_parts_one", re:split(<<"a,b,c">>,<<",">>,[{return,binary},{parts,1}])),
    Pr("split_empty", re:split(<<"abc">>,<<>>, [{return,binary}])),
    Pr("split_lookbehind", re:split(<<"a1b2c3">>,<<"(?<=\\d)">>,[{return,binary}])),
    Pr("replace_amp", re:replace(<<"abc">>,<<"b">>,<<"[&]">>,[{return,binary}])),
    Pr("replace_braced", re:replace(<<"ab">>,MP,<<"\\g{2}\\g{1}">>,[{return,binary}])),
    Pr("replace_empty_global", re:replace(<<"abc">>,<<"a*">>,<<"X">>,[global,{return,binary}])),
    %% Pattern rewrites must keep PCRE2's class, comment, quote and newline grammar.
    Pr("extended_nel", re:run(<<"ab">>,<<"a",16#85,"b">>,[extended])),
    Pr("extended_comment_anycrlf", re:run(<<"ab">>,<<"a#c\rb">>,[extended,{newline,anycrlf}])),
    Pr("extended_comment_crlf", re:run(<<"ab">>,<<"a#c\nb">>,[extended,{newline,crlf}])),
    Pr("extended_quoted_space", re:run(<<"a b">>,<<"\\Qa b\\E">>,[extended])),
    Pr("extended_posix_class_space", re:run(<<" ">>,<<"[[:alpha:] ]">>,[extended])),
    Pr("extended_leading_bracket_space", re:run(<<" ">>,<<"[]a ]">>,[extended])),
    Pr("firstline_alternatives", re:run(<<"x\nb">>,<<"a|b">>,[firstline])),
    Pr("firstline_anycrlf_cr", re:run(<<"x\rb">>,<<"b">>,[firstline,{newline,anycrlf}])),
    Pr("firstline_anycrlf_pair", re:run(<<"a\r\n">>,<<"\n">>,[firstline,{newline,anycrlf}])),
    Pr("ascii_class_after_posix", re:run(<<"5">>,<<"[[:alpha:]\\d]">>)),
    Pr("ascii_class_after_leading_bracket", re:run(<<"5">>,<<"[]\\d]">>)),
    Pr("negated_ascii_in_class", {re:run(<<195,169,195,169,195,169>>,<<"[\\W][\\D][\\S]">>,[unicode]),
                                  re:run(<<"_">>,<<"[\\W]">>),
                                  re:run(<<"7">>,<<"[\\D]">>),
                                  re:run(<<"\t">>,<<"[\\S]">>)}),
    Pr("brace_backref_digit", re:run(<<"aa0">>,<<"(a)\\g{1}0">>)),
    Pr("class_bracket_duplicate_names", element(1,re:compile(<<"[[](?<a>x)(?<a>y)">>))),
    Pr("class_bracket_no_auto_capture", re:run(<<"[x">>,<<"[[](x)">>,[no_auto_capture])),
    Pr("comment_group_names", element(1,re:compile(<<"(?#(?<a>)(?<a>x)">>))),
    Pr("comment_group_numbering", re:run(<<"xy">>,<<"(?#(x)(?<a>x)|(?<a>y)">>,[dupnames,{capture,[a],binary}])),
    Pr("firstline_bounds", {re:run(<<"x\nbc">>,<<"a|c">>,[firstline]),
                            re:run(<<"a\nb">>,<<"b">>,[firstline,{offset,2}]),
                            re:run(<<"a\nb\nc">>,<<"[a-c]">>,[firstline,global]),
                            re:run(<<"ab\ncd">>,<<"\nc">>,[firstline])}),
    Pr("firstline_crlf", {re:run(<<"ab\r\ncd">>,<<"\nc">>,[firstline,{newline,crlf}]),
                          re:run(<<"ab\r\ncd">>,<<"\r\nc">>,[firstline,{newline,crlf}])}),
    Pr("firstline_invalid", element(1,re:compile(<<")(">>,[firstline]))),
    Pr("firstline_keep_out", {re:run(<<"a\nb">>,<<"a\n\\Kb">>,[firstline]),
                              re:run(<<"xa\nb">>,<<"a\n\\Kb">>,[firstline,{offset,1}]),
                              re:run(<<"x\na\nb">>,<<"a\n\\Kb">>,[firstline]),
                              re:run(<<"ab\nab">>,<<"a\\Kb">>,[firstline,global]),
                              re:run(<<"a\r\nb">>,<<"a\r\n\\Kb">>,[firstline,{newline,crlf}])}),
    Pr("caseless_word_classes", {re:run(<<"k">>,<<"[\\W]">>,[unicode,caseless]),
                                 re:run(<<"\x{212A}"/utf8>>,<<"[\\W]">>,[unicode,caseless]),
                                 re:run(<<"\x{212A}"/utf8>>,<<"[\\w]">>,[unicode,caseless]),
                                 re:run(<<"\x{212A}"/utf8>>,<<"\\w">>,[unicode,caseless]),
                                 re:run(<<"\x{212A}"/utf8>>,<<"[k]">>,[unicode,caseless]),
                                 re:run(<<"\x{212A}"/utf8>>,<<"[^\\W]">>,[unicode,caseless]),
                                 re:run(<<"K">>,<<"[\\Wk]">>,[unicode,caseless]),
                                 re:run(<<"K">>,<<"[^\\wk]">>,[unicode,caseless]),
                                 re:run(<<"k">>,<<"\\W">>,[unicode,caseless]),
                                 re:run(<<"\x{17F}"/utf8>>,<<"[\\w]+">>,[unicode,caseless])}),
    Pr("quoted_class_hyphen", {re:run(<<"-">>,<<"[a\\Q-\\Ez]">>),
                               re:run(<<"b">>,<<"[a\\Q-\\Ez]">>),
                               Bg(fun() -> re:run(<<"0">>,<<"[0-\\Q\\E\\d]">>) end),
                               re:run(<<"^">>,<<"[\\Q^\\Ea]">>)}),
    Pr("conditional_group_name", re:run(<<"z">>,<<"(a)?(?(1)y|z)(?<n>)">>,[{capture,[n],index}])),
    Pr("extended_comment_quote", re:run(<<"ab">>,<<"a#\\Q\nb">>,[extended])),
    Pr("comment_hides_syntax", {re:run(<<"[a">>,<<"(?# [)[[](?<x>a)">>,[{capture,[x],binary}]),
                                re:run(<<"ab">>,<<"a(?#\\Q)b">>),
                                re:run(<<"5">>,<<"(?#[)\\d">>),
                                re:run(<<"aa">>,<<"(a)(?#[)\\g{1}">>)}),
    Pr("quote_in_class", {re:run(<<"]">>,<<"[\\Q]\\E]">>),
                          re:run(<<"a b">>,<<"[\\Q \\E]">>,[extended])}),
    Pr("class_set_range", {Bg(fun() -> re:run(<<"-">>,<<"[\\D-9]">>,[unicode]) end),
                           Bg(fun() -> re:run(<<"-">>,<<"[a-\\d]">>) end),
                           Bg(fun() -> re:run(<<"-">>,<<"[[:alpha:]-z]">>) end),
                           Bg(fun() -> re:run(<<"-">>,<<"[\\p{L}-z]">>) end),
                           re:run(<<"-">>,<<"[\\d-]">>),
                           re:run(<<"-">>,<<"[-\\w]">>),
                           re:run(<<"-">>,<<"[a-z-\\d]">>)}),
    {error,{compile,{_,Utf8RunPosition}}} = re:run(<<"a">>,<<"a",255>>,[unicode,report_errors]),
    {error,{_,Utf8CompilePosition}} = re:compile(<<"a",255>>,[unicode]),
    Pr("utf8_pattern_error_positions", {Utf8RunPosition,Utf8CompilePosition}),
    %% optional-pcre2-cases
    halt(0).

global_tail(Subject, Pattern, Options) ->
    re:run(Subject, Pattern, Options).

global_non_tail(Subject, Pattern, Options, Kept) ->
    Before = self(),
    Result = global_tail(Subject, Pattern, Options),
    true = erlang:garbage_collect(),
    {Before =:= self(), Result, Kept}.

global_export_entry() ->
    Parent = self(),
    Tracer = spawn(fun() -> global_trace_collector(Parent, 0, 0) end),
    _ = process_flag(save_calls, 1024),
    1 = erlang:trace_pattern({re,grun,3}, [{'_',[],[{return_trace}]}], []),
    1 = erlang:trace(self(), true, [call,{tracer,Tracer}]),
    {match,[[{0,1}],[{2,1}]]} = global_tail(<<"aba">>, <<"a">>, [global]),
    {last_calls, Calls} = process_info(self(), last_calls),
    1 = erlang:trace(self(), false, [call]),
    1 = erlang:trace_pattern({re,grun,3}, false, []),
    Delivered = erlang:trace_delivered(self()),
    receive {trace_delivered,_,Delivered} -> ok end,
    Tracer ! collect,
    Trace = receive {global_trace,Tracer,Counts} -> Counts end,
    _ = process_flag(save_calls, 0),
    {length([ok || {re,grun,3} <- Calls]), Trace}.

global_trace_collector(Parent, Calls, Returns) ->
    receive
        {trace,Parent,call,{re,grun,_}} ->
            global_trace_collector(Parent, Calls+1, Returns);
        {trace,Parent,return_from,{re,grun,3},_} ->
            global_trace_collector(Parent, Calls, Returns+1);
        collect -> Parent ! {global_trace,self(),{Calls,Returns}}
    end.

global_error_source(F, Pattern, Options) ->
    try F() of
        Value -> {unexpected_success,Value}
    catch
        error:badarg:Stacktrace ->
            [{re,run,[_,ShownPattern,ShownOptions],_}|_] = Stacktrace,
            {ShownPattern =:= Pattern, ShownOptions =:= Options}
    end.
"#;

#[cfg(feature = "c-pcre2")]
const OPTIONAL_PROBE: &str = r#"
    Pr("pcre2_split_grapheme", re:split(<<101,204,129,120>>,<<"\\X">>,[unicode,{return,binary},trim])),
    Pr("pcre2_replace_recursion", re:replace(<<"x(a(b)c)y">>,<<"\\((?:[^()]|(?R))*\\)">>,<<"<>">>,[{return,binary}])),
    {ok, DirectiveMP} = re:compile(<<"(*UTF)(*CRLF)\\X">>),
    Pr("pcre2_directive_metadata", {element(3,DirectiveMP),element(4,DirectiveMP),re:run(<<195,169>>,DirectiveMP)}),
    {ok, PcreDot} = re:compile(<<".">>,[{newline,crlf}]),
    {ok, PcreGroups} = re:compile(<<"(a)(b)">>,[{newline,crlf}]),
    {ok, PcreOptional} = re:compile(<<"(a)?b">>,[{newline,crlf}]),
    Pr("pcre2_count_cast", {re:run(<<"a">>,setelement(2,PcreDot,-1)),
                            re:run(<<"ab">>,setelement(2,PcreGroups,0)),
                            re:run(<<"ab">>,setelement(2,PcreGroups,4294967295)),
                            re:run(<<"b">>,setelement(2,PcreOptional,0))}),
    Pr("pcre2_byte_utf8_pattern", re:run(<<195,169>>,<<195,169>>,[{newline,crlf}])),
    {ok, PcreAlternative} = re:compile(<<"(*UTF)(*CRLF)(|at)">>,[{newline,crlf}]),
    Pr("pcre2_global_alternative", re:run(<<"cat">>,PcreAlternative,[global,{capture,first}])),
    Pr("pcre2_nonempty_alternative", re:run(<<"cat">>,PcreAlternative,[notempty])),
    Pr("pcre2_nonempty_anchored", re:run(<<"cat">>,PcreAlternative,[notempty_atstart,anchored,{offset,1}])),
    Pr("pcre2_nonempty_later_empty", re:run(<<"cat">>,PcreAlternative,[notempty_atstart])),
    Pr("pcre2_nonempty_backref", re:run(<<"xaa">>,<<"(|(a)\\2)">>,[{newline,crlf},notempty,anchored,{offset,1}])),
    {ok, PcreAnchor} = re:compile(<<"a">>,[anchored,{newline,crlf}]),
    Pr("pcre2_compiled_anchor_global", re:run(<<"aaa">>,PcreAnchor,[global,{capture,first}])),
    Pr("pcre2_compiled_anchor_offset", re:run(<<"aaa">>,PcreAnchor,[{offset,1}])),
    Pr("pcre2_anchored_keep_directives", re:run(<<"foobar">>,<<"(*UTF)(*CRLF)foo\\Kbar">>,[anchored])),
    {ok, PcreKeep} = re:compile(<<"foo\\Kbar">>,[anchored,{newline,crlf}]),
    Pr("pcre2_compiled_keep_offset", re:run(<<"xfoobar">>,PcreKeep,[{offset,1}])),
    Pr("pcre2_keep_global", re:run(<<"foobarfoobar">>,PcreKeep,[global,{capture,first}])),
    Pr("pcre2_atstart_keep_alternative", re:run(<<"foobar">>,<<"(|foo\\Kbar)">>,[notempty_atstart,{newline,crlf},{capture,first}])),
    Pr("pcre2_anchored_recursion", re:run(<<"x(a(b)c)y">>,<<"\\((?:[^()]|(?R))*\\)">>,[anchored,{offset,1},{newline,crlf},{capture,first}])),
    Pr("pcre2_anchor_extended_tail", re:run(<<"foobar">>,<<"(*UTF)(*CRLF)(?x)foo\\Kbar # tail">>,[anchored])),
    lists:foreach(fun({Name,Directive}) ->
        TailPattern = <<Directive/binary,"(?x)foo\\Kbar # tail">>,
        Pr(Name,re:run(<<"foobar">>,TailPattern,[anchored]))
    end,[{"pcre2_anchor_tail_lf",<<"(*LF)">>},
         {"pcre2_anchor_tail_cr",<<"(*CR)">>},
         {"pcre2_anchor_tail_anycrlf",<<"(*ANYCRLF)">>},
         {"pcre2_anchor_tail_any",<<"(*ANY)">>},
         {"pcre2_anchor_tail_nul",<<"(*NUL)">>}]),
    Pr("pcre2_anchor_plain_nul", re:run(<<"foobar">>,<<"(*NUL)foo\\Kbar">>,[anchored])),
    Pr("pcre2_anchor_quote_tail", re:run(<<"a.b">>,<<"(*CRLF)\\Qa.b">>,[anchored])),
    Pr("pcre2_anchor_invalid_group", Bg(fun() -> re:run(<<"a">>,<<")(">>,[anchored,{newline,crlf}]) end)),
    Pr("pcre2_utf_directive_subject", Bg(fun() -> re:run(<<255,97>>,<<"(*UTF)a">>) end)),
    Pr("pcre2_utf_offset_inside_char", Bg(fun() -> re:run(<<195,169,97>>,<<"a">>,[unicode,{newline,crlf},{offset,1}]) end)),
    {ok, PcreDupnames} = re:compile(<<"(?<d>a)|(?<d>b)|(?<c>c)">>,[dupnames]),
    Pr("pcre2_dupnames_names", {re:inspect(PcreDupnames,namelist),
                                re:run(<<"b">>,PcreDupnames,[{capture,all_names,binary}])}),
    {ok, PcreInlineDupnames} = re:compile(<<"(?J)(?<d>a)|(?<d>b)">>),
    Pr("pcre2_inline_dupnames_names", {re:inspect(PcreInlineDupnames,namelist),
                                       re:run(<<"b">>,PcreInlineDupnames,[{capture,all_names,binary}])}),
    Pr("pcre2_inline_dupnames_explicit", {re:run(<<"b">>,PcreInlineDupnames,[{capture,[d],index}]),
                                          re:run(<<"b">>,<<"(?J)(?<d>a)|(?<d>b)|(?<e>c)">>,[{capture,[e,d],index}])}),
    Pr("pcre2_utf_before_zero_limit", {Bg(fun() -> re:run(<<255>>,<<"(*UTF).">>,[report_errors,{match_limit,0}]) end),
                                       Bg(fun() -> re:run(<<195,169,97>>,<<"(*UTF)a">>,[{match_limit_recursion,0},{offset,1}]) end)}),
    Pr("pcre2_zero_limits", {re:run(<<255,97>>,<<"(*UTF)a">>,[{offset,1},{match_limit,0},report_errors]),
                             re:run(<<"b">>,<<"a">>,[{match_limit,0},{newline,crlf},report_errors]),
                             re:run(<<"b">>,<<"(*UTF)a">>,[{match_limit_recursion,0},report_errors]),
                             re:run(<<"a">>,<<"a">>,[{match_limit,0},{newline,crlf},report_errors])}),
    Pr("pcre2_native_subject", {re:run(<<255>>,<<".">>,[ucp,{newline,crlf}]),
                                re:run(<<255,97>>,<<"a">>,[unicode,{newline,crlf},{offset,1}])}),
    Pr("pcre2_extended_nel", {re:run(<<"ab">>,<<"a#c",133,"b">>,[extended,{newline,any}]),
                              re:run(<<"ab">>,<<"a",133,"b">>,[extended,{newline,crlf}]),
                              re:run(<<"a",133,"b">>,<<"a[",133,"]b">>,[extended,{newline,crlf}]),
                              re:run(<<"ab">>,<<"a#c",133,"b\n">>,[extended,{newline,crlf}]),
                              re:compile(<<"a",133,"b)">>,[extended,{newline,crlf}])}),
    Pr("pcre2_compile_error", {re:compile(<<"ab)">>,[{newline,crlf}]),
                               re:compile(<<"(a)(b)c)">>,[no_auto_capture,{newline,crlf}]),
                               re:compile(<<"(*UTF)ab)">>,[anchored,dupnames,ungreedy,{newline,crlf}]),
                               re:compile(<<255,"a)">>,[{newline,crlf}]),
                               re:compile(<<255,"\\p\\Qx">>,[{newline,crlf}])}),
"#;
#[cfg(not(feature = "c-pcre2"))]
const OPTIONAL_PROBE: &str = "";

#[test]
fn re_run_with_no_captures_answers_the_bare_match_atom_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("re-capture-none");
    let script = dir.join("probe.escript");
    std::fs::write(
        &script,
        PROBE_SRC.replace("%% optional-pcre2-cases", OPTIONAL_PROBE),
    )
    .expect("write probe escript");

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
        "partial_subject=badarg",
        "unaligned_subject={match,[{1,1}]}",
        "unaligned_windows={match,[{65536,1}]}",
        "unicode_chars={match,[[233]]}",
        "modified_unicode={match,[{0,1}]}",
        "modified_unicode_list={match,[{incomplete,[],<<195>>}]}",
        "crlf_metadata=1",
        "replace_nomatch_original=true",
        "deep_iodata={match,[{0,1}]}",
        "long_list_capture=5000",
        "count_cast={{match,[{0,1}]},{match,[{0,2},{0,1},{1,1}]},nomatch,{match,[{0,1}]}}",
        "internal_boolean=badarg",
        "internal_unknown_option=badarg",
        "internal_valid={{match,[{0,1}]},{match,[{0,1}]}}",
        "trailing_unset={match,[{0,1},{0,1}]}",
        "named_unset={match,[{-1,0},{0,1}]}",
        "all_but_first={match,[{0,1},{1,1},{2,1}]}",
        "offset={match,[{3,3}]}",
        "offset_negative=badarg",
        "offset_past_end=badarg",
        "global_empty={match,[[{0,1}],[{1,0}],[{2,0}],[{3,0}]]}",
        "global_alternative={match,[[{0,0}],[{1,0}],[{1,2}],[{3,0}]]}",
        "global_nonempty={match,[[{1,2}]]}",
        "global_nonempty_atstart={match,[[{1,0}],[{1,2}]]}",
        "nonempty_alternative={match,[{1,2},{1,2}]}",
        "nonempty_anchored={match,[{1,2},{1,2}]}",
        "nonempty_later_empty={match,[{1,0},{1,0}]}",
        "nonempty_both={match,[{1,2},{1,2}]}",
        "nonempty_impossible=nomatch",
        "nonempty_empty_pattern={match,[{1,0}]}",
        "nonempty_empty_anchored=nomatch",
        "nonempty_offset={match,[{3,0}]}",
        "nonempty_unicode={match,[{2,0},{2,0}]}",
        "anchored_global={match,[[{0,1}],[{1,1}],[{2,1}]]}",
        "compiled_anchor_global={match,[[{0,1}],[{1,1}],[{2,1}]]}",
        "compiled_anchor_offset={match,[{1,1}]}",
        "compiled_absolute_anchor=nomatch",
        "firstline=nomatch",
        "anchored_firstline_offset={match,[{2,1}]}",
        "compiled_anchored_firstline_offset={match,[{2,1}]}",
        "runtime_anchored_firstline_offset={match,[{2,1}]}",
        "runtime_anchored_firstline_nonempty={match,[{2,1},{2,1}]}",
        "notbol=nomatch",
        "noteol=nomatch",
        "compiled_anchored=nomatch",
        "inline_anchored=nomatch",
        "compiled_anchored_offset={match,[{3,3}]}",
        "anchored_keep={match,[{3,3}]}",
        "runtime_anchored_keep_offset={match,[{4,3}]}",
        "compiled_anchored_keep_offset={match,[{4,3}]}",
        "anchored_keep_global={match,[[{3,3}],[{9,3}]]}",
        "atstart_keep_alternative={match,[{3,3}]}",
        "anchored_keep_alternative={match,[{4,3}]}",
        "anchored_invalid_group=badarg",
        "anchored_extended_tail={match,[{0,3}]}",
        "anchored_quote_tail={match,[{0,3}]}",
        "compiled_newline_conflict=badarg",
        "compiled_newline_same={match,[{0,1}]}",
        "global_tail_cp={true,{match,[[{0,1}],[{2,1}]]},",
        "global_export_entry={1,{1,1}}",
        "global_pair_error_source={true,true}",
        "global_triple_error_source={true,true}",
        "compiled_bsr_conflict=badarg",
        "compiled_bsr_same={match,[{0,1}]}",
        "unique_compile_option=badarg",
        "capture_negative=badarg",
        "capture_integer_range=badarg",
        "match_limit_range=badarg",
        "capture_element=badarg",
        "bad_inline=badarg",
        "compile_error_shape={true,true,true}",
        "report_error_shape={true,true,true}",
        "invalid_unicode_subject=badarg",
        "split_trim=[<<97>>,<<98>>]",
        "split_group=[[<<97>>,<<49>>],[<<98>>,<<50>>],[<<99>>]]",
        "split_parts_one=[<<97,44,98,44,99>>]",
        "split_empty=[<<97>>,<<98>>,<<99>>,<<>>]",
        "split_lookbehind=[<<97,49>>,<<98,50>>,<<99,51>>,<<>>]",
        "replace_amp=<<97,91,98,93,99>>",
        "replace_braced=<<98,97>>",
        "replace_empty_global=<<88,88,98,88,99,88>>",
        "extended_nel={match,[{0,2}]}",
        "extended_comment_anycrlf={match,[{0,2}]}",
        "extended_comment_crlf={match,[{0,1}]}",
        "extended_quoted_space={match,[{0,3}]}",
        "extended_posix_class_space={match,[{0,1}]}",
        "extended_leading_bracket_space={match,[{0,1}]}",
        "firstline_alternatives=nomatch",
        "firstline_anycrlf_cr=nomatch",
        "firstline_anycrlf_pair=nomatch",
        "ascii_class_after_posix={match,[{0,1}]}",
        "ascii_class_after_leading_bracket={match,[{0,1}]}",
        "negated_ascii_in_class={{match,[{0,6}]},nomatch,nomatch,nomatch}",
        "brace_backref_digit={match,[{0,3},{0,1}]}",
        "class_bracket_duplicate_names=error",
        "class_bracket_no_auto_capture={match,[{0,2}]}",
        "comment_group_names=ok",
        "comment_group_numbering={match,[<<120>>]}",
        "firstline_bounds={nomatch,{match,[{2,1}]},{match,[[{0,1}]]},{match,[{2,2}]}}",
        "firstline_crlf={nomatch,{match,[{2,3}]}}",
        "firstline_invalid=error",
        "firstline_keep_out={{match,[{2,1}]},{match,[{3,1}]},nomatch,{match,[[{1,1}]]},{match,[{3,1}]}}",
        "caseless_word_classes={nomatch,{match,[{0,3}]},nomatch,nomatch,{match,[{0,3}]},nomatch,{match,[{0,1}]},nomatch,nomatch,nomatch}",
        "quoted_class_hyphen={{match,[{0,1}]},nomatch,badarg,{match,[{0,1}]}}",
        "conditional_group_name={match,[{1,0}]}",
        "extended_comment_quote={match,[{0,2}]}",
        "comment_hides_syntax={{match,[<<97>>]},{match,[{0,2}]},{match,[{0,1}]},{match,[{0,2},{0,1}]}}",
        "quote_in_class={{match,[{0,1}]},{match,[{1,1}]}}",
        "class_set_range={badarg,badarg,badarg,badarg,{match,[{0,1}]},{match,[{0,1}]},{match,[{0,1}]}}",
        "utf8_pattern_error_positions={1,1}",
    ] {
        assert!(
            otp_norm.contains(expected),
            "OTP oracle drifted: expected a `{expected}` line\nOTP output:\n{otp}"
        );
    }

    #[cfg(feature = "c-pcre2")]
    for expected in [
        "pcre2_count_cast={{match,[{0,1}]},nomatch,nomatch,{match,[{0,1}]}}",
        "pcre2_split_grapheme=[]",
        "pcre2_replace_recursion=<<120,60,62,121>>",
        "pcre2_directive_metadata={0,1,{match,[{0,2}]}}",
        "pcre2_byte_utf8_pattern={match,[{0,2}]}",
        "pcre2_global_alternative={match,[[{0,0}],[{1,0}],[{1,2}],[{3,0}]]}",
        "pcre2_nonempty_alternative={match,[{1,2},{1,2}]}",
        "pcre2_nonempty_anchored={match,[{1,2},{1,2}]}",
        "pcre2_nonempty_later_empty={match,[{1,0},{1,0}]}",
        "pcre2_nonempty_backref={match,[{1,2},{1,2},{1,1}]}",
        "pcre2_compiled_anchor_global={match,[[{0,1}],[{1,1}],[{2,1}]]}",
        "pcre2_compiled_anchor_offset={match,[{1,1}]}",
        "pcre2_anchored_keep_directives={match,[{3,3}]}",
        "pcre2_compiled_keep_offset={match,[{4,3}]}",
        "pcre2_keep_global={match,[[{3,3}],[{9,3}]]}",
        "pcre2_atstart_keep_alternative={match,[{3,3}]}",
        "pcre2_anchored_recursion={match,[{1,7}]}",
        "pcre2_anchor_extended_tail={match,[{3,3}]}",
        "pcre2_anchor_tail_lf={match,[{3,3}]}",
        "pcre2_anchor_tail_cr={match,[{3,3}]}",
        "pcre2_anchor_tail_anycrlf={match,[{3,3}]}",
        "pcre2_anchor_tail_any={match,[{3,3}]}",
        "pcre2_anchor_tail_nul={match,[{3,3}]}",
        "pcre2_anchor_plain_nul={match,[{3,3}]}",
        "pcre2_anchor_quote_tail={match,[{0,3}]}",
        "pcre2_anchor_invalid_group=badarg",
        "pcre2_utf_directive_subject=badarg",
        "pcre2_utf_offset_inside_char=badarg",
        "pcre2_dupnames_names={{namelist,[<<99>>,<<100>>]},{match,[<<>>,<<98>>]}}",
        "pcre2_inline_dupnames_names={{namelist,[<<100>>,<<100>>]},{match,[<<>>,<<98>>]}}",
        "pcre2_inline_dupnames_explicit={{match,[{-1,0}]},{match,[{-1,0},{-1,0}]}}",
        "pcre2_utf_before_zero_limit={badarg,badarg}",
        "pcre2_zero_limits={{error,match_limit},nomatch,nomatch,{error,match_limit}}",
        "pcre2_native_subject={{match,[{0,1}]},{match,[{1,1}]}}",
    ] {
        assert!(
            otp_norm.contains(expected),
            "OTP optional regex oracle drifted: {expected}\n{otp}"
        );
    }

    assert_eq!(
        dream_norm, otp_norm,
        "DREAM's re:run/3 reply for a capture spec that captures nothing does \
         not match OTP-29.\nDREAM output:\n{dream}\n---\nOTP output:\n{otp}"
    );
}

// Compile a real module with the exported pattern in its literal pool. The
// consumer runs on the other engine, so a private same-VM round trip cannot
// substitute for the public re:compile/2 export and re:import/1 contract.
const EXPORT_LITERAL_SRC: &str = r#"#!/usr/bin/env escript
main([Output]) ->
    {ok, Exported} = re:compile(<<"(abc)">>, [export,caseless]),
    Import = {call,1,{remote,1,{atom,1,re},{atom,1,import}},
              [erl_parse:abstract(Exported)]},
    Run = {call,1,{remote,1,{atom,1,re},{atom,1,run}},
           [erl_parse:abstract(<<"AbC">>),Import,
            erl_parse:abstract([{capture,all,binary}])]},
    Forms = [{attribute,1,module,regex_export_literal},
             {attribute,1,export,[{run,0}]},
             {function,1,run,0,[{clause,1,[],[],[Run]}]}],
    {ok,regex_export_literal,Beam,[]} =
        compile:forms(Forms,[binary,return_errors,return_warnings]),
    ok = file:write_file(Output,Beam),
    io:format("EXPORTED~n").
"#;

const IMPORT_LITERAL_SRC: &str = r#"#!/usr/bin/env escript
main([Input]) ->
    {ok,Beam} = file:read_file(Input),
    {module,regex_export_literal} =
        code:load_binary(regex_export_literal,Input,Beam),
    io:format("LITERAL=~w~n",[regex_export_literal:run()]).
"#;

#[test]
fn exported_regex_literals_load_on_the_other_engine() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("re-export-literal");
    let producer = dir.join("export.escript");
    let consumer = dir.join("import.escript");
    std::fs::write(&producer, EXPORT_LITERAL_SRC).expect("write export producer");
    std::fs::write(&consumer, IMPORT_LITERAL_SRC).expect("write literal consumer");
    let expected = "LITERAL={match,[<<65,98,67>>,<<65,98,67>>]}\n";
    for dream_producer in [false, true] {
        let beam = dir.join(if dream_producer {
            "dream.beam"
        } else {
            "otp.beam"
        });
        let arguments = [beam.to_str().expect("temporary BEAM path is UTF-8")];
        let produced = if dream_producer {
            run_dream_escript(&otp_root, &producer, &arguments)
        } else {
            run_otp_escript(&otp_root, &producer, &arguments)
        };
        assert_eq!(produced, "EXPORTED\n", "producer DREAM={dream_producer}");
        let consumed = if dream_producer {
            run_otp_escript(&otp_root, &consumer, &arguments)
        } else {
            run_dream_escript(&otp_root, &consumer, &arguments)
        };
        assert_eq!(consumed, expected, "producer DREAM={dream_producer}");
    }
}

const IMPORT_VALIDATION_SRC: &str = r#"#!/usr/bin/env escript
main(_) ->
    {ok,E} = re:compile(<<"abc">>,[export,caseless]),
    H = element(2,E),
    <<Title:8/binary,Crc:32,Version,Unicode,Rest/binary>> = H,
    Try = fun(P) ->
        try re:run(<<"AbC">>,re:import(P))
        catch error:badarg -> badarg end
    end,
    Unknown = fun(V) ->
        setelement(5,setelement(2,E,
            <<Title/binary,Crc:32,V,Unicode,Rest/binary>>),ignored)
    end,
    LongEncoded = <<0:40000>>,
    LongBadCrc = erlang:crc32(LongEncoded) bxor 1,
    Cases = [{original,E},
             {unknown_zero,Unknown(0)},
             {unknown_future,Unknown(255)},
             {fallback_source_list,setelement(3,Unknown(0),"abc")},
             {extra_header,setelement(2,E,<<H/binary,17>>)},
             {bad_header_type,setelement(2,E,[])},
             {short_header,setelement(2,E,<<"re-PCRE2">>)},
             {bad_title,setelement(2,E,
                <<"badtitle",Crc:32,Version,Unicode>>)},
             {bad_encoded_type,setelement(5,setelement(2,E,
                <<Title/binary,Crc:32,1,Unicode>>),ignored)},
             {bad_crc,setelement(2,E,
                <<Title/binary,(Crc bxor 1):32,1,Unicode>>)},
             {bad_long_crc,setelement(5,setelement(2,E,
                <<Title/binary,LongBadCrc:32,1,Unicode>>),LongEncoded)}],
    lists:foreach(fun({Name,P}) -> io:format("~w=~w~n",[Name,Try(P)]) end,Cases).
"#;

#[test]
fn regex_import_validates_headers_before_fallback_compilation() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("re-import-validation");
    let script = dir.join("probe.escript");
    std::fs::write(&script, IMPORT_VALIDATION_SRC).expect("write import validation probe");
    let otp = run_otp_escript(&otp_root, &script, &[]);
    for expected in [
        "original={match,[{0,3}]}",
        "unknown_zero={match,[{0,3}]}",
        "unknown_future={match,[{0,3}]}",
        "fallback_source_list=badarg",
        "extra_header={match,[{0,3}]}",
        "bad_header_type=badarg",
        "short_header=badarg",
        "bad_title=badarg",
        "bad_encoded_type=badarg",
        "bad_crc=badarg",
        "bad_long_crc=badarg",
    ] {
        assert!(otp.contains(expected), "OTP omitted {expected:?}: {otp}");
    }
    let dream = run_dream_escript(&otp_root, &script, &[]);
    assert_eq!(dream, otp);
}
