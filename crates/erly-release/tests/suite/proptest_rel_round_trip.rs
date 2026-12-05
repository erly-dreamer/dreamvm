//! Property tests: `from_rel_term(rel_spec_to_term(spec)) == Ok(original)`.
//!
//! Generates arbitrary `RelSpec` values, converts them to the `Term` shape the
//! parser would consume, parses back through `from_rel_term`, and asserts
//! structural equality.
//!
//! All four `RelApplication` wire forms are exercised by the generator.
//! The property does NOT test tarball round-trips (we do not serialise tarballs;
//! that is out of scope per the spec doc).

use erly_etf::Term;
use erly_release::{ApplicationStartType, RelApplication, RelSpec, RelWarning, from_rel_term};
use erly_symbols::Atom;
use proptest::prelude::*;

// ---------------------------------------------------------------------------
// Term builders (mirrors rel.rs logic in reverse)
// ---------------------------------------------------------------------------

fn atom_t(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
}

/// Byte-oriented charlist builder: maps each UTF-8 byte of `s` to a
/// `SmallInteger`, so it produces an Erlang string only for ASCII inputs.
/// The generated release fields are ASCII.
fn string_t(s: &str) -> Term {
    if s.is_empty() {
        return Term::Nil;
    }
    Term::List {
        elements: s.bytes().map(Term::SmallInteger).collect(),
        tail: Box::new(Term::Nil),
    }
}

fn list_t(items: Vec<Term>) -> Term {
    if items.is_empty() {
        return Term::Nil;
    }
    Term::List {
        elements: items,
        tail: Box::new(Term::Nil),
    }
}

fn start_type_atom(t: ApplicationStartType) -> &'static str {
    match t {
        ApplicationStartType::Permanent => "permanent",
        ApplicationStartType::Transient => "transient",
        ApplicationStartType::Temporary => "temporary",
        ApplicationStartType::Load => "load",
        ApplicationStartType::None => "none",
    }
}

fn rel_application_to_term(app: &RelApplication) -> Term {
    let name_t = Term::Atom(app.name.clone());
    let vsn_t = string_t(&app.vsn);
    let type_t = atom_t(start_type_atom(app.start_type));
    let inc_t = list_t(
        app.included_apps
            .iter()
            .flatten()
            .map(|a| Term::Atom(a.clone()))
            .collect(),
    );

    let is_default_type = app.start_type == ApplicationStartType::Permanent;
    let has_inc_list = app.included_apps.is_some();

    match (is_default_type, has_inc_list) {
        (true, false) => Term::Tuple(vec![name_t, vsn_t]),
        (false, false) => Term::Tuple(vec![name_t, vsn_t, type_t]),
        (true, true) => Term::Tuple(vec![name_t, vsn_t, inc_t]),
        (false, true) => Term::Tuple(vec![name_t, vsn_t, type_t, inc_t]),
    }
}

fn rel_spec_to_term(spec: &RelSpec) -> Term {
    let apps_list = list_t(
        spec.applications
            .iter()
            .map(rel_application_to_term)
            .collect(),
    );

    Term::Tuple(vec![
        atom_t("release"),
        Term::Tuple(vec![string_t(&spec.name), string_t(&spec.vsn)]),
        Term::Tuple(vec![atom_t("erts"), string_t(&spec.erts_vsn)]),
        apps_list,
    ])
}

// ---------------------------------------------------------------------------
// Proptest strategies
// ---------------------------------------------------------------------------

fn arb_version_str() -> impl Strategy<Value = String> {
    "[0-9]{1,3}\\.[0-9]{1,3}(\\.[0-9]{1,3})?".prop_map(|s| s)
}

fn arb_atom_name() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9_]{0,10}".prop_map(|s| s)
}

fn arb_atom() -> impl Strategy<Value = Atom> {
    arb_atom_name().prop_map(|s| Atom::from_utf8(s.as_bytes()).unwrap())
}

fn arb_start_type() -> impl Strategy<Value = ApplicationStartType> {
    prop_oneof![
        Just(ApplicationStartType::Permanent),
        Just(ApplicationStartType::Transient),
        Just(ApplicationStartType::Temporary),
        Just(ApplicationStartType::Load),
        Just(ApplicationStartType::None),
    ]
}

fn arb_rel_application() -> impl Strategy<Value = RelApplication> {
    (
        arb_atom(),
        arb_version_str(),
        arb_start_type(),
        prop::option::of(prop::collection::vec(arb_atom(), 0..=3)),
    )
        .prop_map(|(name, vsn, start_type, included_apps)| RelApplication {
            name,
            vsn,
            start_type,
            included_apps,
        })
}

fn arb_rel_spec() -> impl Strategy<Value = RelSpec> {
    // Always include kernel and stdlib (mandatory per OTP).
    let mandatory_kernel = RelApplication {
        name: Atom::from_utf8(b"kernel").unwrap(),
        vsn: "9.0".to_string(),
        start_type: ApplicationStartType::Permanent,
        included_apps: None,
    };
    let mandatory_stdlib = RelApplication {
        name: Atom::from_utf8(b"stdlib").unwrap(),
        vsn: "5.0".to_string(),
        start_type: ApplicationStartType::Permanent,
        included_apps: None,
    };

    (
        arb_atom_name(),
        arb_version_str(),
        arb_version_str(),
        prop::collection::vec(arb_rel_application(), 0..=4),
    )
        .prop_map(move |(name, vsn, erts_vsn, extra_apps)| {
            let mut applications = vec![mandatory_kernel.clone(), mandatory_stdlib.clone()];
            // Filter out any generated apps named kernel/stdlib to avoid conflicts.
            for app in extra_apps {
                if app.name.as_str() != "kernel" && app.name.as_str() != "stdlib" {
                    applications.push(app);
                }
            }
            RelSpec {
                name,
                vsn,
                erts_vsn,
                applications,
                warnings: vec![],
            }
        })
}

// ---------------------------------------------------------------------------
// The round-trip property test
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn prop_rel_spec_round_trip(spec in arb_rel_spec()) {
        // Step 1: convert spec to Term.
        let term = rel_spec_to_term(&spec);

        // Step 2: parse back through from_rel_term.
        let parsed = from_rel_term(&term)
            .expect("from_rel_term should succeed for a well-formed RelSpec term");

        // Step 3: assert structural equality.
        assert_eq!(parsed.name, spec.name, "name mismatch");
        assert_eq!(parsed.vsn, spec.vsn, "vsn mismatch");
        assert_eq!(parsed.erts_vsn, spec.erts_vsn, "erts_vsn mismatch");
        assert_eq!(parsed.applications.len(), spec.applications.len(), "app count mismatch");

        for (p, o) in parsed.applications.iter().zip(spec.applications.iter()) {
            assert_eq!(p.name, o.name, "app name mismatch");
            assert_eq!(p.vsn, o.vsn, "app vsn mismatch");
            assert_eq!(p.start_type, o.start_type, "app start_type mismatch");
            assert_eq!(p.included_apps, o.included_apps, "app included_apps mismatch");
        }
    }
}

// ---------------------------------------------------------------------------
// Concrete round-trip tests for each app arity
// ---------------------------------------------------------------------------

#[test]
fn test_round_trip_two_elem_app() {
    let spec = RelSpec {
        name: "myapp".to_string(),
        vsn: "1.0".to_string(),
        erts_vsn: "14.0".to_string(),
        applications: vec![
            RelApplication {
                name: Atom::from_utf8(b"kernel").unwrap(),
                vsn: "9.0".to_string(),
                start_type: ApplicationStartType::Permanent,
                included_apps: None,
            },
            RelApplication {
                name: Atom::from_utf8(b"stdlib").unwrap(),
                vsn: "5.0".to_string(),
                start_type: ApplicationStartType::Permanent,
                included_apps: None,
            },
        ],
        warnings: vec![RelWarning::MissingSasl],
    };
    let term = rel_spec_to_term(&spec);
    let parsed = from_rel_term(&term).expect("round-trip");
    assert_eq!(parsed, spec);
}

#[test]
fn test_round_trip_three_elem_type() {
    // sasl is present (with transient start type -- valid per OTP);
    // warnings should be empty.
    let spec = RelSpec {
        name: "myapp".to_string(),
        vsn: "1.0".to_string(),
        erts_vsn: "14.0".to_string(),
        applications: vec![
            RelApplication {
                name: Atom::from_utf8(b"kernel").unwrap(),
                vsn: "9.0".to_string(),
                start_type: ApplicationStartType::Permanent,
                included_apps: None,
            },
            RelApplication {
                name: Atom::from_utf8(b"stdlib").unwrap(),
                vsn: "5.0".to_string(),
                start_type: ApplicationStartType::Permanent,
                included_apps: None,
            },
            RelApplication {
                name: Atom::from_utf8(b"sasl").unwrap(),
                vsn: "4.2".to_string(),
                start_type: ApplicationStartType::Transient,
                included_apps: None,
            },
        ],
        warnings: vec![],
    };
    let term = rel_spec_to_term(&spec);
    let parsed = from_rel_term(&term).expect("round-trip");
    assert_eq!(parsed, spec);
}

#[test]
fn test_round_trip_three_elem_inc_apps() {
    let spec = RelSpec {
        name: "myapp".to_string(),
        vsn: "1.0".to_string(),
        erts_vsn: "14.0".to_string(),
        applications: vec![
            RelApplication {
                name: Atom::from_utf8(b"kernel").unwrap(),
                vsn: "9.0".to_string(),
                start_type: ApplicationStartType::Permanent,
                included_apps: None,
            },
            RelApplication {
                name: Atom::from_utf8(b"stdlib").unwrap(),
                vsn: "5.0".to_string(),
                start_type: ApplicationStartType::Permanent,
                included_apps: None,
            },
            RelApplication {
                name: Atom::from_utf8(b"myapp").unwrap(),
                vsn: "1.0".to_string(),
                start_type: ApplicationStartType::Permanent,
                included_apps: Some(vec![
                    Atom::from_utf8(b"mylib").unwrap(),
                    Atom::from_utf8(b"extra").unwrap(),
                ]),
            },
        ],
        warnings: vec![RelWarning::MissingSasl],
    };
    let term = rel_spec_to_term(&spec);
    let parsed = from_rel_term(&term).expect("round-trip");
    assert_eq!(parsed, spec);
}

#[test]
fn test_round_trip_four_elem() {
    let spec = RelSpec {
        name: "myapp".to_string(),
        vsn: "2.0".to_string(),
        erts_vsn: "14.0".to_string(),
        applications: vec![
            RelApplication {
                name: Atom::from_utf8(b"kernel").unwrap(),
                vsn: "9.0".to_string(),
                start_type: ApplicationStartType::Permanent,
                included_apps: None,
            },
            RelApplication {
                name: Atom::from_utf8(b"stdlib").unwrap(),
                vsn: "5.0".to_string(),
                start_type: ApplicationStartType::Permanent,
                included_apps: None,
            },
            RelApplication {
                name: Atom::from_utf8(b"myapp").unwrap(),
                vsn: "2.0".to_string(),
                start_type: ApplicationStartType::Load,
                included_apps: Some(vec![Atom::from_utf8(b"mylib").unwrap()]),
            },
        ],
        warnings: vec![RelWarning::MissingSasl],
    };
    let term = rel_spec_to_term(&spec);
    let parsed = from_rel_term(&term).expect("round-trip");
    assert_eq!(parsed, spec);
}
