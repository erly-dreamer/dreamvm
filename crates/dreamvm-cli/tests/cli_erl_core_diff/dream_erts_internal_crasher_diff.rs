//! The pinned `erts_internal:crasher/6` BEAM body owns remote-spawn failure.
//! It reports the failure and exits with the caller-supplied reason.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, run_dream_escript, run_otp_escript, tempdir};

const PROBE: &str = "#!/usr/bin/env escript\n\
    %%! -noshell\n\
    main(_) ->\n\
    \x20   io:format(\"builtin=~p~n\", [erlang:is_builtin(erts_internal, crasher, 6)]),\n\
    \x20   io:format(\"empty=~0tp~n\", [run([])]),\n\
    \x20   io:format(\"options=~0tp~n\", [run([link])]).\n\
    run(Opts) ->\n\
    \x20   try erts_internal:crasher(test_node, test_mod, test_fun, [arg], Opts,\n\
    \x20                             probe_reason) of\n\
    \x20       Value -> {returned, Value}\n\
    \x20   catch Class:Reason -> {Class, Reason} end.\n";

fn result_lines(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter(|line| {
            line.starts_with("builtin=")
                || line.starts_with("empty=")
                || line.starts_with("options=")
        })
        .collect()
}

#[test]
fn dream_erts_internal_crasher_runs_pinned_beam_body() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("erts-internal-crasher");
    let script = dir.join("probe.escript");
    std::fs::write(&script, PROBE).expect("write crasher BEAM probe");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let expected = [
        "builtin=false",
        "empty={exit,probe_reason}",
        "options={exit,probe_reason}",
    ];
    assert_eq!(
        result_lines(&otp),
        expected,
        "pinned OTP oracle drifted: {otp}"
    );
    assert_eq!(
        result_lines(&dream),
        expected,
        "DREAM did not run the preloaded crasher clauses: {dream}"
    );
}
