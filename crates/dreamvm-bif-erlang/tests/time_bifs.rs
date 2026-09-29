//! Direct tests for `unique_integer`, `make_ref`, and calendar conversion.
//!
//! - `unique_integer/0,1`: uniqueness, positivity under
//!   `[positive]`, strict monotonicity under `[monotonic]`.
//! - `make_ref/0`: uniqueness across many calls and no panic at the 32-bit
//!   word boundary (refs are gen_server call tags / monitor refs, so a
//!   duplicate would be a correctness bug).
//!
use std::collections::HashSet;

#[path = "support/env_bif.rs"]
mod env_bif;

use dreamvm_bif_erlang::BifTable;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

fn int(n: i64) -> Term {
    Term::from(n)
}

fn atom_term(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}

fn nil() -> Term {
    Term::nil()
}

fn list(elems: Vec<Term>) -> Term {
    let mut acc = nil();
    for e in elems.into_iter().rev() {
        acc = Term::cons(e, acc);
    }
    acc
}

fn call(table: &BifTable, func: &str, args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
    let bif_ref = table
        .lookup("erlang", func, args.len() as u32)
        .unwrap_or_else(|| panic!("erlang:{func}/{} not registered", args.len()));
    table.dispatch(bif_ref, args).into_sync_result()
}

fn as_int(t: &Term) -> i64 {
    match t.view() {
        ReprView::Int(n) => n,
        // Some integer results exceed the narrow-Term `i61` immediate range.
        // The results covered here still fit in i64.
        ReprView::BigInt(n) => num_traits::ToPrimitive::to_i64(n).expect("timestamp fits i64"),
        other => panic!("expected integer, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// make_ref/0 -- uniqueness (gen_server call tags / monitor refs)
// ---------------------------------------------------------------------------

#[test]
fn make_ref_values_are_unique() {
    let mut env = env_bif::EnvBifHarness::new();
    let mut seen = HashSet::new();
    for _ in 0..100_000 {
        let r = env
            .call("erlang", "make_ref", 0, &[])
            .into_sync_result()
            .expect("make_ref/0 must not error");
        match r.view() {
            ReprView::Ref(rf) => {
                // The full ref identity (all id words) must be distinct. Render
                // it to a stable string for set membership.
                let key = format!("{rf:?}");
                assert!(
                    seen.insert(key),
                    "make_ref/0 returned a duplicate ref: {rf:?}"
                );
            }
            other => panic!("make_ref/0 returned a non-ref term: {other:?}"),
        }
    }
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
    let improper = Term::cons(atom_term("positive"), atom_term("positive"));
    assert!(call(&t, "unique_integer", &[improper]).is_err());
    // Not a list at all.
    assert!(call(&t, "unique_integer", &[atom_term("positive")]).is_err());
}

// ---------------------------------------------------------------------------
// universaltime_to_posixtime/1 range validation, pinned to OTP 29.0.5
// `erl_time_sup.c` `univ_to_seconds` (year >= 1600). It rejects days past the
// real last-day-of-month (leap-aware), unlike a naive `day in 1..31` check.
// Captured live against the mise.toml-pinned OTP.
// ---------------------------------------------------------------------------

/// `{{Y,Mo,D},{H,Mi,S}}` nested tuple, matching OTP's calendar datetime shape.
fn datetime(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64) -> Term {
    let date = Term::tuple(vec![int(y), int(mo), int(d)]);
    let time = Term::tuple(vec![int(h), int(mi), int(s)]);
    Term::tuple(vec![date, time])
}

#[test]
fn universaltime_to_posixtime_rejects_overflowing_day() {
    let t = BifTable::new();
    // OTP: each of these raises error:badarg because the day exceeds the real
    // last day of that month (Feb 31, Feb 30 on a leap year, Apr 31).
    for (y, mo, d) in [(2023, 2, 31), (2024, 2, 30), (2023, 4, 31), (2023, 6, 31)] {
        let r = call(
            &t,
            "universaltime_to_posixtime",
            &[datetime(y, mo, d, 0, 0, 0)],
        );
        assert!(
            r.is_err(),
            "universaltime_to_posixtime({{{{{y},{mo},{d}}},...}}) must be badarg (OTP), got {r:?}"
        );
    }
}

#[test]
fn universaltime_to_posixtime_accepts_valid_last_day() {
    let t = BifTable::new();
    // The real last day of each month must still convert.
    let cases: &[(i64, i64, i64, i64)] = &[
        (2023, 1, 31, 1675123200),
        (2023, 2, 28, 1677542400),
        (2024, 2, 29, 1709164800),
        (2023, 4, 30, 1682812800),
    ];
    for &(y, mo, d, expected) in cases {
        let got = call(
            &t,
            "universaltime_to_posixtime",
            &[datetime(y, mo, d, 0, 0, 0)],
        )
        .unwrap_or_else(|e| panic!("u2p({y}-{mo}-{d}) errored: {e:?}"));
        assert_eq!(as_int(&got), expected, "u2p({y}-{mo}-{d})");
    }
}

#[test]
fn universaltime_to_posixtime_rejects_year_below_1600() {
    let t = BifTable::new();
    // OTP `univ_to_seconds`: IN_RANGE(1600, year, INT_MAX-1).
    for y in [0, 1, 1599] {
        let r = call(
            &t,
            "universaltime_to_posixtime",
            &[datetime(y, 1, 1, 0, 0, 0)],
        );
        assert!(r.is_err(), "u2p year {y} must be badarg (OTP, < 1600)");
    }
    // 1600 is the first accepted year.
    let got = call(
        &t,
        "universaltime_to_posixtime",
        &[datetime(1600, 1, 1, 0, 0, 0)],
    )
    .expect("u2p year 1600 ok");
    assert_eq!(as_int(&got), -11676096000, "u2p year 1600");
}
