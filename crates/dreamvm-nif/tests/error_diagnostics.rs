//! Default-backend legacy conversion coverage.
#![cfg(all(
    feature = "legacy-term-tests",
    not(feature = "term-heap-kernel-migration")
))]

//! Public conversion diagnostics retain the path and received term shape.

#![allow(dead_code)]

use dreamvm_nif::{Bytes, ConvErrorKind, ConvErrorPathSegment, Decode, EncodeExt, TermRef};
use dreamvm_term::Term;

fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::known(name))
}

#[derive(Debug, Decode)]
struct Age {
    years: u8,
}

#[derive(Debug, Decode)]
struct Profile {
    age: Age,
}

#[derive(Debug, Decode)]
enum Command {
    Start,
    Stop,
    SetLimit(u64),
}

#[test]
fn nested_derive_error_names_the_complete_field_path_and_term_shape() {
    let age = Term::map_from_pairs(vec![(
        atom("years"),
        Bytes::from(b"old".to_vec()).into_term(),
    )]);
    let profile = Term::map_from_pairs(vec![(atom("age"), age)]);

    let error = Profile::decode(TermRef::new(&profile)).expect_err("years must be an integer");

    assert_eq!(error.path(), Some("age.years"));
    assert_eq!(
        error.path_segments(),
        &[
            ConvErrorPathSegment::Field("age"),
            ConvErrorPathSegment::Field("years"),
        ]
    );
    assert_eq!(
        error.kind(),
        &ConvErrorKind::WrongType {
            expected: "integer".to_owned(),
            got: "binary (3 bytes)".to_owned(),
        }
    );
    assert_eq!(
        error.to_string(),
        "at age.years: expected integer, got binary (3 bytes)"
    );
}

#[test]
fn list_and_tuple_errors_name_the_failing_indexes() {
    let second = Term::tuple(vec![2_i64.into_term(), 99_i64.into_term()]);
    let rows = Term::cons(
        (1_i64, "one".to_owned()).into_term(),
        Term::cons(second, Term::nil()),
    );

    let error = Vec::<(i64, String)>::decode(TermRef::new(&rows))
        .expect_err("the second row has an integer where text is required");

    assert_eq!(error.path(), Some("[1][1]"));
    assert_eq!(
        error.path_segments(),
        &[
            ConvErrorPathSegment::Index(1),
            ConvErrorPathSegment::Index(1),
        ]
    );
    assert_eq!(error.to_string(), "at [1][1]: expected binary, got integer");
}

#[test]
fn tuple_arity_error_reports_both_arities() {
    let pair = (1_i64, 2_i64).into_term();

    let error = <(i64, i64, i64)>::decode(TermRef::new(&pair)).expect_err("a pair is not a triple");

    assert_eq!(error.path(), None);
    assert_eq!(
        error.to_string(),
        "expected tuple with 3 elements, got tuple with 2 elements"
    );
}

#[test]
fn enum_error_reports_expected_and_received_tags() {
    let unknown = atom("pause");

    let error = Command::decode(TermRef::new(&unknown)).expect_err("pause is not a command");

    assert_eq!(
        error.kind(),
        &ConvErrorKind::UnknownVariant {
            expected: vec!["start", "stop", "set_limit"],
            got: "atom \"pause\"".to_owned(),
        }
    );
    assert_eq!(
        error.to_string(),
        "expected enum variant start | stop | set_limit, got atom \"pause\""
    );
}

#[test]
fn improper_list_and_struct_key_errors_report_the_offending_shape() {
    let improper = Term::cons(1_i64.into_term(), atom("tail"));
    let list_error = Vec::<i64>::decode(TermRef::new(&improper))
        .expect_err("an atom tail makes an improper list");
    assert_eq!(list_error.path(), Some("[1]"));
    assert_eq!(
        list_error.path_segments(),
        &[ConvErrorPathSegment::Index(1)]
    );
    assert_eq!(
        list_error.to_string(),
        "at [1]: expected proper list, got improper tail atom \"tail\""
    );

    let bad_map = Term::map_from_pairs(vec![
        (atom("years"), 1_u8.into_term()),
        (7_i64.into_term(), 8_i64.into_term()),
    ]);
    let key_error =
        Age::decode(TermRef::new(&bad_map)).expect_err("derived map keys must be atoms");
    assert_eq!(key_error.to_string(), "expected atom map key, got integer");
}
