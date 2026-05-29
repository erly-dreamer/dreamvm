//! Behavioural tests for the v0.5 B4 time + unique_integer BIFs.
//!
//! - `convert_time_unit/3`: exact values pinned to OTP 28.3 (the rounding is
//!   deterministic, so we assert exact equality).
//! - `system_time/0,1`: a plausible-recent-value bound + unit-scaling sanity,
//!   since the exact value is wall-clock and nondeterministic.
//! - `unique_integer/0,1`: property assertions -- uniqueness, positivity under
//!   `[positive]`, strict monotonicity under `[monotonic]`.
//!
//! OTP 28.3 reference values (captured live):
//!   convert_time_unit(1, second, millisecond)      -> 1000
//!   convert_time_unit(1500, millisecond, second)   -> 1
//!   convert_time_unit(-1500, millisecond, second)  -> -2   (floor, not trunc)
//!   convert_time_unit(-1, second, nanosecond)      -> -1000000000
//!   convert_time_unit(999, microsecond, millisecond) -> 0
//!   convert_time_unit(1, second, native)           -> 1000000000
//!   convert_time_unit(1000000000, native, second)  -> 1

use std::collections::HashSet;

use dreamvm_bif_erlang::BifTable;
use dreamvm_error::Class;
use dreamvm_term::{Repr, Term};
use erly_symbols::Atom;

fn int(n: i64) -> Term {
    Term::from(n)
}

fn atom_term(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}

fn nil() -> Term {
    Term(Repr::Nil)
}

fn list(elems: Vec<Term>) -> Term {
    let mut acc = nil();
    for e in elems.into_iter().rev() {
        acc = Term(Repr::Cons(Box::new((e, acc))));
    }
    acc
}

fn call(table: &BifTable, func: &str, args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
    let bif_ref = table
        .lookup("erlang", func, args.len() as u32)
        .unwrap_or_else(|| panic!("erlang:{func}/{} not registered", args.len()));
    table.dispatch(bif_ref, args)
}

fn as_int(t: &Term) -> i64 {
    match &t.0 {
        Repr::Int(n) => *n,
        other => panic!("expected integer, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// convert_time_unit/3 -- exact OTP-pinned rounding
// ---------------------------------------------------------------------------

#[test]
fn convert_time_unit_matches_otp_pinned_values() {
    let t = BifTable::new();
    let cases: &[(i64, &str, &str, i64)] = &[
        (1, "second", "millisecond", 1000),
        (1500, "millisecond", "second", 1),
        (-1500, "millisecond", "second", -2), // floor, not truncate
        (-1, "second", "nanosecond", -1_000_000_000),
        (999, "microsecond", "millisecond", 0),
        (1, "second", "native", 1_000_000_000),
        (1_000_000_000, "native", "second", 1),
        (0, "second", "nanosecond", 0),
        (1, "second", "second", 1),
        (1, "perf_counter", "nanosecond", 1), // perf_counter == native == 1e9 Hz
    ];
    for (time, from, to, expected) in cases {
        let got = call(
            &t,
            "convert_time_unit",
            &[int(*time), atom_term(from), atom_term(to)],
        )
        .unwrap_or_else(|e| panic!("convert_time_unit({time},{from},{to}) errored: {e:?}"));
        assert_eq!(
            as_int(&got),
            *expected,
            "convert_time_unit({time}, {from}, {to}) -- OTP says {expected}, got {got:?}"
        );
    }
}

#[test]
fn convert_time_unit_floors_negatives() {
    // Property: for any from/to and negative Time, the result equals the
    // mathematical floor of Time * to/from. Spot-check a representative set.
    let t = BifTable::new();
    // -1 second -> millisecond is exactly -1000 (no rounding needed).
    assert_eq!(
        as_int(
            &call(
                &t,
                "convert_time_unit",
                &[int(-1), atom_term("second"), atom_term("millisecond")]
            )
            .unwrap()
        ),
        -1000
    );
    // -1 millisecond -> second floors -0.001 to -1.
    assert_eq!(
        as_int(
            &call(
                &t,
                "convert_time_unit",
                &[int(-1), atom_term("millisecond"), atom_term("second")]
            )
            .unwrap()
        ),
        -1
    );
}

#[test]
fn convert_time_unit_accepts_integer_hz() {
    // A positive integer is a custom frequency (Hz). 1000 Hz == millisecond.
    let t = BifTable::new();
    let got = call(
        &t,
        "convert_time_unit",
        &[int(1), atom_term("second"), int(1000)],
    )
    .unwrap();
    assert_eq!(as_int(&got), 1000, "1 second at 1000 Hz = 1000 ticks");
}

#[test]
fn convert_time_unit_rejects_bad_units() {
    let t = BifTable::new();
    // Unknown unit atom.
    assert_eq!(
        call(
            &t,
            "convert_time_unit",
            &[int(1), atom_term("fortnight"), atom_term("second")]
        )
        .unwrap_err()
        .class,
        Class::Error
    );
    // Non-positive integer Hz.
    assert!(
        call(
            &t,
            "convert_time_unit",
            &[int(1), int(0), atom_term("second")]
        )
        .is_err()
    );
    assert!(
        call(
            &t,
            "convert_time_unit",
            &[int(1), int(-5), atom_term("second")]
        )
        .is_err()
    );
    // Non-integer Time.
    assert!(
        call(
            &t,
            "convert_time_unit",
            &[atom_term("x"), atom_term("second"), atom_term("second")]
        )
        .is_err()
    );
}

// ---------------------------------------------------------------------------
// system_time/0,1 -- plausible recent value + unit scaling
// ---------------------------------------------------------------------------

#[test]
fn system_time_is_a_plausible_recent_value() {
    let t = BifTable::new();
    // 2020-01-01 and 2100-01-01 in seconds since the Unix epoch.
    let lower_s = 1_577_836_800i64;
    let upper_s = 4_102_444_800i64;

    let s = as_int(&call(&t, "system_time", &[atom_term("second")]).unwrap());
    assert!(
        (lower_s..upper_s).contains(&s),
        "system_time(second) = {s} not in a plausible 2020..2100 range"
    );

    // system_time/0 is native units == nanoseconds.
    let ns = as_int(&call(&t, "system_time", &[]).unwrap());
    assert!(
        (lower_s * 1_000_000_000..upper_s * 1_000_000_000).contains(&ns),
        "system_time/0 = {ns} ns not in plausible range"
    );
}

#[test]
fn system_time_unit_scaling_is_consistent() {
    let t = BifTable::new();
    // Read seconds then milliseconds; ms should be ~1000x the seconds value.
    // Allow a generous window since the two reads are not simultaneous.
    let s = as_int(&call(&t, "system_time", &[atom_term("second")]).unwrap());
    let ms = as_int(&call(&t, "system_time", &[atom_term("millisecond")]).unwrap());
    let ms_from_s = s * 1000;
    assert!(
        (ms - ms_from_s).abs() < 5_000,
        "system_time(millisecond)={ms} should be ~1000x system_time(second)*1000={ms_from_s}"
    );
}

#[test]
fn system_time_rejects_bad_unit() {
    let t = BifTable::new();
    assert!(call(&t, "system_time", &[atom_term("fortnight")]).is_err());
}

// ---------------------------------------------------------------------------
// time_offset/0,1
// ---------------------------------------------------------------------------

#[test]
fn time_offset_is_zero_in_all_units() {
    let t = BifTable::new();
    assert_eq!(as_int(&call(&t, "time_offset", &[]).unwrap()), 0);
    for unit in [
        "second",
        "millisecond",
        "microsecond",
        "nanosecond",
        "native",
    ] {
        assert_eq!(
            as_int(&call(&t, "time_offset", &[atom_term(unit)]).unwrap()),
            0,
            "time_offset({unit}) must be 0"
        );
    }
}

#[test]
fn time_offset_rejects_bad_unit() {
    let t = BifTable::new();
    assert!(call(&t, "time_offset", &[atom_term("bogus")]).is_err());
}

// ---------------------------------------------------------------------------
// unique_integer/0,1 -- uniqueness, positivity, monotonicity
// ---------------------------------------------------------------------------

#[test]
fn unique_integer_values_are_unique() {
    let t = BifTable::new();
    let mut seen = HashSet::new();
    for _ in 0..1000 {
        let v = as_int(&call(&t, "unique_integer", &[]).unwrap());
        assert!(seen.insert(v), "unique_integer/0 returned a duplicate: {v}");
    }
}

#[test]
fn unique_integer_positive_returns_positive() {
    let t = BifTable::new();
    for _ in 0..1000 {
        let v = as_int(&call(&t, "unique_integer", &[list(vec![atom_term("positive")])]).unwrap());
        assert!(
            v > 0,
            "unique_integer([positive]) returned non-positive: {v}"
        );
    }
}

#[test]
fn unique_integer_monotonic_is_strictly_increasing() {
    let t = BifTable::new();
    let mut prev = i64::MIN;
    for _ in 0..1000 {
        let v = as_int(&call(&t, "unique_integer", &[list(vec![atom_term("monotonic")])]).unwrap());
        assert!(
            v > prev,
            "unique_integer([monotonic]) not strictly increasing: {v} <= {prev}"
        );
        prev = v;
    }
}

#[test]
fn unique_integer_accepts_combined_and_repeated_modifiers() {
    let t = BifTable::new();
    // [positive, monotonic] and repeats must be accepted (OTP ignores repeats).
    assert!(
        call(
            &t,
            "unique_integer",
            &[list(vec![atom_term("positive"), atom_term("monotonic")])]
        )
        .is_ok()
    );
    assert!(
        call(
            &t,
            "unique_integer",
            &[list(vec![atom_term("monotonic"), atom_term("monotonic")])]
        )
        .is_ok()
    );
    assert!(call(&t, "unique_integer", &[nil()]).is_ok());
}

#[test]
fn unique_integer_rejects_bad_modifiers() {
    let t = BifTable::new();
    // Unknown modifier atom.
    assert!(call(&t, "unique_integer", &[list(vec![atom_term("bogus")])]).is_err());
    // Non-atom element.
    assert!(call(&t, "unique_integer", &[list(vec![int(1)])]).is_err());
    // Improper list.
    let improper = Term(Repr::Cons(Box::new((
        atom_term("positive"),
        atom_term("positive"),
    ))));
    assert!(call(&t, "unique_integer", &[improper]).is_err());
    // Not a list at all.
    assert!(call(&t, "unique_integer", &[atom_term("positive")]).is_err());
}
