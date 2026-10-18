//! Differential coverage for repeated ETF serialization of real captured closures.

#![allow(missing_docs)]

use std::fs;
use std::process::Command;

use dreamvm::Vm;
use dreamvm_test_fixtures::fixture_bytes;
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term;
use erly_symbols::Atom;

const FIXTURE: &str = "term_to_binary_fun_environment_test";
const ROWS: [&str; 5] = ["empty", "one", "eight", "thirtytwo", "sixtyfour"];
const REPETITIONS: i64 = 256;
const SEED: u8 = 10;

#[test]
fn repeated_fun_environment_serialization_matches_pinned_otp() {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    otp.require_pinned_version()
        .expect("OTP version must match the workspace pin");
    otp.require_canonical_beam().expect("oracle must be C BEAM");

    let directory = tempfile::tempdir().expect("temporary fixture directory");
    let beam_path = directory.path().join(format!("{FIXTURE}.beam"));
    let oracle_path = directory.path().join("otp-results.etf");
    fs::write(&beam_path, fixture_bytes(FIXTURE)).expect("write exact committed fixture");

    let eval = concat!(
        "[Beam,Output]=init:get_plain_arguments(),",
        "{ok,Bytes}=file:read_file(Beam),",
        "{module,term_to_binary_fun_environment_test}=",
        "code:load_binary(term_to_binary_fun_environment_test,Beam,Bytes),",
        "Rows=[",
        "term_to_binary_fun_environment_test:work(empty,10),",
        "term_to_binary_fun_environment_test:work(one,10),",
        "term_to_binary_fun_environment_test:work(eight,10),",
        "term_to_binary_fun_environment_test:work(thirtytwo,10),",
        "term_to_binary_fun_environment_test:work(sixtyfour,10)",
        "],",
        "ok=file:write_file(Output,term_to_binary(Rows)),",
        "halt(0)."
    );
    let erl = otp.executable("erl").expect("pinned erl");
    #[cfg(unix)]
    let mut command = {
        let mut command = Command::new("timeout");
        command.args(["--kill-after=5s", "20s"]).arg(erl);
        command
    };
    #[cfg(not(unix))]
    let mut command = Command::new(erl);
    let path = std::env::var_os("PATH").expect("PATH is required to start OTP helper tools");
    let oracle = command
        .env_clear()
        .env("PATH", path)
        .env("HOME", directory.path())
        .env("TMPDIR", directory.path())
        .env("LANG", "C")
        .env("LC_ALL", "C")
        .args([
            "+S",
            "2:2",
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-eval",
            eval,
            "-extra",
        ])
        .arg(&beam_path)
        .arg(&oracle_path)
        .current_dir(directory.path())
        .output()
        .expect("run pinned OTP oracle");
    assert!(
        oracle.status.success(),
        "pinned OTP rejected the committed fixture: {}",
        String::from_utf8_lossy(&oracle.stderr)
    );
    let oracle_term = erly_etf::decode_with_prefix(
        &fs::read(&oracle_path).expect("OTP must write its fixed-work results"),
    )
    .expect("OTP result file must contain one ETF term");
    let Term::List {
        elements: otp_rows,
        tail,
    } = &oracle_term
    else {
        panic!("OTP results must be a proper list");
    };
    assert_eq!(tail.as_ref(), &Term::Nil);
    assert_eq!(otp_rows.len(), ROWS.len());

    let mut vm = Vm::new();
    vm.load_bytes(fixture_bytes(FIXTURE))
        .expect("committed closure fixture must load");
    for (mode, otp_row) in ROWS.into_iter().zip(otp_rows) {
        let mode_atom = Atom::from_utf8(mode.as_bytes()).expect("row name is a valid atom");
        let dream_row = vm
            .run_scheduled_etf(
                FIXTURE,
                "work",
                &[Term::Atom(mode_atom), Term::SmallInteger(SEED)],
            )
            .map(dreamvm_etf::owned_to_etf)
            .unwrap_or_else(|error| panic!("DREAM work({mode}) failed: {error}"))
            .expect("DREAM fixed-work result must project to ETF");
        assert_row_matches_otp(mode, &dream_row, &otp_row);
    }
}

fn assert_row_matches_otp(mode: &str, dream: &Term, otp: &Term) {
    let captures = match mode {
        "empty" => 0,
        "one" => 1,
        "eight" => 8,
        "thirtytwo" => 32,
        "sixtyfour" => 64,
        _ => panic!("unregistered fixed row {mode:?}"),
    };
    let dream_fields = row_fields(dream);
    let otp_fields = row_fields(otp);
    assert_eq!(integer(&dream_fields[0]), REPETITIONS);
    assert_eq!(integer(&otp_fields[0]), REPETITIONS);
    assert_eq!(integer(&dream_fields[1]), captures as i64);
    assert_eq!(integer(&otp_fields[1]), captures as i64);

    for fields in [dream_fields, otp_fields] {
        let bytes_per_term = integer(&fields[2]);
        assert!(bytes_per_term > 0);
        assert_eq!(integer(&fields[3]), REPETITIONS * bytes_per_term);
        assert_eq!(integer(&fields[1]), captures as i64);
        assert_eq!(fields[4], &expected_value(captures));
        assert_fun_payload(&fields[5], captures);
    }

    assert_eq!(dream_fields[0], otp_fields[0]);
    assert_eq!(dream_fields[1], otp_fields[1]);
    assert_eq!(dream_fields[4], otp_fields[4]);
    assert_fun_metadata_except_creator_pid(&dream_fields[5], &otp_fields[5]);
}

fn row_fields(term: &Term) -> &[Term] {
    let Term::Tuple(fields) = term else {
        panic!("fixed-work result must be a tuple: {term:?}");
    };
    assert_eq!(fields.len(), 6);
    fields
}

fn integer(term: &Term) -> i64 {
    match term {
        Term::SmallInteger(value) => i64::from(*value),
        Term::Integer(value) => i64::from(*value),
        other => panic!("expected integer, got {other:?}"),
    }
}

fn expected_value(captures: usize) -> Term {
    match captures {
        0 => Term::Atom(Atom::from_utf8(b"no_captures").unwrap()),
        1 => Term::SmallInteger(SEED + 1),
        count => Term::Tuple(
            (1..=count)
                .map(|offset| Term::SmallInteger(SEED + offset as u8))
                .collect(),
        ),
    }
}

fn assert_fun_payload(term: &Term, captures: usize) {
    let Term::Binary(bytes) = term else {
        panic!("fixed-work result must carry the complete fun encoding");
    };
    let decoded = erly_etf::decode_with_prefix(bytes).expect("fun encoding must decode as ETF");
    let Term::NewFun(fun) = &decoded else {
        panic!("captured local fun must use NEW_FUN_EXT");
    };
    assert_eq!(fun.arity, 0);
    assert_eq!(fun.free_vars.len(), captures);
    assert_eq!(fun.num_free() as usize, captures);
    for expected in expected_environment(captures) {
        assert!(
            fun.free_vars.contains(&expected),
            "serialized fun must retain each expected captured value"
        );
    }
}

fn assert_fun_metadata_except_creator_pid(dream: &Term, otp: &Term) {
    let Term::Binary(dream_bytes) = dream else {
        panic!("DREAM result must include the encoded fun");
    };
    let Term::Binary(otp_bytes) = otp else {
        panic!("OTP result must include the encoded fun");
    };
    let dream_term = decoded_fun(dream_bytes);
    let otp_term = decoded_fun(otp_bytes);
    let Term::NewFun(dream) = &dream_term else {
        panic!("DREAM fun bytes must decode as NEW_FUN_EXT");
    };
    let Term::NewFun(otp) = &otp_term else {
        panic!("OTP fun bytes must decode as NEW_FUN_EXT");
    };

    assert_eq!(dream.arity, otp.arity);
    assert_eq!(dream.uniq, otp.uniq);
    assert_eq!(dream.index, otp.index);
    assert_eq!(dream.module, otp.module);
    assert_eq!(dream.old_index, otp.old_index);
    assert_eq!(dream.old_uniq, otp.old_uniq);
    assert_eq!(dream.free_vars, otp.free_vars);
    // The creator PID and encoded size are process-local and may differ
    // between OTP and DREAM; every other fun field remains comparable.
}

fn decoded_fun(bytes: &[u8]) -> Term {
    erly_etf::decode_with_prefix(bytes).expect("fun encoding must decode as ETF")
}

fn expected_environment(captures: usize) -> Vec<Term> {
    (1..=captures)
        .map(|offset| Term::SmallInteger(SEED + offset as u8))
        .collect()
}
