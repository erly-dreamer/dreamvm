//! Real fixed map BIFs, including canonical fault settlement, against OTP.
#![cfg(unix)]

#[path = "support/portable_terms.rs"]
mod portable_terms;

use dreamvm_test_harness::Harness;
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term;
use portable_terms::{integer, portable};
use std::process::Command;

fn atom(name: &str) -> Term {
    dreamvm_test_harness::parse_term_notation(name).unwrap()
}

// ETF map pair order is not semantic. These fixture maps have integer keys.
fn ordered_maps(term: &mut Term) {
    match term {
        Term::Map(pairs) => {
            for (_, value) in pairs.iter_mut() {
                ordered_maps(value);
            }
            pairs.sort_by_key(|(key, _)| portable_terms::small_integer(key).unwrap());
        }
        Term::Tuple(fields) => fields.iter_mut().for_each(ordered_maps),
        Term::List { elements, tail } => {
            elements.iter_mut().for_each(ordered_maps);
            ordered_maps(tail);
        }
        _ => {}
    }
}

#[test]
fn resident_hamt_queries_and_faults_match_pinned_otp() {
    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    otp.require_pinned_version().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    std::fs::write(
        scratch.path().join("map_ops_test.beam"),
        dreamvm_test_fixtures::fixture_bytes("map_ops_test"),
    )
    .unwrap();
    let eval = r#"
        jit = erlang:system_info(emu_flavor),
        M = maps:from_list([{N,N+100} || N <- lists:seq(0,63)]),
        Cases = [{is_map_key_result,[31,M]}, {is_map_key_result,[99,M]},
                 {is_map_key_result,[31,not_a_map]}, {map_get_result,[31,M]},
                 {map_get_result,[99,M]}, {map_get_result,[31,not_a_map]},
                 {is_map_key_guard,[31,M]}, {is_map_key_guard,[99,M]},
                 {is_map_key_guard,[31,not_a_map]}, {map_get_guard,[31,M,131]},
                 {map_get_guard,[99,M,131]}, {map_get_guard,[31,not_a_map,131]}],
        Rows = [apply(map_ops_test,F,A) || {F,A} <- Cases],
        io:format("MAP_QUERY_ORACLE:~s~n",[binary:encode_hex(term_to_binary(Rows))]), halt().
    "#;
    let output = Command::new("timeout")
        .args(["--signal=TERM", "--kill-after=5s", "25s"])
        .arg(otp.executable("erl").unwrap())
        .args([
            "+S",
            "2:2",
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-pa",
            ".",
            "-eval",
            eval,
        ])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "OTP: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let hex = stdout
        .lines()
        .find_map(|line| line.strip_prefix("MAP_QUERY_ORACLE:"))
        .unwrap();
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
        .collect::<Vec<_>>();
    let mut expected = erly_etf::decode_with_prefix(&bytes).unwrap();
    let map = Term::Map(
        (0..64)
            .map(|key| (integer(key), integer(key + 100)))
            .collect(),
    );
    let cases = [
        ("is_map_key_result", vec![integer(31), map.clone()]),
        ("is_map_key_result", vec![integer(99), map.clone()]),
        ("is_map_key_result", vec![integer(31), atom("not_a_map")]),
        ("map_get_result", vec![integer(31), map.clone()]),
        ("map_get_result", vec![integer(99), map.clone()]),
        ("map_get_result", vec![integer(31), atom("not_a_map")]),
        ("is_map_key_guard", vec![integer(31), map.clone()]),
        ("is_map_key_guard", vec![integer(99), map.clone()]),
        ("is_map_key_guard", vec![integer(31), atom("not_a_map")]),
        (
            "map_get_guard",
            vec![integer(31), map.clone(), integer(131)],
        ),
        ("map_get_guard", vec![integer(99), map, integer(131)]),
        (
            "map_get_guard",
            vec![integer(31), atom("not_a_map"), integer(131)],
        ),
    ];
    let mut harness = Harness::new();
    harness.load_fixture("map_ops_test").unwrap();
    let mut actual = Term::List {
        elements: cases
            .into_iter()
            .map(|(function, args)| {
                portable(
                    harness
                        .call("map_ops_test", function, &args)
                        .result
                        .unwrap_or_else(|error| panic!("{function}: {error}")),
                )
            })
            .collect(),
        tail: Box::new(Term::Nil),
    };
    ordered_maps(&mut expected);
    ordered_maps(&mut actual);
    assert_eq!(
        actual, expected,
        "values, reasons, original arguments and error-info frames"
    );
}
