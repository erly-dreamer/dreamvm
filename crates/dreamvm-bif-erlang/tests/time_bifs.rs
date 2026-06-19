//! Behavioural tests for the v0.5 B4 time + unique_integer BIFs.
//!
//! - `convert_time_unit/3`: exact values pinned to OTP 29.0.1 (the rounding is
//!   deterministic, so we assert exact equality). Includes the bignum cases --
//!   OTP returns the exact integer, bignum-promoting on overflow and accepting a
//!   bignum `Time`; DREAM must do the same rather than clamp to i64 (a silent
//!   BEAM-compat divergence the differential sweep caught and fixed).
//! - `system_time/0,1`: a plausible-recent-value bound + unit-scaling sanity,
//!   since the exact value is wall-clock and nondeterministic.
//! - `monotonic_time/1` + `time_offset/0,1`: property assertions, since the
//!   exact values are nondeterministic. Monotonic time never decreases across
//!   calls; `system_time ~= monotonic_time + time_offset` holds within a small
//!   window (OTP `erl_time_sup.c`: `erl_stime = erl_mtime + time_offset`);
//!   conversions stay self-consistent.
//! - `unique_integer/0,1`: property assertions -- uniqueness, positivity under
//!   `[positive]`, strict monotonicity under `[monotonic]`.
//! - `make_ref/0`: uniqueness across many calls and no panic at the 32-bit
//!   word boundary (refs are gen_server call tags / monitor refs, so a
//!   duplicate would be a correctness bug).
//!
//! OTP 29.0.1 reference values (captured live):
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
    table.dispatch(bif_ref, args).map(|br| match br {
        dreamvm_error::BifReturn::Term(t) => t,
        dreamvm_error::BifReturn::Trap(_) => {
            unreachable!(
                "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
            )
        }
        dreamvm_error::BifReturn::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    })
}

fn as_int(t: &Term) -> i64 {
    match t.view() {
        ReprView::Int(n) => n,
        // Nanosecond wall-clock timestamps (~1.78e18) exceed the narrow-Term
        // `i61` immediate range (2^60 ~= 1.15e18), so they are boxed `BigInt`s
        // -- exactly as OTP bignums them (its small max is i60 ~= 5.76e17).
        // Same integer value (ADR 0013).
        ReprView::BigInt(n) => num_traits::ToPrimitive::to_i64(n).expect("timestamp fits i64"),
        other => panic!("expected integer, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// convert_time_unit/3 -- exact OTP-pinned rounding
// ---------------------------------------------------------------------------

#[test]
fn convert_time_unit_matches_otp_pinned_values() {
    let t = BifTable::new();
    // Each row is pinned live against the mise.toml OTP (29.0.1). The negative
    // rows straddling the 1e9-ns/second boundary are the floor-vs-truncate
    // discriminators (Erlang `div` floors toward -inf for negative Time).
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
        // Negative-downscale floor boundary (ns -> second):
        (-1, "nanosecond", "second", -1),
        (-999_999_999, "nanosecond", "second", -1),
        (-1_000_000_000, "nanosecond", "second", -1),
        (-1_000_000_001, "nanosecond", "second", -2), // crosses the boundary -> -2
        // Custom integer-Hz units, positive and negative (truncate-toward-zero
        // on the intermediate, floored by the -(FU-1) adjustment on negatives):
        (3, "second", "second", 3),
        (10, "second", "millisecond", 10_000),
        (-10, "second", "millisecond", -10_000),
        (5, "nano_seconds", "micro_seconds", 0), // deprecated symbolic units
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

/// Render an integer term (small-int or bignum) to its decimal string, so the
/// bignum cases can assert exact equality without a lossy i64 cast.
fn int_to_string(t: &Term) -> String {
    match t.view() {
        ReprView::Int(n) => n.to_string(),
        ReprView::BigInt(n) => n.to_string(),
        other => panic!("expected integer, got {other:?}"),
    }
}

#[test]
fn convert_time_unit_returns_bignum_when_result_overflows_i64() {
    // OTP `convert_time_unit/3` is exact integer arithmetic: when the result
    // does not fit a machine word it returns a bignum. DREAM must do the same,
    // NOT silently clamp to i64::MAX (a silent BEAM-compat divergence -- the
    // result would be a wrong, smaller integer). Values pinned to OTP 29.0.1:
    //   convert_time_unit(9000000000000000000, second, nanosecond)
    //     => 9000000000000000000000000000
    //   convert_time_unit(-9000000000000000000, second, nanosecond)
    //     => -9000000000000000000000000000
    let t = BifTable::new();
    let got = call(
        &t,
        "convert_time_unit",
        &[
            int(9_000_000_000_000_000_000),
            atom_term("second"),
            atom_term("nanosecond"),
        ],
    )
    .expect("ctu(9e18, second, nanosecond) ok");
    assert_eq!(
        int_to_string(&got),
        "9000000000000000000000000000",
        "convert_time_unit must return the exact bignum, not a clamped i64"
    );
    let got_neg = call(
        &t,
        "convert_time_unit",
        &[
            int(-9_000_000_000_000_000_000),
            atom_term("second"),
            atom_term("nanosecond"),
        ],
    )
    .expect("ctu(-9e18, second, nanosecond) ok");
    assert_eq!(
        int_to_string(&got_neg),
        "-9000000000000000000000000000",
        "convert_time_unit must return the exact negative bignum"
    );
}

#[test]
fn convert_time_unit_accepts_bignum_time_argument() {
    // OTP accepts a `Time` larger than i64 (it is just an integer) and returns
    // the exact bignum result. DREAM must not badarg on it. Pinned to OTP
    // 29.0.1: convert_time_unit(10000000000000000000, second, nanosecond)
    //   => 10000000000000000000000000000.
    let t = BifTable::new();
    let big_time = Term::from(
        "10000000000000000000"
            .parse::<num_bigint::BigInt>()
            .expect("parse bignum"),
    );
    let got = call(
        &t,
        "convert_time_unit",
        &[big_time, atom_term("second"), atom_term("nanosecond")],
    )
    .expect("ctu(big, second, nanosecond) ok");
    assert_eq!(
        int_to_string(&got),
        "10000000000000000000000000000",
        "convert_time_unit must accept a bignum Time and return the exact bignum"
    );
}

#[test]
fn convert_time_unit_bignum_floors_negative_downscale() {
    // Negative downscale must still floor toward negative infinity even when the
    // intermediate product is a bignum. Pinned to OTP 29.0.1:
    //   convert_time_unit(-10000000000000000001, native, second) => -10000000001
    // (-1.0000000000000000001e19 ns floors to -10000000001 s, NOT -10000000000).
    let t = BifTable::new();
    let big_time = Term::from(
        "-10000000000000000001"
            .parse::<num_bigint::BigInt>()
            .expect("parse bignum"),
    );
    let got = call(
        &t,
        "convert_time_unit",
        &[big_time, atom_term("native"), atom_term("second")],
    )
    .expect("ctu(-big, native, second) ok");
    assert_eq!(
        int_to_string(&got),
        "-10000000001",
        "convert_time_unit must floor a negative bignum downscale toward -inf"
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
fn time_offset_is_a_large_wallclock_offset() {
    // DREAM is a no-time-warp node: the offset is fixed at the VM epoch and is
    // the wall-clock time at that point (monotonic starts near 0). It must be a
    // large positive POSIX-nanosecond value, NOT the old placeholder 0.
    let t = BifTable::new();
    // 2020-01-01 in nanoseconds since the Unix epoch -- a conservative lower
    // bound that any plausibly-recent boot exceeds.
    let lower_ns = 1_577_836_800i64 * 1_000_000_000;
    let off_native = as_int(&call(&t, "time_offset", &[]).unwrap());
    assert!(
        off_native > lower_ns,
        "time_offset/0 = {off_native} ns should be a large wall-clock offset (> {lower_ns})"
    );
    // time_offset/1 with native must agree with time_offset/0.
    let off_native_1 = as_int(&call(&t, "time_offset", &[atom_term("native")]).unwrap());
    assert_eq!(
        off_native, off_native_1,
        "time_offset/0 and time_offset(native) must agree"
    );
    // Unit scaling: the second-unit offset is the native offset / 1e9.
    let off_sec = as_int(&call(&t, "time_offset", &[atom_term("second")]).unwrap());
    assert_eq!(
        off_sec,
        off_native / 1_000_000_000,
        "time_offset(second) must be time_offset(native) floored to seconds"
    );
}

#[test]
fn time_offset_rejects_bad_unit() {
    let t = BifTable::new();
    assert!(call(&t, "time_offset", &[atom_term("bogus")]).is_err());
}

// ---------------------------------------------------------------------------
// monotonic_time/1 + the system_time ~= monotonic + offset invariant
// ---------------------------------------------------------------------------

#[test]
fn monotonic_time_never_decreases_across_calls() {
    // OTP guarantees monotonic time never moves backward. Read it many times in
    // sequence and assert each read is >= the previous (the prior wall-clock
    // backing could regress under an NTP step).
    let t = BifTable::new();
    let mut prev = as_int(&call(&t, "monotonic_time", &[atom_term("nanosecond")]).unwrap());
    for _ in 0..10_000 {
        let now = as_int(&call(&t, "monotonic_time", &[atom_term("nanosecond")]).unwrap());
        assert!(now >= prev, "monotonic_time went backward: {now} < {prev}");
        prev = now;
    }
}

#[test]
fn monotonic_time_unit_scaling_is_consistent() {
    let t = BifTable::new();
    let ns = as_int(&call(&t, "monotonic_time", &[atom_term("nanosecond")]).unwrap());
    let native = as_int(&call(&t, "monotonic_time", &[atom_term("native")]).unwrap());
    // native == nanosecond on a 64-bit host; the two reads are moments apart.
    assert!(
        (native - ns).abs() < 1_000_000_000,
        "monotonic_time(native)={native} and (nanosecond)={ns} should be ~equal"
    );
    // Millisecond reading is roughly nanoseconds / 1e6.
    let ms = as_int(&call(&t, "monotonic_time", &[atom_term("millisecond")]).unwrap());
    let ms_from_ns = ns / 1_000_000;
    assert!(
        (ms - ms_from_ns).abs() <= 1,
        "monotonic_time(millisecond)={ms} should be ~ nanosecond/1e6 = {ms_from_ns}"
    );
}

#[test]
fn monotonic_time_rejects_bad_unit() {
    let t = BifTable::new();
    assert!(call(&t, "monotonic_time", &[atom_term("fortnight")]).is_err());
}

#[test]
fn monotonic_time_0_is_registered_and_native_unit() {
    // erlang:monotonic_time/0 returns native time units, i.e. it is exactly
    // monotonic_time(native). Elixir's System.monotonic_time/0 dispatches here
    // and :telemetry uses it for span timing on the LiveView path. Read /0 and
    // /1(native) back-to-back: they must agree within the inter-call drift.
    let t = BifTable::new();
    let zero = as_int(&call(&t, "monotonic_time", &[]).unwrap());
    let native = as_int(&call(&t, "monotonic_time", &[atom_term("native")]).unwrap());
    assert!(
        native >= zero && native - zero < 1_000_000_000,
        "monotonic_time/0={zero} must equal monotonic_time(native)={native} \
         up to inter-call drift"
    );
}

#[test]
fn monotonic_time_0_never_decreases_across_calls() {
    // Same monotonicity guarantee as /1: backed by Instant, never moves back.
    let t = BifTable::new();
    let mut prev = as_int(&call(&t, "monotonic_time", &[]).unwrap());
    for _ in 0..1000 {
        let now = as_int(&call(&t, "monotonic_time", &[]).unwrap());
        assert!(
            now >= prev,
            "monotonic_time/0 went backward: {now} < {prev}"
        );
        prev = now;
    }
}

#[test]
fn system_time_approximates_monotonic_plus_offset() {
    // OTP invariant: system_time == monotonic_time + time_offset. DREAM keeps
    // system_time on the wall clock and monotonic on Instant, so the two sides
    // are not bit-identical, but they must agree within a small window (the
    // gap is only the wall-vs-monotonic drift between the two reads). Use a
    // 1-second tolerance, generous for sequential BIF calls.
    let t = BifTable::new();
    let mono = as_int(&call(&t, "monotonic_time", &[atom_term("nanosecond")]).unwrap());
    let offset = as_int(&call(&t, "time_offset", &[]).unwrap());
    let sys = as_int(&call(&t, "system_time", &[]).unwrap());
    let reconstructed = mono + offset;
    assert!(
        (sys - reconstructed).abs() < 1_000_000_000,
        "system_time={sys} should ~= monotonic({mono}) + offset({offset}) = {reconstructed}"
    );
}

// ---------------------------------------------------------------------------
// make_ref/0 -- uniqueness (gen_server call tags / monitor refs)
// ---------------------------------------------------------------------------

#[test]
fn make_ref_values_are_unique() {
    let t = BifTable::new();
    let mut seen = HashSet::new();
    for _ in 0..100_000 {
        let r = call(&t, "make_ref", &[]).expect("make_ref/0 must not error");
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
// universaltime_to_posixtime/1 + localtime_to_universaltime/1,2 range
// validation -- pinned to OTP 29.0.1 `erl_time_sup.c` `univ_to_seconds`
// (year >= 1600) and `local_to_univ` (year >= BASEYEAR 1902). Both reject
// any day past the real last-day-of-month (leap-aware), unlike a naive
// `day in 1..31` check. Captured live against the mise.toml-pinned OTP.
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

#[test]
fn localtime_to_universaltime_rejects_overflowing_day() {
    let t = BifTable::new();
    // OTP `local_to_univ` validates the real last-day-of-month before mktime.
    for (y, mo, d) in [(2023, 2, 29), (2023, 2, 31), (2024, 2, 30), (2023, 4, 31)] {
        let r = call(
            &t,
            "localtime_to_universaltime",
            &[datetime(y, mo, d, 0, 0, 0)],
        );
        assert!(
            r.is_err(),
            "localtime_to_universaltime({{{{{y},{mo},{d}}},...}}) must be badarg (OTP), got {r:?}"
        );
    }
}

#[test]
fn localtime_to_universaltime_rejects_year_below_1902() {
    let t = BifTable::new();
    // OTP `local_to_univ`: IN_RANGE(BASEYEAR=1902, year, INT_MAX-1).
    for y in [1600, 1901] {
        let r = call(
            &t,
            "localtime_to_universaltime",
            &[datetime(y, 1, 1, 0, 0, 0)],
        );
        assert!(r.is_err(), "l2u year {y} must be badarg (OTP, < 1902)");
    }
    // 1902 is the first accepted year.
    assert!(
        call(
            &t,
            "localtime_to_universaltime",
            &[datetime(1902, 1, 1, 0, 0, 0)]
        )
        .is_ok(),
        "l2u year 1902 must be ok"
    );
}

/// POSIX seconds for a `{{Y,Mo,D},{H,Mi,S}}` UTC tuple, via the
/// `universaltime_to_posixtime` BIF -- a convenient way to turn a datetime
/// result back into a comparable scalar for the DST-delta assertion.
fn utc_tuple_to_secs(t: &BifTable, dt: &Term) -> i64 {
    as_int(&call(t, "universaltime_to_posixtime", std::slice::from_ref(dt)).expect("u2p ok"))
}

#[test]
fn localtime_to_universaltime_2_forces_dst_hint() {
    // OTP `local_to_univ` forces the interpretation via `mktime(tm_isdst)`:
    // `true` reads the wall clock as DST (summer-time), `false` as standard
    // time, regardless of whether the date naturally falls in DST. So for the
    // SAME local wall clock, the `false` (standard) UTC instant is later than
    // the `true` (DST) instant by exactly the zone's DST delta -- and in a
    // zone without DST the two are equal (the hint is a no-op).
    //
    // This invariant is timezone-agnostic: it holds for whatever zone the test
    // process runs in (chrono::Local reads the host TZ). We assert the
    // relationship, not absolute values, so the test is not flaky across CI
    // timezones. Verified against OTP 29.0.1 in Europe/Berlin, America/New_York
    // (delta 3600s, true earlier than false) and UTC (delta 0).
    let t = BifTable::new();
    let wall = datetime(2023, 6, 15, 12, 0, 0);
    let on = call(
        &t,
        "localtime_to_universaltime",
        &[wall.clone(), atom_term("true")],
    )
    .expect("hint true ok");
    let off = call(
        &t,
        "localtime_to_universaltime",
        &[wall.clone(), atom_term("false")],
    )
    .expect("hint false ok");
    let on_secs = utc_tuple_to_secs(&t, &on);
    let off_secs = utc_tuple_to_secs(&t, &off);
    // DST offset is never behind standard time, so the forced-DST reading maps
    // to an earlier-or-equal UTC instant than the forced-standard reading.
    assert!(
        on_secs <= off_secs,
        "forced-DST UTC ({on_secs}) must be <= forced-standard UTC ({off_secs})"
    );
    // The gap is a whole number of seconds (a real DST delta, e.g. 3600), and
    // the natural-date hint (`undefined`) must coincide with one of the two
    // forced readings -- never some third value.
    let nat = call(
        &t,
        "localtime_to_universaltime",
        &[wall, atom_term("undefined")],
    )
    .expect("hint undefined ok");
    let nat_secs = utc_tuple_to_secs(&t, &nat);
    assert!(
        nat_secs == on_secs || nat_secs == off_secs,
        "undefined hint ({nat_secs}) must match the forced-DST ({on_secs}) or \
         forced-standard ({off_secs}) reading"
    );
}

#[test]
fn localtime_to_universaltime_2_dst_hint_atoms_match_otp() {
    let t = BifTable::new();
    let dt = datetime(2023, 6, 15, 12, 0, 0);
    // OTP `localtime_to_universaltime_2` accepts true | false | undefined.
    for hint in ["true", "false", "undefined"] {
        assert!(
            call(
                &t,
                "localtime_to_universaltime",
                &[dt.clone(), atom_term(hint)]
            )
            .is_ok(),
            "l2u/2 hint `{hint}` must be accepted (OTP)"
        );
    }
    // `unknown` is NOT an OTP hint atom -> badarg.
    assert!(
        call(
            &t,
            "localtime_to_universaltime",
            &[dt.clone(), atom_term("unknown")]
        )
        .is_err(),
        "l2u/2 hint `unknown` must be badarg (OTP accepts `undefined`, not `unknown`)"
    );
    // Any other atom -> badarg.
    assert!(
        call(
            &t,
            "localtime_to_universaltime",
            &[dt, atom_term("perhaps")]
        )
        .is_err(),
        "l2u/2 hint `perhaps` must be badarg"
    );
}
