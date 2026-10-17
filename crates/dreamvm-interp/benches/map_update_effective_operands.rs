#![allow(missing_docs)]

use dreamvm_test_harness::{Harness, Term};
use erly_symbols::Atom;

const ITERATIONS: i32 = 8_192;
const MODULE: &str = "map_ops_test";
const ENTRY: &str = "map_update_effective_operands_fixed_work";
const MODES: &str = "literal-control, literal-values-16, runtime-smallint";

struct Row {
    mode: &'static str,
    digest: i32,
    base_entries: Option<u8>,
    result_map_size: Option<u8>,
}

const ROWS: [Row; 3] = [
    Row {
        mode: "literal-control",
        digest: 92_451_170,
        base_entries: None,
        result_map_size: None,
    },
    Row {
        mode: "literal-values-16",
        digest: 130_042_447,
        base_entries: Some(2),
        result_map_size: Some(18),
    },
    Row {
        mode: "runtime-smallint",
        digest: 105_211_109,
        base_entries: Some(2),
        result_map_size: Some(3),
    },
];

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(mode) = args.next() else {
        usage();
    };
    if args.next().is_some() {
        usage();
    }
    let Some(row) = ROWS.iter().find(|row| row.mode == mode) else {
        eprintln!("unknown row {mode:?}; expected one of: {MODES}");
        std::process::exit(2);
    };

    let mut harness = Harness::new();
    harness
        .load_fixture(MODULE)
        .unwrap_or_else(|error| panic!("{MODULE}.beam must load: {error}"));
    let row_atom = Atom::from_utf8(row.mode.as_bytes()).expect("row names are valid atoms");
    harness
        .call(MODULE, ENTRY, &[Term::Atom(row_atom)])
        .expect_value(Term::Tuple(vec![
            Term::Integer(ITERATIONS),
            Term::Integer(row.digest),
            metadata(row.base_entries),
            metadata(row.result_map_size),
        ]));

    println!(
        "schema=dreamvm-perf-v1 workload=map-update-effective-operands row={} iterations={} completed={} checked_result=ok base_entries={} result_map_size={}\nwork_digest=map-update-effective-operands:{}:{}:{}",
        row.mode,
        ITERATIONS,
        ITERATIONS,
        display_metadata(row.base_entries),
        display_metadata(row.result_map_size),
        row.mode,
        ITERATIONS,
        row.digest
    );
}

fn metadata(value: Option<u8>) -> Term {
    match value {
        Some(value) => Term::SmallInteger(value),
        None => Term::Atom(Atom::known("not_returned")),
    }
}

fn display_metadata(value: Option<u8>) -> String {
    value.map_or_else(|| "not_returned".to_owned(), |value| value.to_string())
}

fn usage() -> ! {
    eprintln!("usage: map_update_effective_operands MODE\nrows: {MODES}");
    std::process::exit(2);
}
