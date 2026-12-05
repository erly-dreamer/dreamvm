//! Unit tests for `.rel` term-shape parsing.
//!
//! Exercises all four `RelApplication` wire forms, mandatory core-app
//! enforcement, and structural validation of the top-level tuple.

use erly_etf::{BigInt, BitBinary, Sign, Term};
use erly_release::{ApplicationStartType, RelSpec, RelWarning, ReleaseError, from_rel_term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Term builder helpers
// ---------------------------------------------------------------------------

fn atom_t(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
}

/// Build a charlist term from `s` by mapping each UTF-8 **byte** to a
/// `SmallInteger`. The result is an Erlang string only for ASCII inputs:
/// a non-ASCII char would become several byte elements instead of one
/// codepoint. Every caller passes ASCII; the explicit codepoint controls
/// below build multi-codepoint lists directly.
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

fn rel_term(name: &str, vsn: &str, erts_vsn: &str, apps: Vec<Term>) -> Term {
    Term::Tuple(vec![
        atom_t("release"),
        Term::Tuple(vec![string_t(name), string_t(vsn)]),
        Term::Tuple(vec![atom_t("erts"), string_t(erts_vsn)]),
        list_t(apps),
    ])
}

/// Two-element app tuple: `{App, Vsn}`.
fn app2(name: &str, vsn: &str) -> Term {
    Term::Tuple(vec![atom_t(name), string_t(vsn)])
}

/// Three-element app tuple with type: `{App, Vsn, Type}`.
fn app3_type(name: &str, vsn: &str, start_type: &str) -> Term {
    Term::Tuple(vec![atom_t(name), string_t(vsn), atom_t(start_type)])
}

/// Three-element app tuple with included_apps: `{App, Vsn, [IncApp]}`.
fn app3_inc(name: &str, vsn: &str, inc_apps: Vec<&str>) -> Term {
    let inc = list_t(inc_apps.into_iter().map(atom_t).collect());
    Term::Tuple(vec![atom_t(name), string_t(vsn), inc])
}

/// Four-element app tuple: `{App, Vsn, Type, [IncApp]}`.
fn app4(name: &str, vsn: &str, start_type: &str, inc_apps: Vec<&str>) -> Term {
    let inc = list_t(inc_apps.into_iter().map(atom_t).collect());
    Term::Tuple(vec![atom_t(name), string_t(vsn), atom_t(start_type), inc])
}

// ---------------------------------------------------------------------------
// Tests: basic two-element app form
// ---------------------------------------------------------------------------

#[test]
fn test_minimal_rel_two_elem_apps() {
    let term = rel_term(
        "myapp",
        "1.0.0",
        "14.0",
        vec![
            app2("kernel", "9.0"),
            app2("stdlib", "5.0"),
            app2("myapp", "1.0.0"),
        ],
    );

    let spec = from_rel_term(&term).expect("should parse");
    assert_eq!(spec.name, "myapp");
    assert_eq!(spec.vsn, "1.0.0");
    assert_eq!(spec.erts_vsn, "14.0");
    assert_eq!(spec.applications.len(), 3);

    let kernel = &spec.applications[0];
    assert_eq!(kernel.name.as_str(), "kernel");
    assert_eq!(kernel.vsn, "9.0");
    assert_eq!(kernel.start_type, ApplicationStartType::Permanent);
    assert_eq!(kernel.included_apps, None);
}

// ---------------------------------------------------------------------------
// Tests: three-element app form with start type
// ---------------------------------------------------------------------------

#[test]
fn test_app3_with_start_type() {
    let term = rel_term(
        "myapp",
        "1.0.0",
        "14.0",
        vec![
            app2("kernel", "9.0"),
            app2("stdlib", "5.0"),
            app3_type("sasl", "4.2", "transient"),
            app3_type("myapp", "1.0.0", "temporary"),
        ],
    );

    let spec = from_rel_term(&term).expect("should parse");
    let sasl = spec
        .applications
        .iter()
        .find(|a| a.name.as_str() == "sasl")
        .unwrap();
    assert_eq!(sasl.start_type, ApplicationStartType::Transient);

    let myapp = spec
        .applications
        .iter()
        .find(|a| a.name.as_str() == "myapp")
        .unwrap();
    assert_eq!(myapp.start_type, ApplicationStartType::Temporary);
}

#[test]
fn test_all_start_types() {
    for (type_str, expected) in &[
        ("permanent", ApplicationStartType::Permanent),
        ("transient", ApplicationStartType::Transient),
        ("temporary", ApplicationStartType::Temporary),
        ("load", ApplicationStartType::Load),
        ("none", ApplicationStartType::None),
    ] {
        let term = rel_term(
            "myapp",
            "1.0.0",
            "14.0",
            vec![
                app2("kernel", "9.0"),
                app2("stdlib", "5.0"),
                app3_type("myapp", "1.0.0", type_str),
            ],
        );
        let spec = from_rel_term(&term).expect("should parse");
        let myapp = spec.applications.last().unwrap();
        assert_eq!(&myapp.start_type, expected, "start type {type_str}");
    }
}

// ---------------------------------------------------------------------------
// Tests: three-element app form with included_apps
// ---------------------------------------------------------------------------

#[test]
fn test_app3_with_inc_apps() {
    let term = rel_term(
        "myapp",
        "1.0.0",
        "14.0",
        vec![
            app2("kernel", "9.0"),
            app2("stdlib", "5.0"),
            app3_inc("myapp", "1.0.0", vec!["mylib", "extra_lib"]),
        ],
    );

    let spec = from_rel_term(&term).expect("should parse");
    let myapp = spec.applications.last().unwrap();
    assert_eq!(myapp.start_type, ApplicationStartType::Permanent);
    let incs: Vec<&str> = myapp
        .included_apps
        .as_ref()
        .unwrap()
        .iter()
        .map(|a| a.as_str())
        .collect();
    assert_eq!(incs, ["mylib", "extra_lib"]);
}

// ---------------------------------------------------------------------------
// Tests: four-element app form
// ---------------------------------------------------------------------------

#[test]
fn test_app4_all_fields() {
    let term = rel_term(
        "myapp",
        "2.0.0",
        "14.0",
        vec![
            app2("kernel", "9.0"),
            app2("stdlib", "5.0"),
            app4("myapp", "2.0.0", "load", vec!["mylib"]),
        ],
    );

    let spec = from_rel_term(&term).expect("should parse");
    let myapp = spec.applications.last().unwrap();
    assert_eq!(myapp.start_type, ApplicationStartType::Load);
    let incs: Vec<&str> = myapp
        .included_apps
        .as_ref()
        .unwrap()
        .iter()
        .map(|a| a.as_str())
        .collect();
    assert_eq!(incs, ["mylib"]);
}

// ---------------------------------------------------------------------------
// Tests: RelSpec completeness
// ---------------------------------------------------------------------------

#[test]
fn test_full_rel_spec_fields() {
    let term = rel_term(
        "production_release",
        "3.1.4",
        "15.0",
        vec![app2("kernel", "10.0"), app2("stdlib", "6.0")],
    );

    let spec: RelSpec = from_rel_term(&term).expect("should parse");
    assert_eq!(spec.name, "production_release");
    assert_eq!(spec.vsn, "3.1.4");
    assert_eq!(spec.erts_vsn, "15.0");
    assert_eq!(spec.applications.len(), 2);
}

// ---------------------------------------------------------------------------
// Tests: mandatory core apps
// ---------------------------------------------------------------------------

#[test]
fn test_missing_kernel_is_error() {
    let term = rel_term(
        "myapp",
        "1.0.0",
        "14.0",
        vec![
            app2("stdlib", "5.0"), // no kernel
            app2("myapp", "1.0.0"),
        ],
    );

    let err = from_rel_term(&term).unwrap_err();
    match err {
        ReleaseError::RelMissingCoreApp { app } => {
            assert_eq!(
                app.as_str(),
                "kernel",
                "typed variant must name the missing core app, got {app}"
            );
        }
        other => panic!("expected RelMissingCoreApp, got {other:?}"),
    }
}

#[test]
fn test_missing_stdlib_is_error() {
    let term = rel_term(
        "myapp",
        "1.0.0",
        "14.0",
        vec![
            app2("kernel", "9.0"), // no stdlib
            app2("myapp", "1.0.0"),
        ],
    );

    let err = from_rel_term(&term).unwrap_err();
    match err {
        ReleaseError::RelMissingCoreApp { app } => {
            assert_eq!(
                app.as_str(),
                "stdlib",
                "typed variant must name the missing core app, got {app}"
            );
        }
        other => panic!("expected RelMissingCoreApp, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Tests: missing-sasl warning
// ---------------------------------------------------------------------------

/// OTP's systools_make:mandatory_applications/4 (systools_make.erl:551-552)
/// returns {ok, [{warning, missing_sasl}]} when sasl is absent.  Verify that
/// from_rel_term surfaces this as RelWarning::MissingSasl in spec.warnings.
#[test]
fn test_missing_sasl_produces_warning() {
    let term = rel_term(
        "myapp",
        "1.0.0",
        "14.0",
        vec![
            app2("kernel", "9.0"),
            app2("stdlib", "5.0"),
            app2("myapp", "1.0.0"),
        ],
    );
    let spec = from_rel_term(&term).expect("should parse Ok");
    assert_eq!(
        spec.warnings,
        vec![RelWarning::MissingSasl],
        "missing sasl must produce MissingSasl warning"
    );
}

/// When sasl IS present, warnings must be empty.
#[test]
fn test_sasl_present_no_warning() {
    let term = rel_term(
        "myapp",
        "1.0.0",
        "14.0",
        vec![
            app2("kernel", "9.0"),
            app2("stdlib", "5.0"),
            app2("sasl", "4.2"),
            app2("myapp", "1.0.0"),
        ],
    );
    let spec = from_rel_term(&term).expect("should parse Ok");
    assert!(
        spec.warnings.is_empty(),
        "sasl present: warnings must be empty, got: {:?}",
        spec.warnings
    );
}

// ---------------------------------------------------------------------------
// Tests: source order preservation
// ---------------------------------------------------------------------------

#[test]
fn test_application_source_order_preserved() {
    // The .rel grammar preserves order; we must not sort or reorder.
    let term = rel_term(
        "myapp",
        "1.0.0",
        "14.0",
        vec![
            app2("kernel", "9.0"),
            app2("stdlib", "5.0"),
            app2("sasl", "4.2"),
            app2("crypto", "5.0"),
            app2("myapp", "1.0.0"),
        ],
    );

    let spec = from_rel_term(&term).expect("should parse");
    let names: Vec<&str> = spec.applications.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["kernel", "stdlib", "sasl", "crypto", "myapp"]);
}

// ---------------------------------------------------------------------------
// Tests: Binary-encoded strings accepted as release strings
// ---------------------------------------------------------------------------

/// Host API extension: OTP's systools validates `.rel` fields as charlists
/// (`systools_make.erl` `string_p/1`), so binaries never occur in terms
/// OTP-produced `.rel` files carry. The public `from_rel_term` API accepts
/// any `erly_etf::Term`, though, and a caller who constructs or transforms
/// terms (e.g. re-encoding via a different encoder) may supply
/// `Term::Binary` for name / version fields; this parser accepts them as a
/// host-side normalization. The source path rejects binaries exactly as
/// systools does (see `rel_source_bytes.rs`).
#[test]
fn test_binary_encoded_strings_accepted() {
    // Build a .rel term where name, vsn, and erts_vsn are Term::Binary
    // rather than the usual charlist form.
    let name_bin = Term::Binary(b"myapp".to_vec());
    let vsn_bin = Term::Binary(b"1.0.0".to_vec());
    let erts_vsn_bin = Term::Binary(b"14.0".to_vec());
    let app_vsn_bin = Term::Binary(b"9.0".to_vec());
    let app_vsn2_bin = Term::Binary(b"5.0".to_vec());

    let term = Term::Tuple(vec![
        atom_t("release"),
        Term::Tuple(vec![name_bin, vsn_bin]),
        Term::Tuple(vec![atom_t("erts"), erts_vsn_bin]),
        list_t(vec![
            Term::Tuple(vec![atom_t("kernel"), app_vsn_bin]),
            Term::Tuple(vec![atom_t("stdlib"), app_vsn2_bin]),
        ]),
    ]);

    let spec = from_rel_term(&term).expect("binary-encoded strings should parse");
    assert_eq!(spec.name, "myapp");
    assert_eq!(spec.vsn, "1.0.0");
    assert_eq!(spec.erts_vsn, "14.0");
    assert_eq!(spec.applications[0].vsn, "9.0");
}

/// Non-UTF-8 binary bytes must be rejected (not fabricated or lossy-decoded).
#[test]
fn test_binary_non_utf8_rejected() {
    let bad_name = Term::Binary(vec![0xFF, 0xFE]); // invalid UTF-8
    let term = Term::Tuple(vec![
        atom_t("release"),
        Term::Tuple(vec![bad_name, string_t("1.0")]),
        Term::Tuple(vec![atom_t("erts"), string_t("14.0")]),
        list_t(vec![
            Term::Tuple(vec![atom_t("kernel"), string_t("9.0")]),
            Term::Tuple(vec![atom_t("stdlib"), string_t("5.0")]),
        ]),
    ]);

    let err = from_rel_term(&term).unwrap_err();
    assert!(
        matches!(err, ReleaseError::RelMalformed { .. }),
        "non-UTF-8 binary name should fail with RelMalformed, got: {err}"
    );
}

// ---------------------------------------------------------------------------
// Tests: mandatory core apps must have start type permanent
// ---------------------------------------------------------------------------

/// OTP's `systools_make:mandatory_applications/4` throws
/// `{error, {mandatory_app, App, Type}}` when kernel or stdlib has a start
/// type other than `permanent`.  Verify the Rust parser enforces the same rule.
#[test]
fn test_kernel_transient_is_error() {
    let term = rel_term(
        "myapp",
        "1.0.0",
        "14.0",
        vec![
            app3_type("kernel", "9.0", "transient"), // non-permanent
            app2("stdlib", "5.0"),
            app2("myapp", "1.0.0"),
        ],
    );

    let err = from_rel_term(&term).unwrap_err();
    assert!(
        matches!(
            &err,
            ReleaseError::RelMandatoryAppType { app, start_type }
                if app.as_str() == "kernel"
                    && *start_type == ApplicationStartType::Transient
        ),
        "expected RelMandatoryAppType for kernel/transient, got: {err:?}"
    );
}

/// Symmetric case: stdlib with a non-permanent start type must also fail.
#[test]
fn test_stdlib_temporary_is_error() {
    let term = rel_term(
        "myapp",
        "1.0.0",
        "14.0",
        vec![
            app2("kernel", "9.0"),
            app3_type("stdlib", "5.0", "temporary"), // non-permanent
            app2("myapp", "1.0.0"),
        ],
    );

    let err = from_rel_term(&term).unwrap_err();
    assert!(
        matches!(
            &err,
            ReleaseError::RelMandatoryAppType { app, start_type }
                if app.as_str() == "stdlib"
                    && *start_type == ApplicationStartType::Temporary
        ),
        "expected RelMandatoryAppType for stdlib/temporary, got: {err:?}"
    );
}

/// Baseline: permanent kernel + permanent stdlib must still parse Ok.
#[test]
fn test_permanent_kernel_stdlib_parses_ok() {
    let term = rel_term(
        "myapp",
        "1.0.0",
        "14.0",
        vec![
            app3_type("kernel", "9.0", "permanent"),
            app3_type("stdlib", "5.0", "permanent"),
            app2("myapp", "1.0.0"),
        ],
    );
    let spec = from_rel_term(&term).expect("permanent kernel+stdlib should parse Ok");
    assert_eq!(spec.applications.len(), 3);
}

// ---------------------------------------------------------------------------
// Tests: empty included_apps list
// ---------------------------------------------------------------------------

#[test]
fn test_app4_empty_inc_apps() {
    let term = rel_term(
        "myapp",
        "1.0.0",
        "14.0",
        vec![
            app2("kernel", "9.0"),
            app2("stdlib", "5.0"),
            app4("myapp", "1.0.0", "none", vec![]),
        ],
    );

    let spec = from_rel_term(&term).expect("should parse");
    let myapp = spec.applications.last().unwrap();
    assert_eq!(myapp.start_type, ApplicationStartType::None);
    // The 4-tuple carries an explicit (empty) inclusion override, distinct
    // from an entry that omits included_apps entirely (which yields None).
    assert_eq!(myapp.included_apps, Some(vec![]));
}

// ---------------------------------------------------------------------------
// Tests: inclusion-override presence
// ---------------------------------------------------------------------------

/// `{App, Vsn}` and `{App, Vsn, []}` are distinct OTP data: the 2-tuple
/// defers to the `.app` file's `included_applications`, while the
/// explicit empty list overrides to none (systools_make `split_app_incl`
/// records the list; `override_include/3` only checks listed entries).
#[test]
fn test_inclusion_override_presence_distinguishes_absence_from_empty() {
    let absent = rel_term(
        "myapp",
        "1.0.0",
        "14.0",
        vec![
            app2("kernel", "9.0"),
            app2("stdlib", "5.0"),
            app2("myapp", "3.0"),
        ],
    );
    let overridden = rel_term(
        "myapp",
        "1.0.0",
        "14.0",
        vec![
            app2("kernel", "9.0"),
            app2("stdlib", "5.0"),
            app3_inc("myapp", "3.0", vec![]),
        ],
    );

    let absent = from_rel_term(&absent).expect("should parse");
    let overridden = from_rel_term(&overridden).expect("should parse");
    let absent = &absent.applications[2];
    let overridden = &overridden.applications[2];
    assert_eq!(absent.included_apps, None, "omitted list stays absent");
    assert_eq!(
        overridden.included_apps,
        Some(vec![]),
        "explicit empty list is an override"
    );
}

// ---------------------------------------------------------------------------
// Tests: BigInt charlist codepoints
// ---------------------------------------------------------------------------

/// Build a non-negative `Term::BigInt` from a `u32` codepoint, stored as
/// little-endian base-256 digits.  The ETF decoder picks the integer variant
/// by wire tag (`SMALL_BIG_EXT` / `LARGE_BIG_EXT`), not by magnitude, so a
/// programmatically-constructed charlist can carry a valid codepoint as a
/// `Term::BigInt`.
fn bigint_codepoint(cp: u32) -> Term {
    let mut digits = cp.to_le_bytes().to_vec();
    while digits.len() > 1 && *digits.last().unwrap() == 0 {
        digits.pop();
    }
    Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits,
    })
}

/// A charlist whose elements are `Term::BigInt` codepoints must decode the
/// same as `Term::SmallInteger` / `Term::Integer` codepoints. Regression
/// guard: the parser previously dropped `Term::BigInt` charlist elements
/// to the catch-all `None`, rejecting the whole `.rel` as `RelMalformed`.
#[test]
fn test_bigint_charlist_codepoints_in_release_name() {
    // "Aok" plus a high-plane scalar (grinning face, U+1F600) -- all carried
    // as Term::BigInt to exercise the previously-missing arm.
    let name = Term::List {
        elements: vec![
            bigint_codepoint(u32::from('A')),
            bigint_codepoint(u32::from('o')),
            bigint_codepoint(u32::from('k')),
            bigint_codepoint(0x1F600),
        ],
        tail: Box::new(Term::Nil),
    };

    let term = Term::Tuple(vec![
        atom_t("release"),
        Term::Tuple(vec![name, string_t("1.0.0")]),
        Term::Tuple(vec![atom_t("erts"), string_t("14.0")]),
        list_t(vec![app2("kernel", "9.0"), app2("stdlib", "5.0")]),
    ]);

    let spec = from_rel_term(&term).expect("BigInt charlist codepoints should parse");
    assert_eq!(spec.name, "Aok\u{1F600}");
}

/// A negative `Term::BigInt` codepoint is out of range for a charlist and
/// must surface as `RelMalformed`, never silently coerced.
#[test]
fn test_negative_bigint_charlist_rejected() {
    let name = Term::List {
        elements: vec![Term::BigInt(BigInt {
            sign: Sign::Negative,
            digits: vec![65],
        })],
        tail: Box::new(Term::Nil),
    };

    let term = Term::Tuple(vec![
        atom_t("release"),
        Term::Tuple(vec![name, string_t("1.0.0")]),
        Term::Tuple(vec![atom_t("erts"), string_t("14.0")]),
        list_t(vec![app2("kernel", "9.0"), app2("stdlib", "5.0")]),
    ]);

    assert!(matches!(
        from_rel_term(&term),
        Err(ReleaseError::RelMalformed { .. })
    ));
}

// ---------------------------------------------------------------------------
// Tests: shape names in tag errors
// ---------------------------------------------------------------------------

/// A tuple headed by a bit binary names the shape in the tag error
/// (`bit_binary`, like the relup/appup parsers), not the former
/// catch-all `unknown`.
#[test]
fn test_bit_binary_release_tag_names_the_shape() {
    let term = Term::Tuple(vec![
        Term::BitBinary(BitBinary::new(vec![1], 1).unwrap()),
        Term::Tuple(vec![string_t("myapp"), string_t("1.0")]),
        Term::Tuple(vec![atom_t("erts"), string_t("14.0")]),
        list_t(vec![app2("kernel", "9.0"), app2("stdlib", "5.0")]),
    ]);
    let err = from_rel_term(&term).unwrap_err();
    match err {
        ReleaseError::RelMalformed { detail } => {
            assert!(
                detail.contains("element 0 must be atom `release`, got bit_binary"),
                "shape named in detail: {detail}"
            );
        }
        other => panic!("expected RelMalformed, got {other:?}"),
    }
}
