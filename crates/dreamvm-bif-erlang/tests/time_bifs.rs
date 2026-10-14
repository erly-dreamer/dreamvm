//! Direct tests for `make_ref` and calendar conversion.
//!
//! - `make_ref/0`: uniqueness across many calls and no panic at the 32-bit
//!   word boundary (refs are gen_server call tags / monitor refs, so a
//!   duplicate would be a correctness bug).
//!
use std::collections::HashSet;

use dreamvm_test_harness::Harness;
use erly_etf::Term;

fn new_harness() -> Harness {
    let mut harness = Harness::new();
    harness
        .load_fixture("fun_call_test")
        .expect("load real apply wrapper");
    harness
}

fn int(n: i64) -> Term {
    if let Ok(n) = u8::try_from(n) {
        Term::SmallInteger(n)
    } else if let Ok(n) = i32::try_from(n) {
        Term::Integer(n)
    } else {
        {
            let (sign, digits) = num_bigint::BigInt::from(n).to_bytes_le();
            Term::BigInt(erly_etf::BigInt {
                sign: if sign == num_bigint::Sign::Minus {
                    erly_etf::Sign::Negative
                } else {
                    erly_etf::Sign::Positive
                },
                digits,
            })
        }
    }
}
fn call(harness: &Harness, func: &str, args: &[Term]) -> Result<Term, ()> {
    let result = harness.call(
        "fun_call_test",
        "apply_local",
        &[
            Term::Export(erly_etf::Export {
                module: "erlang".parse().expect("module atom"),
                function: func.parse().expect("function atom"),
                arity: u8::try_from(args.len()).expect("BIF arity"),
            }),
            Term::List {
                elements: args.to_vec(),
                tail: Box::new(Term::Nil),
            },
        ],
    );
    if result.result.is_err() {
        let (class, _, reason, _) = result.expect_exception().into_parts();
        assert_eq!(class, dreamvm_error::Class::Error);
        let reason = dreamvm_etf::owned_to_etf(reason).expect("project reason");
        assert!(matches!(&reason, Term::Atom(atom) if atom.as_str()=="badarg"));
        Err(())
    } else {
        Ok(dreamvm_etf::owned_to_etf(result.expect_ok()).expect("project selected result"))
    }
}
fn as_int(term: &Term) -> i64 {
    match term {
        Term::SmallInteger(n) => i64::from(*n),
        Term::Integer(n) => i64::from(*n),
        Term::BigInt(n) => num_traits::ToPrimitive::to_i64(&num_bigint::BigInt::from_bytes_le(
            if n.sign == erly_etf::Sign::Negative {
                num_bigint::Sign::Minus
            } else {
                num_bigint::Sign::Plus
            },
            &n.digits,
        ))
        .expect("timestamp fits i64"),
        other => panic!("expected integer, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// make_ref/0 -- uniqueness (gen_server call tags / monitor refs)
// ---------------------------------------------------------------------------

#[test]
fn make_ref_values_are_unique() {
    // Keep one real scheduler and activated wrapper for the whole identity
    // sequence, so this probes one VM counter rather than rebuilding a VM
    // for every reference.
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut scheduler =
        dreamvm_sched::Scheduler::new(dreamvm_atom_table::AtomTable::default(), bifs)
            .expect("qualified test VM clock");
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("fun_call_test"))
        .expect("parse real apply wrapper");
    let module = dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
        .expect("lower real apply wrapper");
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate one exact wrapper owner");
    let function = scheduler
        .atom_table()
        .intern("apply_local")
        .expect("wrapper entry");
    let args = [
        Term::Export(erly_etf::Export {
            module: "erlang".parse().expect("module atom"),
            function: "make_ref".parse().expect("function atom"),
            arity: 0,
        }),
        Term::Nil,
    ];
    let mut seen = HashSet::new();
    for _ in 0..100_000 {
        let entry = scheduler
            .prepare_selected_direct_entry(function.clone(), &args)
            .expect("prepare exact reference call");
        let pid = scheduler.spawn_activated_module(
            module.clone(),
            entry,
            dreamvm_process::SpawnOpts::default(),
        );
        let reference = dreamvm_etf::owned_to_etf(
            scheduler
                .run_entry(&pid)
                .expect("make_ref/0 must not error"),
        )
        .expect("project actual reference result");
        let Term::Reference(identity) = &reference else {
            panic!("make_ref returned non-reference");
        };
        assert!(
            seen.insert(identity.clone()),
            "make_ref returned duplicate identity"
        );
    }
}

// ---------------------------------------------------------------------------
// universaltime_to_posixtime/1 range validation, pinned to OTP 29.0.5
// `erl_time_sup.c` `univ_to_seconds` (year >= 1600). It rejects days past the
// real last-day-of-month (leap-aware), unlike a naive `day in 1..31` check.
// Captured live against the mise.toml-pinned OTP.
// ---------------------------------------------------------------------------

/// `{{Y,Mo,D},{H,Mi,S}}` nested tuple, matching OTP's calendar datetime shape.
fn datetime(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64) -> Term {
    let date = Term::Tuple(vec![int(y), int(mo), int(d)]);
    let time = Term::Tuple(vec![int(h), int(mi), int(s)]);
    Term::Tuple(vec![date, time])
}

#[test]
fn universaltime_to_posixtime_rejects_overflowing_day() {
    let t = new_harness();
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
    let t = new_harness();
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
    let t = new_harness();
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
fn published_time_offset_getters_preserve_units_in_one_vm() {
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut scheduler =
        dreamvm_sched::Scheduler::new(dreamvm_atom_table::AtomTable::default(), bifs)
            .expect("qualified test VM clock");
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("fun_call_test"))
        .expect("parse real apply wrapper");
    let module = dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
        .expect("lower real apply wrapper");
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate original wrapper");
    let function = scheduler
        .atom_table()
        .intern("apply_local")
        .expect("wrapper entry");
    let mut invoke = |params: &[Term]| {
        let args = [
            Term::Export(erly_etf::Export {
                module: "erlang".parse().unwrap(),
                function: "time_offset".parse().unwrap(),
                arity: u8::try_from(params.len()).unwrap(),
            }),
            Term::List {
                elements: params.to_vec(),
                tail: Box::new(Term::Nil),
            },
        ];
        let entry = scheduler
            .prepare_selected_direct_entry(function.clone(), &args)
            .expect("prepare original offset call");
        let pid = scheduler.spawn_activated_module(
            module.clone(),
            entry,
            dreamvm_process::SpawnOpts::default(),
        );
        dreamvm_etf::owned_to_etf(scheduler.run_entry(&pid).expect("offset getter succeeds"))
            .expect("project actual offset result")
    };
    let offset = as_int(&invoke(&[]));
    for (unit, divisor) in [
        ("native", 1),
        ("nanosecond", 1),
        ("microsecond", 1000),
        ("millisecond", 1_000_000),
        ("second", 1_000_000_000),
    ] {
        assert_eq!(
            as_int(&invoke(&[Term::Atom(unit.parse().unwrap())])),
            offset.div_euclid(divisor)
        );
    }
    assert_eq!(as_int(&invoke(&[])), offset);
    let harness = new_harness();
    assert!(
        call(
            &harness,
            "time_offset",
            &[Term::Atom("invalid".parse().unwrap())]
        )
        .is_err()
    );
}
