//! Fixed real-BEAM consumer for the selected `is_boolean` guard.
#![allow(missing_docs)]

use dreamvm_test_harness::{Harness, Term};
use erly_symbols::Atom;

const SMALL_REPEATS: i64 = 64;
const FULL_REPEATS: i64 = 262_144;
#[derive(Clone, Copy)]
enum GuardValue {
    Atom(&'static str),
    Integer(u8),
}

const TRUE_VALUES: &[GuardValue] = &[GuardValue::Atom("true")];
const FALSE_VALUES: &[GuardValue] = &[GuardValue::Atom("false")];
const NONATOM_VALUES: &[GuardValue] = &[GuardValue::Integer(0)];
const MIXED_VALUES: &[GuardValue] = &[
    GuardValue::Atom("true"),
    GuardValue::Atom("false"),
    GuardValue::Integer(0),
];

fn term(value: GuardValue) -> Term {
    match value {
        GuardValue::Atom(name) => {
            Term::Atom(Atom::from_utf8(name.as_bytes()).expect("fixed atom name"))
        }
        GuardValue::Integer(value) => Term::SmallInteger(value),
    }
}

fn mixed_guard_passes(repeats: i64) -> i64 {
    (repeats / 3) * 2 + (repeats % 3).min(2)
}

fn integer(value: i64) -> Term {
    if let Ok(value) = u8::try_from(value) {
        Term::SmallInteger(value)
    } else {
        Term::Integer(i32::try_from(value).expect("fixed repeat count fits i32"))
    }
}

fn integer_value(term: &Term) -> i64 {
    match term {
        Term::SmallInteger(value) => i64::from(*value),
        Term::Integer(value) => i64::from(*value),
        other => panic!("guard loop result must be an integer, got {other:?}"),
    }
}

fn main() {
    let row = std::env::var("DREAM_F44_ROW")
        .expect("DREAM_F44_ROW selects one fixed boolean-guard workload");
    let (pattern, values, repeats, expected_guard_passes) = match row.as_str() {
        "tiny" => (
            "true,false,int0",
            MIXED_VALUES,
            SMALL_REPEATS,
            mixed_guard_passes(SMALL_REPEATS),
        ),
        "true-heavy" => ("true", TRUE_VALUES, FULL_REPEATS, FULL_REPEATS),
        "false-atom-heavy" => ("false", FALSE_VALUES, FULL_REPEATS, FULL_REPEATS),
        "nonatom-heavy" => ("int0", NONATOM_VALUES, FULL_REPEATS, 0),
        "mixed" => (
            "true,false,int0",
            MIXED_VALUES,
            FULL_REPEATS,
            mixed_guard_passes(FULL_REPEATS),
        ),
        _ => panic!("unknown DREAM_F44_ROW: {row}"),
    };

    let mut harness = Harness::new();
    harness
        .load_fixture("guards")
        .expect("pinned guards fixture must load");
    let values = Term::List {
        elements: values.iter().copied().map(term).collect(),
        tail: Box::new(Term::Nil),
    };
    let args = [values, integer(repeats)];
    let result = harness
        .run_scheduled_etf("guards", "boolean_guard_repeat", &args)
        .expect_ok();
    let result = dreamvm_etf::owned_to_etf(result)
        .expect("fixed guard count must be representable as ETF");
    let actual_guard_passes = integer_value(&result);
    assert_eq!(
        actual_guard_passes, expected_guard_passes,
        "row {row} must count exactly the boolean-valued inputs"
    );

    println!(
        "schema=dreamvm-perf-v1 workload=boolean-guard-short-circuit \
         row={row} pattern={pattern} guard_calls={repeats} \
         guard_passes={actual_guard_passes}"
    );
    println!(
        "work_digest=boolean-guard-short-circuit:v1:{row}:{pattern}:\
         {repeats}:{actual_guard_passes}"
    );
}
