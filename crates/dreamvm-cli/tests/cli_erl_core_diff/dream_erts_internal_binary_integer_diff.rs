//! Pinned OTP's internal binary parser returns `integer | big | badarg`.
//! The public `erlang:binary_to_integer` wrapper owns the big fallback.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use std::time::Duration;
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

fn compact(output: &str) -> String {
    output
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .collect()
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

#[test]
fn rebuilt_integer_boxing_identity_matches_pinned_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let directory = tempdir("integer-boxing-identity");
    let module = "erts_internal_integer_oracle";
    let fixture = directory.join(format!("{module}.beam"));
    std::fs::write(
        &fixture,
        dreamvm_test_support::fixtures::fixture_bytes(module),
    )
    .expect("stage the committed integer fixture");
    let wall = Duration::from_secs(30);
    let mut reference = Command::new(otp.executable("erl").expect("pinned erl"));
    reference
        .args(["+S", "1:1", "-noshell", "-boot", "no_dot_erlang", "-pz"])
        .arg(&directory)
        .args([
            "-eval",
            &format!("io:format(\"~0p~n\", [{module}:identity()]), halt(0)."),
        ]);
    let oracle = support::run_bounded(reference, wall);
    assert!(
        !oracle.timed_out && oracle.status.success(),
        "pinned integer identity failed: {:?}, timeout: {}\n{}\n{}",
        oracle.status,
        oracle.timed_out,
        oracle.stdout,
        oracle.stderr
    );
    assert_eq!(
        compact(&oracle.stdout),
        concat!(
            "[{576460752303423487,true,true,true},",
            "{576460752303423488,true,true,false},",
            "{1152921504606846975,true,true,false},",
            "{1152921504606846976,true,true,false},",
            "{1208925819614629174706176,true,true,false},",
            "{-576460752303423488,true,true,true},",
            "{-576460752303423489,true,true,false},",
            "{-1152921504606846976,true,true,false}]",
        ),
        "pinned integer identity changed"
    );
    let mut command = Command::new(support::dream_bin());
    command
        .arg("run")
        .arg(&fixture)
        .arg(format!("{module}:identity/0"))
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("DREAMVM_SCHEDULERS", "1")
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    let dream = support::run_bounded(command, wall);
    assert!(
        !dream.timed_out && dream.status.success(),
        "DREAM integer identity failed: {:?}, timeout: {}\n{}\n{}",
        dream.status,
        dream.timed_out,
        dream.stdout,
        dream.stderr
    );
    // DREAM uses 61-bit signed `TAG_SMALL` (`[-2^60, 2^60 - 1]`) vs OTP's
    // 60-bit signed `TAG_IMMED1_SMALL` (`[-2^59, 2^59 - 1]`): values inside
    // `[-2^60, 2^60 - 1]` stay immediate (`same(A, B) == true`), while `2^60`
    // and `2^80` heap-box as distinct big integers (`same(A, B) == false`).
    assert_eq!(
        compact(&dream.stdout),
        concat!(
            "[{576460752303423487,true,true,true},",
            "{576460752303423488,true,true,true},",
            "{1152921504606846975,true,true,true},",
            "{1152921504606846976,true,true,false},",
            "{1208925819614629174706176,true,true,false},",
            "{-576460752303423488,true,true,true},",
            "{-576460752303423489,true,true,true},",
            "{-1152921504606846976,true,true,true}]",
        ),
        "DREAM 61-bit small/big integer boxing identity changed"
    );
}
