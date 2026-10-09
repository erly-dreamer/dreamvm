//! Match-spec compiler nesting differential against pinned OTP 29.0.5.
//!
//! OTP protects `dmc_expr` with a remaining-C-stack probe and permits its
//! excessive-nesting suites to either compile or raise `system_limit`. The OTP
//! trace suite applies the same rule to `erlang:trace_pattern/3`. DREAM's
//! selected compiler walks an explicit work stack and permits the same
//! moderate nesting as pinned OTP. Its expression resource bound is 4096
//! descents, independent of literal graphs and sibling expressions. Refusal
//! beyond that bound must be `system_limit` and must preserve an installed
//! trace pattern. The real probe exercises both moderate accepted sources and
//! a 5000-level guard through table and trace compilation. The
//! same probe pins OTP's distinct Call, Send, and Receive compiler permissions
//! before publication. Mixed-error rows pin OTP's validation order: table and
//! chunk arguments precede compilation, select-replace key preservation
//! precedes compilation, and trace source compilation precedes typed subject
//! validation without confusing legal MFA atoms for special subjects.
//!
//! An escript probe rather than a committed `.beam` fixture: the subject under
//! test is the runtime match-spec TERM each BIF compiles, not the bytecode
//! that builds it. The probe constructs specs of parametric depth at run time,
//! which a frozen fixture cannot express, and both VMs compile and execute the
//! same source through the same pinned toolchain, preserving the
//! differential's same-input contract.

mod support;

use dreamvm_test_toolchain::OtpInstallation;
use support::{run_dream_escript, run_otp_escript};

fn canonical_otp() -> Option<OtpInstallation> {
    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(error) if error.is_absent() => {
            eprintln!("SKIP: match-spec differential requires pinned OTP: {error}");
            return None;
        }
        Err(error) => panic!("pinned OTP discovery failed: {error}"),
    };
    otp.require_pinned_version()
        .expect("match-spec oracle must use the workspace OTP pin");
    otp.require_canonical_beam()
        .expect("match-spec oracle must be C BEAM");
    Some(otp)
}

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

outcome(Fun) ->
    try Fun() of
        _ -> compiled
    catch
        error:Reason -> Reason
    end.

nested_or(Depth) ->
    lists:foldl(
      fun(N, Acc) -> {'or', {'=:=', N, '$1'}, Acc} end,
      true,
      lists:seq(1, Depth)).

nested_lists(Depth, Leaf) ->
    lists:foldl(fun(_, Acc) -> [Acc] end,
                Leaf,
                lists:seq(1, Depth)).

const_key_spec(Key) ->
    [{{Key, '$1'}, [], [{{{const, Key}, '$1'}}]}].

const_mode_restore_spec() ->
    HeadKey = {42, '$1'},
    BodyKey = {{{const, 42}, '$1'}},
    Replacement = {BodyKey, '$2'},
    [{{HeadKey, '$2'}, [], [{Replacement}]}].

nested_const_reinterpret_spec() ->
    [{{42, '$1'}, [], [{{{const, {const, 42}}, '$1'}}]}].

print(Tag, Value) -> io:format("~s|~0p~n", [Tag, Value]).

main(_) ->
    Reasonable = [{{'$1', '_'}, [nested_or(100)], ['$_']}],
    Head = [{nested_lists(272, '_'), [], [true]}],
    Guard = [{{'$1', '_'}, [nested_or(160)], ['$_']}],
    Body = [{{'$1', '_'}, [], [nested_lists(272, true)]}],
    TraceReasonable = [{['$1'], [nested_or(100)], []}],
    GuardLimit = [{{'$1', '_'}, [nested_or(5000)], ['$_']}],
    TraceLimit = [{['$1'], [nested_or(5000)], []}],
    TraceExcessive = [{['$1'], [nested_or(160)], []}],
    CallAllowed = [{['$1'], [], [{message, {caller}}]}],
    ProcessDumpAllowed = [{'_', [], [{message, {process_dump}}]}],
    CallForbidden = [{['$1'], [], [{message, {caller, bad}}]}],
    SendAllowed = [{['$1', '_'], [], [{message, {process_dump}}]}],
    SendForbidden = [{['$1', '_'], [], [{message, {caller}}]}],
    ReceiveAllowed = [{'_', [], [{message, true}]}],
    ReceiveForbidden = [{'_', [], [{message, {process_dump}}]}],
    TraceMFA = {?MODULE, main, 1},
    EventNamedMFA = {'$event$', send, 0},
    InvalidMFA = {42, bad, 0},
    Missing = '$dream_missing_match_spec_table',
    DeepPattern = nested_lists(272, '_'),
    KeyChangeThenDeep = [
        {{key, '$1'}, [], [{{changed, '$1'}}]},
        {{key, '$1'}, [nested_or(160)], ['$_']}
    ],
    Table = ets:new(match_spec_nesting, [set]),

    print("reasonable", outcome(fun() -> ets:match_spec_compile(Reasonable) end)),
    print("head", outcome(fun() -> ets:match_spec_compile(Head) end)),
    print("guard", outcome(fun() -> ets:match_spec_compile(Guard) end)),
    print("body", outcome(fun() -> ets:match_spec_compile(Body) end)),
    print("select", outcome(fun() -> ets:select(Table, Guard) end)),
    print("select_replace", outcome(fun() -> ets:select_replace(Table, Guard) end)),
    print("missing_select", outcome(fun() -> ets:select(Missing, Guard) end)),
    print("missing_select3", outcome(fun() -> ets:select(Missing, Guard, 1) end)),
    print("missing_select_reverse",
          outcome(fun() -> ets:select_reverse(Missing, Guard) end)),
    print("missing_select_reverse3",
          outcome(fun() -> ets:select_reverse(Missing, Guard, 1) end)),
    print("missing_select_delete",
          outcome(fun() -> ets:select_delete(Missing, Guard) end)),
    print("missing_select_count",
          outcome(fun() -> ets:select_count(Missing, Guard) end)),
    print("missing_match_delete",
          outcome(fun() -> ets:match_delete(Missing, DeepPattern) end)),
    print("missing_match", outcome(fun() -> ets:match(Missing, DeepPattern) end)),
    print("missing_match3",
          outcome(fun() -> ets:match(Missing, DeepPattern, 1) end)),
    print("missing_match_object",
          outcome(fun() -> ets:match_object(Missing, DeepPattern) end)),
    print("missing_match_object3",
          outcome(fun() -> ets:match_object(Missing, DeepPattern, 1) end)),
    print("bad_limit_select3", outcome(fun() -> ets:select(Table, Guard, 0) end)),
    print("bad_limit_select_reverse3",
          outcome(fun() -> ets:select_reverse(Table, Guard, 0) end)),
    print("bad_limit_match3",
          outcome(fun() -> ets:match(Table, DeepPattern, 0) end)),
    print("bad_limit_match_object3",
          outcome(fun() -> ets:match_object(Table, DeepPattern, 0) end)),
    print("replace_const_scalar",
          outcome(fun() -> ets:select_replace(Table, const_key_spec(42)) end)),
    print("replace_const_atom",
          outcome(fun() -> ets:select_replace(Table, const_key_spec(key)) end)),
    print("replace_const_binary",
          outcome(fun() -> ets:select_replace(Table, const_key_spec(<<1,2>>)) end)),
    print("replace_const_bitstring",
          outcome(fun() -> ets:select_replace(Table, const_key_spec(<<5:3>>)) end)),
    print("replace_const_nil",
          outcome(fun() -> ets:select_replace(Table, const_key_spec([])) end)),
    print("replace_const_list",
          outcome(fun() -> ets:select_replace(Table, const_key_spec([a,b])) end)),
    print("replace_const_improper_list",
          outcome(fun() -> ets:select_replace(Table, const_key_spec([a|b])) end)),
    print("replace_const_tuple",
          outcome(fun() -> ets:select_replace(Table, const_key_spec({a,1})) end)),
    print("replace_const_nested_literal",
          outcome(fun() -> ets:select_replace(Table, const_key_spec({const,42})) end)),
    print("replace_const_map",
          outcome(fun() -> ets:select_replace(Table, const_key_spec(#{a => 1})) end)),
    print("replace_const_nested_reinterpret",
          outcome(fun() -> ets:select_replace(Table, nested_const_reinterpret_spec()) end)),
    print("replace_const_mode_restored",
          outcome(fun() -> ets:select_replace(Table, const_mode_restore_spec()) end)),
    print("replace_key_before_deep",
          outcome(fun() -> ets:select_replace(Table, KeyChangeThenDeep) end)),
    print("recovery", outcome(fun() -> ets:match_spec_compile(Reasonable) end)),
    print("match_test_trace", erlang:match_spec_test([a], [{['_'], [], []}], trace)),
    print("match_test_table", erlang:match_spec_test(a, [{'_', [], [true]}], table)),
    print("match_test_no_match", erlang:match_spec_test(a, [{b, [], [true]}], table)),
    print("match_test_bad_type", outcome(fun() -> erlang:match_spec_test(a, [], bogus) end)),
    print("match_test_diagnostic",
          erlang:match_spec_test(a, [{'_', [{'bad fun', {a,1}}], [true]}], table)),
    TcBefore = erlang:match_spec_test([a], [{['_'], [], [{message, {get_tcw}}]}], trace),
    SeqBefore = seq_trace:get_token(),
    SetTcw = erlang:match_spec_test([a], [{['_'], [], [{message, {set_tcw, 123}}]}], trace),
    SetSeq = erlang:match_spec_test([a],
                                    [{['_'], [], [{message, {set_seq_token, label, 42}}]}],
                                    trace),
    TcAfter = erlang:match_spec_test([a], [{['_'], [], [{message, {get_tcw}}]}], trace),
    SeqAfter = seq_trace:get_token(),
    print("match_test_fake_actions",
          {TcBefore, SetTcw, SetSeq, TcAfter, SeqBefore, SeqAfter}),
    print("match_test_graph",
          erlang:match_spec_test({{a,1}, [x,{y,<<1,2>>}]},
                                 [{{'$1','$2'}, [], [{{'$2','$1', #{key => '$1'}}}]}],
                                 table)),
    print("trace_reasonable",
          outcome(fun() -> erlang:trace_pattern(TraceMFA, TraceReasonable, []) end)),
    TraceBefore = erlang:trace_info(TraceMFA, match_spec),
    print("trace_excessive",
          outcome(fun() -> erlang:trace_pattern(TraceMFA, TraceExcessive, []) end)),
    TraceAfter = erlang:trace_info(TraceMFA, match_spec),
    print("trace_preserved", TraceBefore =:= TraceAfter),
    print("guard_limit", outcome(fun() -> ets:match_spec_compile(GuardLimit) end)),
    print("trace_limit",
          outcome(fun() -> erlang:trace_pattern(TraceMFA, TraceLimit, []) end)),
    print("trace_limit_preserved", erlang:trace_info(TraceMFA, match_spec) =:= TraceAfter),
    print("trace_recovery",
          outcome(fun() -> erlang:trace_pattern(TraceMFA, TraceReasonable, []) end)),
    print("call_allowed",
          outcome(fun() -> erlang:trace_pattern(TraceMFA, CallAllowed, []) end)),
    CallBefore = erlang:trace_info(TraceMFA, match_spec),
    print("call_forbidden",
          outcome(fun() -> erlang:trace_pattern(TraceMFA, CallForbidden, []) end)),
    CallAfter = erlang:trace_info(TraceMFA, match_spec),
    print("call_preserved", CallBefore =:= CallAfter),
    print("on_load_allowed",
          outcome(fun() -> erlang:trace_pattern(on_load, CallAllowed, []) end)),
    print("event_named_mfa_call",
          outcome(fun() -> erlang:trace_pattern(EventNamedMFA, CallAllowed, []) end)),
    erlang:trace_pattern(send, false, []),
    EventBefore = erlang:trace_info(send, match_spec),
    print("event_named_mfa_publish",
          outcome(fun() ->
              erlang:trace_pattern(EventNamedMFA, ProcessDumpAllowed, [])
          end)),
    EventAfter = erlang:trace_info(send, match_spec),
    print("event_named_mfa_preserved", EventBefore =:= EventAfter),
    print("invalid_mfa_deep",
          outcome(fun() -> erlang:trace_pattern(InvalidMFA, TraceExcessive, []) end)),
    print("send_allowed",
          outcome(fun() -> erlang:trace_pattern(send, SendAllowed, []) end)),
    SendBefore = erlang:trace_info(send, match_spec),
    print("send_forbidden",
          outcome(fun() -> erlang:trace_pattern(send, SendForbidden, []) end)),
    SendAfter = erlang:trace_info(send, match_spec),
    print("send_preserved", SendBefore =:= SendAfter),
    print("receive_allowed",
          outcome(fun() -> erlang:trace_pattern('receive', ReceiveAllowed, []) end)),
    ReceiveBefore = erlang:trace_info('receive', match_spec),
    print("receive_forbidden",
          outcome(fun() -> erlang:trace_pattern('receive', ReceiveForbidden, []) end)),
    ReceiveAfter = erlang:trace_info('receive', match_spec),
    print("receive_preserved", ReceiveBefore =:= ReceiveAfter),
    halt(0).
"#;

fn result_lines(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter(|line| {
            line.split_once('|').is_some_and(|(tag, _)| {
                matches!(
                    tag,
                    "reasonable"
                        | "head"
                        | "guard"
                        | "body"
                        | "select"
                        | "select_replace"
                        | "missing_select"
                        | "missing_select3"
                        | "missing_select_reverse"
                        | "missing_select_reverse3"
                        | "missing_select_delete"
                        | "missing_select_count"
                        | "missing_match_delete"
                        | "missing_match"
                        | "missing_match3"
                        | "missing_match_object"
                        | "missing_match_object3"
                        | "bad_limit_select3"
                        | "bad_limit_select_reverse3"
                        | "bad_limit_match3"
                        | "bad_limit_match_object3"
                        | "replace_const_scalar"
                        | "replace_const_atom"
                        | "replace_const_binary"
                        | "replace_const_bitstring"
                        | "replace_const_nil"
                        | "replace_const_list"
                        | "replace_const_improper_list"
                        | "replace_const_tuple"
                        | "replace_const_nested_literal"
                        | "replace_const_map"
                        | "replace_const_nested_reinterpret"
                        | "replace_const_mode_restored"
                        | "replace_key_before_deep"
                        | "recovery"
                        | "match_test_trace"
                        | "match_test_table"
                        | "match_test_no_match"
                        | "match_test_bad_type"
                        | "match_test_diagnostic"
                        | "match_test_fake_actions"
                        | "match_test_graph"
                        | "trace_reasonable"
                        | "trace_excessive"
                        | "trace_preserved"
                        | "guard_limit"
                        | "trace_limit"
                        | "trace_limit_preserved"
                        | "trace_recovery"
                        | "call_allowed"
                        | "call_forbidden"
                        | "call_preserved"
                        | "on_load_allowed"
                        | "event_named_mfa_call"
                        | "event_named_mfa_publish"
                        | "event_named_mfa_preserved"
                        | "invalid_mfa_deep"
                        | "send_allowed"
                        | "send_forbidden"
                        | "send_preserved"
                        | "receive_allowed"
                        | "receive_forbidden"
                        | "receive_preserved"
                )
            })
        })
        .collect()
}

#[test]
fn match_spec_nesting_is_bounded_with_otp_error_semantics() {
    let Some(installation) = canonical_otp() else {
        return;
    };
    let script = support::executable_tempfile("ets-match-spec-nesting", ".escript", PROBE);

    let otp_output = run_otp_escript(installation.root(), &script, &[]);
    let otp = result_lines(&otp_output);
    assert_eq!(
        otp,
        vec![
            "reasonable|compiled",
            "head|compiled",
            "guard|compiled",
            "body|compiled",
            "select|compiled",
            "select_replace|compiled",
            "missing_select|badarg",
            "missing_select3|badarg",
            "missing_select_reverse|badarg",
            "missing_select_reverse3|badarg",
            "missing_select_delete|badarg",
            "missing_select_count|badarg",
            "missing_match_delete|badarg",
            "missing_match|badarg",
            "missing_match3|badarg",
            "missing_match_object|badarg",
            "missing_match_object3|badarg",
            "bad_limit_select3|badarg",
            "bad_limit_select_reverse3|badarg",
            "bad_limit_match3|badarg",
            "bad_limit_match_object3|badarg",
            "replace_const_scalar|compiled",
            "replace_const_atom|compiled",
            "replace_const_binary|compiled",
            "replace_const_bitstring|compiled",
            "replace_const_nil|compiled",
            "replace_const_list|compiled",
            "replace_const_improper_list|compiled",
            "replace_const_tuple|compiled",
            "replace_const_nested_literal|compiled",
            "replace_const_map|badarg",
            "replace_const_nested_reinterpret|badarg",
            "replace_const_mode_restored|compiled",
            "replace_key_before_deep|badarg",
            "recovery|compiled",
            "match_test_trace|{ok,true,[],[]}",
            "match_test_table|{ok,true,[],[]}",
            "match_test_no_match|{ok,false,[],[]}",
            "match_test_bad_type|badarg",
            "match_test_diagnostic|{error,[{error,\"Function 'bad fun'/1 does_not_exist.\"}]}",
            "match_test_fake_actions|{{ok,0,[],[]},{ok,0,[],[]},{ok,[],[],[]},{ok,0,[],[]},[],[]}",
            "match_test_graph|{ok,{[x,{y,<<1,2>>}],{a,1},#{key => {a,1}}},[],[]}",
            "trace_reasonable|compiled",
            "trace_excessive|compiled",
            "trace_preserved|false",
            "guard_limit|system_limit",
            "trace_limit|system_limit",
            "trace_limit_preserved|true",
            "trace_recovery|compiled",
            "call_allowed|compiled",
            "call_forbidden|badarg",
            "call_preserved|true",
            "on_load_allowed|compiled",
            "event_named_mfa_call|compiled",
            "event_named_mfa_publish|compiled",
            "event_named_mfa_preserved|true",
            "invalid_mfa_deep|badarg",
            "send_allowed|compiled",
            "send_forbidden|badarg",
            "send_preserved|true",
            "receive_allowed|compiled",
            "receive_forbidden|badarg",
            "receive_preserved|true",
        ],
        "pinned OTP nesting baseline changed:\n{otp_output}",
    );

    let dream_output = run_dream_escript(installation.root(), &script, &[]);
    let dream = result_lines(&dream_output);
    assert_eq!(
        dream, otp,
        "DREAM match-spec nesting or validation diverged from pinned OTP:\n{dream_output}",
    );
}
