//! Pinned OTP's internal binary parser returns `integer | big | badarg`.
//! The public `erlang:binary_to_integer` wrapper owns the big fallback.

mod support;

use support::{otp_root, run_dream_escript, run_otp_escript, tempdir};

const PROBE: &str = "#!/usr/bin/env escript\n\
    %%! -noshell\n\
    main(_) ->\n\
    \x20   Values = [\n\
    \x20       erts_internal:binary_to_integer(<<\"-3F\">>, 16),\n\
    \x20       erts_internal:binary_to_integer(<<\"123456789012345678X\">>, 10),\n\
    \x20       erts_internal:binary_to_integer(<<\"1X\">>, 10),\n\
    \x20       erts_internal:binary_to_integer(<<\"12\">>, 1),\n\
    \x20       erts_internal:binary_to_integer(not_binary, 10),\n\
    \x20       erts_internal:binary_to_integer(<<\"ZERO_PREFIX7\">>, 10)\n\
    \x20   ],\n\
    \x20   io:format(\"result=~0tp~n\", [Values]).\n";

fn result_line(output: &str) -> Option<&str> {
    output.lines().find(|line| line.starts_with("result="))
}

#[test]
fn dream_internal_binary_integer_protocol_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("erts-internal-binary-integer");
    let script = dir.join("probe.escript");
    let source = PROBE.replace("ZERO_PREFIX", &"0".repeat(700));
    std::fs::write(&script, source).expect("write binary integer BEAM probe");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let dream = run_dream_escript(&otp_root, &script, &[]);
    let expected = "result=[-63,big,badarg,badarg,badarg,7]";
    assert_eq!(
        result_line(&otp),
        Some(expected),
        "pinned OTP oracle drifted: {otp}"
    );
    assert_eq!(
        result_line(&dream),
        Some(expected),
        "DREAM changed the internal small-integer protocol: {dream}"
    );
}
