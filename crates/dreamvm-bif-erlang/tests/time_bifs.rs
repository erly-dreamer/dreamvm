//! Behavioural tests for the v0.5 B4 time + unique_integer BIFs.
//!
//! - `convert_time_unit/3`: exact values pinned to OTP 29.0.1 (the rounding is
//!   deterministic, so we assert exact equality).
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
