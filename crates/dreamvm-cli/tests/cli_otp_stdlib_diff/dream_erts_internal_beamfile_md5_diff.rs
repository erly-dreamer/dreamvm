//! Pinned BEAM bytes exercise the selected `beamfile_module_md5` digest
//! callback and the `beamfile_chunk` extraction results.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, run_dream_escript, run_otp_escript, tempdir};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main([Path]) ->
    {ok, Beam} = file:read_file(Path),
    Digest = erts_internal:beamfile_module_md5(Beam),
    io:format("md5=~s~n", [binary:encode_hex(Digest)]),
    io:format("invalid=~p~n", [erts_internal:beamfile_module_md5(<<"bad">>)]),
    Chunk = erts_internal:beamfile_chunk(Beam, "Code"),
    io:format("chunk=~s~n", [binary:encode_hex(Chunk)]),
    io:format("backing=~p~n", [binary:referenced_byte_size(Chunk)]),
    io:format("missing=~p~n", [erts_internal:beamfile_chunk(Beam, "Nope")]),
    io:format("invalid_chunk=~p~n",
              [erts_internal:beamfile_chunk(<<"bad">>, "Code")]),
    InvalidName = try erts_internal:beamfile_chunk(Beam, <<"Code">>)
                  catch error:badarg -> badarg end,
    io:format("invalid_name=~p~n", [InvalidName]).
"#;

fn result_lines(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter(|line| {
            [
                "md5=",
                "invalid=",
                "chunk=",
                "backing=",
                "missing=",
                "invalid_chunk=",
                "invalid_name=",
            ]
            .iter()
            .any(|prefix| line.starts_with(prefix))
        })
        .collect()
}

#[test]
fn dream_beamfile_md5_and_chunk_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("erts-internal-beamfile-md5");
    let script = dir.join("probe.escript");
    std::fs::write(&script, PROBE).expect("write module md5 BEAM probe");
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../dreamvm-test-support/fixtures/factorial.beam");
    let fixture = fixture.to_str().expect("fixture path is UTF-8");

    let otp = run_otp_escript(&otp_root, &script, &[fixture]);
    let dream = run_dream_escript(&otp_root, &script, &[fixture]);
    let expected = result_lines(&otp);
    assert_eq!(expected.len(), 7, "pinned OTP oracle was incomplete: {otp}");
    assert_eq!(
        expected[1], "invalid=undefined",
        "pinned OTP oracle drifted: {otp}"
    );
    let fixture_len = std::fs::metadata(fixture)
        .expect("committed BEAM fixture")
        .len();
    assert_eq!(
        expected[3],
        format!("backing={fixture_len}"),
        "pinned OTP oracle drifted: {otp}"
    );
    assert_eq!(
        expected[4], "missing=undefined",
        "pinned OTP oracle drifted: {otp}"
    );
    assert_eq!(
        expected[5], "invalid_chunk=undefined",
        "pinned OTP oracle drifted: {otp}"
    );
    assert_eq!(
        expected[6], "invalid_name=badarg",
        "pinned OTP oracle drifted: {otp}"
    );
    assert_eq!(
        result_lines(&dream),
        expected,
        "BEAM module digest or chunk result differs: {dream}"
    );
}
