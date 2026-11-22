//! The pinned preloaded breakpoint/4 body invokes its private debugger NIF.
//! Without debugger support, that NIF raises undef before a resume wait.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, run_dream_escript, run_otp_escript, tempdir};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    io:format("builtin=~0tp~n",
              [[erlang:is_builtin(erts_internal, breakpoint, 4),
                erlang:is_builtin(erts_internal, notify_breakpoint_hit, 3)]]),
    Result = try erts_internal:breakpoint(probe, run, 0, 1) of
                 Value -> {returned, Value}
             catch error:undef:Stack ->
                 [{Module, Function, Args, _} | _] = Stack,
                 {undef, {Module, Function, length(Args)}}
             end,
    io:format("breakpoint=~0tp~n", [Result]).
"#;

fn result_lines(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter(|line| line.starts_with("builtin=") || line.starts_with("breakpoint="))
        .collect()
}

#[test]
fn dream_erts_internal_breakpoint_uses_pinned_beam_body() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("erts-internal-breakpoint");
    let script = dir.join("probe.escript");
    std::fs::write(&script, PROBE).expect("write breakpoint BEAM probe");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let expected = [
        "builtin=[false,true]",
        "breakpoint={undef,{erts_internal,notify_breakpoint_hit,3}}",
    ];
    assert_eq!(
        result_lines(&otp),
        expected,
        "pinned OTP oracle drifted: {otp}"
    );
    assert_eq!(
        result_lines(&dream),
        expected,
        "DREAM did not run the preloaded breakpoint/4 body: {dream}"
    );
}
