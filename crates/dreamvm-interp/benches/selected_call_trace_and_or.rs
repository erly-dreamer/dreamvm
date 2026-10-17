//! Fixed-work real-ETS consumer for selected match-spec And/Or evaluation.

use dreamvm_test_harness::{Harness, Term, parse_term_notation};

const FIXTURE: &str = "f52_match_spec_and_or";
const ROWS: i64 = 4096;
const REPEATS: i64 = 32;
const TOTAL_MATCHES: i64 = ROWS * REPEATS;

fn integer(value: i64) -> Term {
    parse_term_notation(&value.to_string()).expect("bounded workload integer parses")
}

fn main() {
    const _: () = assert!(cfg!(feature = "selected-call-trace-and-or-bench"));
    const _: () = assert!(!cfg!(feature = "test-observability"));

    let mode = std::env::args()
        .nth(1)
        .expect("pass exactly one mode: and, or, or control");
    let function = match mode.as_str() {
        "and" => "and_count",
        "or" => "or_count",
        "control" => "control_count",
        _ => panic!("unknown mode {mode:?}; expected and, or, or control"),
    };
    assert_eq!(
        std::env::args().count(),
        2,
        "pass exactly one mode: and, or, or control"
    );

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("load committed populated-ETS consumer fixture");
    let args = [integer(ROWS), integer(REPEATS)];
    let actual = harness
        .run_scheduled_etf(FIXTURE, function, &args)
        .result
        .unwrap_or_else(|error| panic!("{mode} selected ETS consumer failed: {error}"));
    assert_eq!(
        actual,
        integer(TOTAL_MATCHES),
        "every select_count result and the total are checked inside the BEAM fixture"
    );

    println!(
        "schema=dreamvm-perf-v1 workload=f52-match-spec-and-or mode={mode} rows={ROWS} scans={REPEATS} row_evaluations={TOTAL_MATCHES} checked_result=ok"
    );
    println!(
        "work_digest=f52-match-spec-and-or:{mode}:{ROWS}:{REPEATS}:{TOTAL_MATCHES}"
    );
}
