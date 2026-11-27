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
//! The committed bytecode constructs every parametric match-spec source at
//! runtime. Both VMs execute the same main([]); source compiler throughput is
//! covered by the separate Erlang compiler and escript differentials.

#[allow(unused_imports)]
use crate::support;

// This match-spec runtime probe uses committed bytecode. Source-escript
// compilation is covered separately and would run Core/SSA before any row.
fn run_nesting_fixture(otp_root: &std::path::Path, dream: bool, entry: &str) -> String {
    let directory = support::tempdir("match-spec nesting-parity");
    std::fs::write(
        directory.join("ets_match_spec_nesting_probe.beam"),
        dreamvm_test_support::fixtures::fixture_bytes("ets_match_spec_nesting_probe"),
    )
    .expect("stage committed match-spec nesting bytecode");
    let binary = if dream {
        support::dream_bin()
    } else {
        support::tool_bin(otp_root, "erl")
    };
    let mut command = std::process::Command::new(binary);
    if dream {
        command.arg("erl");
    }
    // An ordinary child preserves the escript worker's default trap_exit=false;
    // calling main directly from init's eval process would change those rows.
    let eval = format!(
        "{{_Pid, Ref}} = spawn_monitor(fun() -> ets_match_spec_nesting_probe:{entry}([]) end), receive {{'DOWN', Ref, process, _, normal}} -> halt(0); {{'DOWN', Ref, process, _, Reason}} -> erlang:display({{ets_match_spec_nesting_probe_failed, Reason}}), halt(1) end."
    );
    let out = command
        .args(["-noshell", "-pa"])
        .arg(&directory)
        .args(["-eval", &eval])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("run committed match-spec nesting probe");
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success(),
        "{} match-spec nesting probe failed with {}:
{output}",
        if dream { "DREAM" } else { "OTP" },
        out.status,
    );
    output
}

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
    let Some(installation) = support::canonical_otp() else {
        return;
    };
    let otp_output = run_nesting_fixture(installation.root(), false, "main");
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

    let dream_output = run_nesting_fixture(installation.root(), true, "main");
    let dream = result_lines(&dream_output);
    assert_eq!(
        dream, otp,
        "DREAM match-spec nesting or validation diverged from pinned OTP:\n{dream_output}",
    );
}

#[test]
fn sparse_match_variables_rewrite_the_complete_execution_source_like_otp() {
    let Some(installation) = support::canonical_otp() else {
        return;
    };
    let otp = run_nesting_fixture(installation.root(), false, "sparse");
    let mut expected = vec![
        "sparse_24|{['$4294967296'],{ok,'$4294967296',[],[]},{ok,'$4294967296',[],[]}}".to_owned(),
        "sparse_25|{['$0'],{ok,'$0',[],[]},{ok,'$0',[],[]}}".to_owned(),
        "sparse_guard_24|[]".to_owned(),
        "sparse_guard_25|[yes]".to_owned(),
        "sparse_literal|[{'$0',['$025','$2147483648'],#{'$0' => '$1'}}]".to_owned(),
        "sparse_clauses|[{'$1','$0'}]".to_owned(),
        "sparse_readback|true".to_owned(),
        "sparse_trace|{ok,{'$0',['$025','$2147483648'],#{'$0' => '$1'}},[],[]}".to_owned(),
        "sparse_lint|{error,[{error,\"Variable $99 is unbound.\"}]}".to_owned(),
        "sparse_term_diagnostic|{error,[{error,\"{'$1',{const,'$0'}} is neither a function call, nor a tuple (tuples are written {{ ... }}).\"}]}".to_owned(),
        "sparse_map_key_literal|{[{value,'$4294967296'}],{ok,{value,'$4294967296'},[],[]}}".to_owned(),
        "sparse_map_key_rewritten|{['$0'],{ok,'$0',[],[]}}".to_owned(),
    ];
    let labels = (0..=300)
        .map(|label| format!("'${label}'"))
        .collect::<Vec<_>>()
        .join(",");
    expected.push(format!(
        "sparse_many_labels|{{[{{value,[{labels}]}}],{{ok,{{value,[{labels}]}},[],[]}}}}"
    ));
    assert_eq!(
        otp.lines().collect::<Vec<_>>(),
        expected,
        "pinned OTP sparse rewrite baseline changed: {otp}"
    );
    let dream = run_nesting_fixture(installation.root(), true, "sparse");
    assert_eq!(dream, otp, "complete sparse match-spec source diverged");
}

#[test]
fn match_spec_test_retains_arguments_and_results_through_apply_replay() {
    let Some(installation) = support::canonical_otp() else {
        return;
    };
    let otp = run_nesting_fixture(installation.root(), false, "apply_replay");
    let row = "{{ok,false,[],[]},{ok,[a,b,c],[],[]},{error,[{error,\"Match programs are not in a list.\"}]}}";
    let expected = [
        "direct",
        "external_fun",
        "variable_apply",
        "list_apply3",
        "list_apply2",
        "nested_apply3",
    ]
    .map(|name| format!("{name}|{row}"));
    assert_eq!(
        otp.lines().collect::<Vec<_>>(),
        expected,
        "pinned OTP match-spec apply baseline changed: {otp}",
    );
    let dream = run_nesting_fixture(installation.root(), true, "apply_replay");
    assert_eq!(
        dream, otp,
        "match-spec argument or result custody diverged through apply replay",
    );
}
