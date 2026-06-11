//! Differential oracle runner for `dreamvm-error` exception shapes (ADR 0008).
//!
//! Loads the committed oracle from `tests/oracles/exception_oracle.toml` --
//! OTP 29.0.1-verified exception class and reason-term shapes -- and asserts
//! that DREAM's `Exception` constructors reproduce them. The oracle file is
//! the OTP-captured proof; this test is the DREAM side that consumes it.
//!
//! # Why this exists
//!
//! Before this runner, the oracle file was dead data on the DREAM side: the
//! only code that touched it was the `xtask` spot-check, which compares OTP
//! against the committed strings and never runs DREAM. That left DREAM free
//! to drift on exception class or reason-term shape with no red crate test
//! (ADR 0008 requires a DREAM-vs-OTP comparison for behaviour-must-match
//! crates). This runner closes that gap for the committed scenarios.
//!
//! # What is anchored
//!
//! For each oracle entry, the test pins the observable `try`/`catch` surface:
//! the exception *class* atom (`error`/`exit`/`throw`) and the *reason* term
//! shape that `expand_error_value` produces (`beam_common.c:742-778`). These
//! are exactly what Erlang code sees in `try ... catch Class:Reason -> ...`,
//! so a divergence here is a silent BEAM-compat break.
//!
//! The reason terms are checked structurally rather than by re-parsing OTP
//! term notation: each entry maps to the DREAM constructor that produces it,
//! and the test asserts the class and the atom-or-`{tag, value}` shape. The
//! `badarity` entry carries an opaque fun term (`opaque_fun = true`), so only
//! its outer tag and inner args-list shape are pinned, matching the oracle's
//! own caveat.

#![allow(missing_docs)]

use dreamvm_error::{Class, Exception};
use dreamvm_term::{Repr, Term};

// ---------------------------------------------------------------------------
// Oracle TOML schema
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
struct OracleFile {
    provenance: Provenance,
    entries: Vec<OracleEntry>,
}

#[derive(Debug, serde::Deserialize)]
struct Provenance {
    otp_version: String,
    generated_at: String,
}

#[derive(Debug, serde::Deserialize)]
struct OracleEntry {
    /// Scenario identifier; drives the mapping to a DREAM constructor.
    name: String,
    /// Exception class atom: `error`, `exit`, or `throw`.
    class: String,
    /// OTP-printed reason term (informational; the shape is asserted
    /// structurally per `name` below).
    #[allow(dead_code)]
    reason: String,
    /// `badarity` only: the fun term is opaque across compiles, so the test
    /// pins the outer tag and args-list shape rather than the literal reason.
    #[serde(default)]
    #[allow(dead_code)]
    opaque_fun: bool,
}

fn load_oracle() -> OracleFile {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("oracles")
        .join("exception_oracle.toml");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read oracle {path:?}: {e}"));
    toml::from_str(&text).unwrap_or_else(|e| panic!("failed to parse oracle {path:?}: {e}"))
}

// ---------------------------------------------------------------------------
// Term-shape helpers
// ---------------------------------------------------------------------------

fn atom_name(t: &Term) -> Option<&str> {
    match t {
        Term(Repr::Atom(a)) => Some(a.atom().as_str()),
        _ => None,
    }
}

/// Assert `reason` is the bare atom `expected`.
fn assert_atom_reason(name: &str, reason: &Term, expected: &str) {
    let got = atom_name(reason).unwrap_or_else(|| {
        panic!("oracle entry {name:?}: expected atom reason {expected:?}, got {reason:?}")
    });
    assert_eq!(got, expected, "oracle entry {name:?}: reason atom mismatch");
}

/// Assert `reason` is the 2-tuple `{tag, value}` and return the value element.
fn assert_tagged_tuple<'a>(name: &str, reason: &'a Term, tag: &str) -> &'a Term {
    match reason {
        Term(Repr::Tuple(elems)) if elems.len() == 2 => {
            let got_tag = atom_name(&elems[0]).unwrap_or_else(|| {
                panic!(
                    "oracle entry {name:?}: tuple tag is not an atom: {:?}",
                    elems[0]
                )
            });
            assert_eq!(got_tag, tag, "oracle entry {name:?}: tuple tag mismatch");
            &elems[1]
        }
        other => panic!("oracle entry {name:?}: expected {{{tag}, _}} 2-tuple, got {other:?}"),
    }
}

fn class_from_str(name: &str, s: &str) -> Class {
    match s {
        "error" => Class::Error,
        "exit" => Class::Exit,
        "throw" => Class::Throw,
        other => panic!("oracle entry {name:?}: unknown class {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Per-scenario DREAM construction + shape assertion
// ---------------------------------------------------------------------------

/// Build the DREAM `Exception` for an oracle scenario and assert its reason
/// shape matches the OTP-captured value. The class is checked by the caller.
///
/// Returns the constructed `Exception` so the caller can pin the class atom.
fn build_and_check_reason(entry: &OracleEntry) -> Exception {
    match entry.name.as_str() {
        // Atom-reason exceptions: reason is the bare atom.
        "badarg" => {
            let ex = Exception::badarg_no_interner();
            assert_atom_reason("badarg", &ex.value, "badarg");
            ex
        }
        "badarith" => {
            let ex = Exception::badarith_no_interner();
            assert_atom_reason("badarith", &ex.value, "badarith");
            ex
        }
        "function_clause" => {
            let ex = Exception::function_clause_no_interner();
            assert_atom_reason("function_clause", &ex.value, "function_clause");
            ex
        }
        "if_clause" => {
            let ex = Exception::if_clause_no_interner();
            assert_atom_reason("if_clause", &ex.value, "if_clause");
            ex
        }
        "undef" => {
            let ex = Exception::undef_no_interner();
            assert_atom_reason("undef", &ex.value, "undef");
            ex
        }
        "system_limit" => {
            let ex = Exception::system_limit_no_interner();
            assert_atom_reason("system_limit", &ex.value, "system_limit");
            ex
        }
        // Tuple-reason exceptions: reason is {tag, value}.
        "badmatch" => {
            // OTP oracle: {badmatch, 2}.
            let ex = Exception::badmatch_no_interner(Term::from(2i64));
            let v = assert_tagged_tuple("badmatch", &ex.value, "badmatch");
            assert_eq!(*v, Term::from(2i64), "badmatch value");
            ex
        }
        "case_clause" => {
            // OTP oracle: {case_clause, 1}.
            let ex = Exception::case_clause_no_interner(Term::from(1i64));
            let v = assert_tagged_tuple("case_clause", &ex.value, "case_clause");
            assert_eq!(*v, Term::from(1i64), "case_clause value");
            ex
        }
        "badfun" => {
            // OTP oracle: {badfun, 42}.
            let ex = Exception::badfun_no_interner(Term::from(42i64));
            let v = assert_tagged_tuple("badfun", &ex.value, "badfun");
            assert_eq!(*v, Term::from(42i64), "badfun value");
            ex
        }
        "badarity_args" => {
            // OTP oracle: {badarity, {Fun, [1, 2]}} -- the fun term is opaque,
            // so the test stands in an opaque marker for Fun and pins the
            // outer tag plus the inner {_, [1, 2]} shape.
            let fun = Term::from(0i64); // opaque stand-in for the fun term.
            let args = Term(Repr::Cons(Box::new((
                Term::from(1i64),
                Term(Repr::Cons(Box::new((Term::from(2i64), Term(Repr::Nil))))),
            ))));
            let ex = Exception::badarity_no_interner(fun, args.clone());
            let inner = assert_tagged_tuple("badarity_args", &ex.value, "badarity");
            match inner {
                Term(Repr::Tuple(pair)) if pair.len() == 2 => {
                    assert_eq!(pair[1], args, "badarity inner args list");
                }
                other => panic!("badarity_args: expected {{Fun, Args}} inner tuple, got {other:?}"),
            }
            ex
        }
        other => panic!(
            "oracle entry {other:?} has no DREAM constructor mapping in the runner; \
             add a case (or remove the entry if the constructor was retired)"
        ),
    }
}

// ---------------------------------------------------------------------------
// Main oracle test
// ---------------------------------------------------------------------------

/// Exception-shape differential oracle.
///
/// Asserts every committed oracle entry's class and reason-term shape is
/// reproduced by DREAM's constructors. Per ADR 0008, this is the DREAM side
/// of the OTP-vs-DREAM comparison the crate previously lacked.
#[test]
fn exception_shape_differential_oracle() {
    let oracle = load_oracle();

    eprintln!(
        "exception oracle: otp_version={} generated_at={}",
        oracle.provenance.otp_version, oracle.provenance.generated_at
    );

    assert!(
        !oracle.entries.is_empty(),
        "exception oracle has no entries; the committed proof is empty"
    );

    for entry in &oracle.entries {
        let ex = build_and_check_reason(entry);
        let expected_class = class_from_str(&entry.name, &entry.class);
        assert_eq!(
            ex.class, expected_class,
            "oracle entry {:?}: class mismatch (DREAM {:?}, oracle {:?})",
            entry.name, ex.class, entry.class
        );
    }
}
