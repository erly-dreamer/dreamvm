//! The selected term-type BIF reads process-owned words through lexical views.

mod support;

use support::{otp_root, run_dream_escript, run_otp_escript, tempdir};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Large = maps:from_list([{I, I} || I <- lists:seq(1, 33)]),
    Values = [foo, 42, 1.0, [], [1], {a, b}, #{a => 1}, Large,
              <<"bin">>, fun erlang:self/0],
    io:format("types=~p~n", [[erts_internal:term_type(V) || V <- Values]]).
"#;

#[test]
fn dream_erts_internal_term_type_matches_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("erts-internal-term-type");
    let script = dir.join("probe.escript");
    std::fs::write(&script, PROBE).expect("write term-type BEAM probe");

    let otp = run_otp_escript(&otp_root, &script, &[]);
    let expected = "types=[atom,fixnum,hfloat,nil,list,tuple,flatmap,hashmap,heap_binary,export]";
    assert!(
        otp.lines().any(|line| line == expected),
        "pinned OTP oracle drifted: {otp}"
    );
    let dream = run_dream_escript(&otp_root, &script, &[]);
    assert!(
        dream.lines().any(|line| line == expected),
        "DREAM term-type result differs from pinned OTP: {dream}"
    );
}
