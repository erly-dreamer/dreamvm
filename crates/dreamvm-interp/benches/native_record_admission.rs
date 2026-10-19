//! Fixed-work real-BEAM consumer for native-record construction and updates.

#![allow(missing_docs)]

use dreamvm_test_harness::{Harness, Term, parse_term_notation};

const FIXTURE: &str = "native_records";
const TINY: i64 = 1;
const STEADY: i64 = 4_096;
const _: () = assert!(cfg!(feature = "native-record-admission-buffer-reuse-bench"));
const _: () = assert!(!cfg!(feature = "test-observability"));

#[derive(Clone, Copy)]
enum Work {
    RegisterUpdate,
    LiteralUpdate,
    Create,
}

struct Row {
    name: &'static str,
    function: &'static str,
    iterations: i64,
    work: Work,
}

const ROWS: [Row; 6] = [
    Row {
        name: "register-tiny",
        function: "update_register_fixed",
        iterations: TINY,
        work: Work::RegisterUpdate,
    },
    Row {
        name: "register-steady",
        function: "update_register_fixed",
        iterations: STEADY,
        work: Work::RegisterUpdate,
    },
    Row {
        name: "literal-tiny",
        function: "update_literal_fixed",
        iterations: TINY,
        work: Work::LiteralUpdate,
    },
    Row {
        name: "literal-steady",
        function: "update_literal_fixed",
        iterations: STEADY,
        work: Work::LiteralUpdate,
    },
    Row {
        name: "create-tiny",
        function: "create_fixed",
        iterations: TINY,
        work: Work::Create,
    },
    Row {
        name: "create-steady",
        function: "create_fixed",
        iterations: STEADY,
        work: Work::Create,
    },
];

fn sum_to(iterations: i64) -> i64 {
    iterations * (iterations + 1) / 2
}

fn expected(row: &Row) -> Term {
    match row.work {
        Work::RegisterUpdate => Term::Tuple(vec![
            integer(0),
            integer(sum_to(row.iterations)),
            integer(1),
            integer(99),
        ]),
        Work::LiteralUpdate => Term::Tuple(vec![
            integer(0),
            integer(row.iterations),
            parse_term_notation("{f17_literal, [17, {nested, 29}]}")
                .expect("fixed record literal parses"),
            integer(99),
        ]),
        Work::Create => Term::Tuple(vec![integer(0), integer(sum_to(row.iterations))]),
    }
}

fn integer(value: i64) -> Term {
    if let Ok(value) = u8::try_from(value) {
        Term::SmallInteger(value)
    } else {
        Term::Integer(i32::try_from(value).expect("fixed work result fits an integer"))
    }
}

fn main() {
    let name = std::env::var("DREAM_F17_ROW")
        .expect("DREAM_F17_ROW selects one fixed native-record workload");
    let row = ROWS
        .iter()
        .find(|row| row.name == name)
        .unwrap_or_else(|| panic!("unknown DREAM_F17_ROW {name:?}"));

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("committed native_records fixture must load");
    harness
        .run_scheduled_etf(FIXTURE, row.function, &[integer(row.iterations)])
        .expect_value(expected(row));

    println!(
        "schema=dreamvm-perf-v1 workload=native-record-admission row={} iterations={} completed={} checked_result=ok",
        row.name, row.iterations, row.iterations
    );
    println!(
        "work_digest=native-record-admission:{}:{}:checked",
        row.name, row.iterations
    );
}
