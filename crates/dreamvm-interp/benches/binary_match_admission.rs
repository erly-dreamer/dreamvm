#![allow(missing_docs)]

use dreamvm_test_harness::{Harness, Term};

const CALLS: i32 = 65_536;
const MODULE: &str = "binary_match_admission";

struct Row {
    mode: &'static str,
    entry: &'static str,
    result: &'static str,
    digest: i32,
}

const ROWS: [Row; 4] = [
    Row {
        mode: "arith",
        entry: "run_arith",
        result: "7",
        digest: 458_752,
    },
    Row {
        mode: "bin_match",
        entry: "run_bin_match",
        result: "3",
        digest: 196_608,
    },
    Row {
        mode: "utf16",
        entry: "run_utf16",
        result: "{65,5,5}",
        digest: 6_881_280,
    },
    Row {
        mode: "ws_header",
        entry: "run_ws_header",
        result: "{0,0,0,0,1,<<2,3>>}",
        digest: 5_767_168,
    },
];

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(mode) = args.next() else {
        eprintln!("usage: binary_match_admission MODE\nmodes: arith, bin_match, utf16, ws_header");
        std::process::exit(2);
    };
    if args.next().is_some() {
        eprintln!("usage: binary_match_admission MODE\nmodes: arith, bin_match, utf16, ws_header");
        std::process::exit(2);
    }
    let Some(row) = ROWS.iter().find(|row| row.mode == mode) else {
        eprintln!("unknown mode {mode:?}\nmodes: arith, bin_match, utf16, ws_header");
        std::process::exit(2);
    };

    let mut harness = Harness::new();
    for fixture in ["arith", "bin_match", "bin_match_bits", MODULE] {
        harness
            .load_fixture(fixture)
            .unwrap_or_else(|error| panic!("{fixture}.beam must load: {error}"));
    }

    harness
        .call(MODULE, row.entry, &[])
        .expect_value(Term::Tuple(vec![
            Term::Integer(CALLS),
            Term::Integer(row.digest),
        ]));
    println!(
        "mode={} calls={} result={}\nwork_digest={}",
        row.mode, CALLS, row.result, row.digest
    );
}
