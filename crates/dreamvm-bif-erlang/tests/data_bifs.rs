//! Tests for the five data BIFs:
//!   `erlang:tuple_to_list/1`, `erlang:list_to_tuple/1`,
//!   `erlang:size/1`, `erlang:byte_size/1`, `erlang:bit_size/1`.
//!
//! Coverage:
//! - Happy paths: canonical inputs return OTP-correct results.
//! - Edge cases: empty tuple, empty list, empty binary, single-element.
//! - badarg paths: each BIF on a type it must reject.
//! - Cost assertions: all five BIFs are registered with cost = 1.

use dreamvm_bif_erlang::BIF_REGISTRY;
use dreamvm_bif_traits::ExceptionSpec;
use erly_etf::Term;

#[path = "support/selected_bif.rs"]
mod selected_bif;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    if let Ok(n) = u8::try_from(n) {
        Term::SmallInteger(n)
    } else {
        Term::Integer(i32::try_from(n).expect("fixture integer fits ETF"))
    }
}

fn float(v: f64) -> Term {
    Term::Float(erly_etf::EtfFloat::try_from(v).expect("finite fixture float"))
}

fn atom_term(name: &str) -> Term {
    let a = Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom");
    Term::Atom(a)
}

fn nil() -> Term {
    Term::Nil
}

fn cons(head: Term, tail: Term) -> Term {
    match &tail {
        Term::List { elements, tail } => {
            let mut elements = elements.clone();
            elements.insert(0, head);
            Term::List {
                elements,
                tail: tail.clone(),
            }
        }
        _ => Term::List {
            elements: vec![head],
            tail: Box::new(tail),
        },
    }
}

fn tuple(elems: Vec<Term>) -> Term {
    Term::Tuple(elems)
}

fn binary(bytes: Vec<u8>) -> Term {
    Term::Binary(bytes)
}

/// Build a proper list from a slice of Terms.
fn list_of(elems: &[Term]) -> Term {
    elems
        .iter()
        .rev()
        .cloned()
        .fold(nil(), |acc, e| cons(e, acc))
}

fn find_bif(function: &str, arity: u32) -> dreamvm_bif_erlang::BifEntry {
    *BIF_REGISTRY
        .iter()
        .find(|e| e.module == "erlang" && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("BIF erlang:{function}/{arity} not in registry"))
}

fn call(function: &str, arity: u32, args: &[Term]) -> Result<Term, ExceptionSpec> {
    assert_eq!(args.len(), arity as usize);
    selected_bif::call(
        &dreamvm_bif_erlang::BifTable::new(),
        "erlang",
        function,
        args,
    )
}

// ---------------------------------------------------------------------------
// erlang:tuple_to_list/1
// ---------------------------------------------------------------------------

#[test]
fn tuple_to_list_empty_tuple_gives_nil() {
    // OTP: tuple_to_list({}) -> []
    let result = call("tuple_to_list", 1, &[tuple(vec![])]).unwrap();
    assert_eq!(result, nil());
}

#[test]
fn tuple_to_list_single_element() {
    // OTP: tuple_to_list({42}) -> [42]
    let result = call("tuple_to_list", 1, &[tuple(vec![int(42)])]).unwrap();
    assert_eq!(result, cons(int(42), nil()));
}

#[test]
fn tuple_to_list_preserves_element_order() {
    // OTP: tuple_to_list({1,2,3}) -> [1,2,3]
    let t = tuple(vec![int(1), int(2), int(3)]);
    let result = call("tuple_to_list", 1, &[t]).unwrap();
    assert_eq!(result, list_of(&[int(1), int(2), int(3)]));
}

#[test]
fn tuple_to_list_mixed_element_types() {
    // OTP: tuple_to_list({ok, 1}) -> [ok, 1]
    let t = tuple(vec![atom_term("ok"), int(1)]);
    let result = call("tuple_to_list", 1, &[t]).unwrap();
    assert_eq!(result, list_of(&[atom_term("ok"), int(1)]));
}

#[test]
fn tuple_to_list_badarg_on_integer() {
    let err = call("tuple_to_list", 1, &[int(5)]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn tuple_to_list_badarg_on_nil() {
    let err = call("tuple_to_list", 1, &[nil()]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn tuple_to_list_badarg_on_atom() {
    let err = call("tuple_to_list", 1, &[atom_term("foo")]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn tuple_to_list_badarg_on_binary() {
    let err = call("tuple_to_list", 1, &[binary(vec![1, 2])]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn tuple_to_list_cost_is_1() {
    assert_eq!(find_bif("tuple_to_list", 1).cost_model.constant(), Some(1));
}

// ---------------------------------------------------------------------------
// erlang:list_to_tuple/1
// ---------------------------------------------------------------------------

#[test]
fn list_to_tuple_empty_list_gives_empty_tuple() {
    // OTP: list_to_tuple([]) -> {}
    let result = call("list_to_tuple", 1, &[nil()]).unwrap();
    assert_eq!(result, tuple(vec![]));
}

#[test]
fn list_to_tuple_single_element() {
    // OTP: list_to_tuple([42]) -> {42}
    let result = call("list_to_tuple", 1, &[cons(int(42), nil())]).unwrap();
    assert_eq!(result, tuple(vec![int(42)]));
}

#[test]
fn list_to_tuple_preserves_element_order() {
    // OTP: list_to_tuple([1,2,3]) -> {1,2,3}
    let l = list_of(&[int(1), int(2), int(3)]);
    let result = call("list_to_tuple", 1, &[l]).unwrap();
    assert_eq!(result, tuple(vec![int(1), int(2), int(3)]));
}

#[test]
fn list_to_tuple_mixed_element_types() {
    // OTP: list_to_tuple([ok, 1]) -> {ok, 1}
    let l = list_of(&[atom_term("ok"), int(1)]);
    let result = call("list_to_tuple", 1, &[l]).unwrap();
    assert_eq!(result, tuple(vec![atom_term("ok"), int(1)]));
}

#[test]
fn list_to_tuple_badarg_on_improper_list() {
    // OTP: list_to_tuple([1 | 2]) -> badarg  (improper list: non-Nil tail)
    let improper = cons(int(1), int(2));
    let err = call("list_to_tuple", 1, &[improper]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn list_to_tuple_badarg_on_integer() {
    let err = call("list_to_tuple", 1, &[int(5)]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn list_to_tuple_badarg_on_atom() {
    let err = call("list_to_tuple", 1, &[atom_term("foo")]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn list_to_tuple_badarg_on_tuple() {
    // A tuple is not a list.
    let err = call("list_to_tuple", 1, &[tuple(vec![int(1)])]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn list_to_tuple_roundtrip_with_tuple_to_list() {
    // tuple_to_list and list_to_tuple are inverses.
    let original = tuple(vec![int(1), int(2), int(3)]);
    let as_list = call("tuple_to_list", 1, std::slice::from_ref(&original)).unwrap();
    let back = call("list_to_tuple", 1, &[as_list]).unwrap();
    assert_eq!(back, original);
}

#[test]
fn list_to_tuple_cost_is_1() {
    assert_eq!(find_bif("list_to_tuple", 1).cost_model.constant(), Some(1));
}

// ---------------------------------------------------------------------------
// erlang:size/1
// ---------------------------------------------------------------------------

#[test]
fn size_of_empty_tuple_is_zero() {
    // OTP: size({}) -> 0
    let result = call("size", 1, &[tuple(vec![])]).unwrap();
    assert_eq!(result, int(0));
}

#[test]
fn size_of_three_element_tuple_is_three() {
    // OTP: size({a,b,c}) -> 3
    let t = tuple(vec![atom_term("a"), atom_term("b"), atom_term("c")]);
    let result = call("size", 1, &[t]).unwrap();
    assert_eq!(result, int(3));
}

#[test]
fn size_of_empty_binary_is_zero() {
    // OTP: size(<<>>) -> 0
    let result = call("size", 1, &[binary(vec![])]).unwrap();
    assert_eq!(result, int(0));
}

#[test]
fn size_of_four_byte_binary_is_four() {
    // OTP: size(<<1,2,3,4>>) -> 4
    let result = call("size", 1, &[binary(vec![1, 2, 3, 4])]).unwrap();
    assert_eq!(result, int(4));
}

#[test]
fn size_badarg_on_integer() {
    // OTP: size(42) -> badarg
    let err = call("size", 1, &[int(42)]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn size_badarg_on_atom() {
    let err = call("size", 1, &[atom_term("hello")]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn size_badarg_on_list() {
    // Lists are not tuples or binaries.
    let err = call("size", 1, &[cons(int(1), nil())]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn size_badarg_on_nil() {
    // [] is not a tuple or binary.
    let err = call("size", 1, &[nil()]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn size_badarg_on_float() {
    let err = call("size", 1, &[float(1.5)]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn size_cost_is_1() {
    assert_eq!(find_bif("size", 1).cost_model.constant(), Some(1));
}

// ---------------------------------------------------------------------------
// erlang:byte_size/1
// ---------------------------------------------------------------------------

#[test]
fn byte_size_of_empty_binary_is_zero() {
    // OTP: byte_size(<<>>) -> 0
    let result = call("byte_size", 1, &[binary(vec![])]).unwrap();
    assert_eq!(result, int(0));
}

#[test]
fn byte_size_of_single_byte_binary_is_one() {
    // OTP: byte_size(<<255>>) -> 1
    let result = call("byte_size", 1, &[binary(vec![255])]).unwrap();
    assert_eq!(result, int(1));
}

#[test]
fn byte_size_of_three_byte_binary_is_three() {
    // OTP: byte_size(<<1,2,3>>) -> 3
    let result = call("byte_size", 1, &[binary(vec![1, 2, 3])]).unwrap();
    assert_eq!(result, int(3));
}

#[test]
fn byte_size_badarg_on_tuple() {
    let err = call("byte_size", 1, &[tuple(vec![int(1)])]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn byte_size_badarg_on_integer() {
    let err = call("byte_size", 1, &[int(10)]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn byte_size_badarg_on_atom() {
    let err = call("byte_size", 1, &[atom_term("bin")]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn byte_size_badarg_on_list() {
    let err = call("byte_size", 1, &[cons(int(1), nil())]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn byte_size_cost_is_1() {
    assert_eq!(find_bif("byte_size", 1).cost_model.constant(), Some(1));
}

// ---------------------------------------------------------------------------
// erlang:bit_size/1
// ---------------------------------------------------------------------------

#[test]
fn bit_size_of_empty_binary_is_zero() {
    // OTP: bit_size(<<>>) -> 0
    let result = call("bit_size", 1, &[binary(vec![])]).unwrap();
    assert_eq!(result, int(0));
}

#[test]
fn bit_size_of_single_byte_binary_is_eight() {
    // OTP: bit_size(<<0>>) -> 8
    let result = call("bit_size", 1, &[binary(vec![0])]).unwrap();
    assert_eq!(result, int(8));
}

#[test]
fn bit_size_of_three_byte_binary_is_twenty_four() {
    // OTP: bit_size(<<1,2,3>>) -> 24
    let result = call("bit_size", 1, &[binary(vec![1, 2, 3])]).unwrap();
    assert_eq!(result, int(24));
}

#[test]
fn bit_size_of_ten_byte_binary_is_eighty() {
    // OTP: bit_size(<<0:80>>) -> 80
    let result = call("bit_size", 1, &[binary(vec![0u8; 10])]).unwrap();
    assert_eq!(result, int(80));
}

#[test]
fn bit_size_badarg_on_tuple() {
    let err = call("bit_size", 1, &[tuple(vec![int(1)])]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn bit_size_badarg_on_integer() {
    let err = call("bit_size", 1, &[int(8)]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn bit_size_badarg_on_atom() {
    let err = call("bit_size", 1, &[atom_term("bits")]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn bit_size_badarg_on_nil() {
    let err = call("bit_size", 1, &[nil()]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn bit_size_cost_is_1() {
    assert_eq!(find_bif("bit_size", 1).cost_model.constant(), Some(1));
}

// ---------------------------------------------------------------------------
// map BIFs: badmap on non-map argument
// ---------------------------------------------------------------------------

fn map_term(pairs: Vec<(Term, Term)>) -> Term {
    Term::Map(pairs)
}

/// Assert an exception is `error:{badmap, Expected}`.
fn assert_badmap(ex: &(ExceptionSpec, Option<Term>), expected: &Term) {
    assert_eq!(ex.0, ExceptionSpec::Badmap, "selected error spec is badmap");
    assert_eq!(
        ex.1.as_ref(),
        Some(expected),
        "badmap retains the exact offending value"
    );
}

#[allow(
    clippy::result_large_err,
    reason = "the test observes the exact owned offending value inline"
)]
fn call_with_exception_value(
    function: &str,
    args: &[Term],
) -> Result<Term, (ExceptionSpec, Option<Term>)> {
    selected_bif::call_with_exception_value(
        &dreamvm_bif_erlang::BifTable::new(),
        "erlang",
        function,
        args,
    )
}

// erlang:map_size/1 on a non-map raises {badmap, Map}.
// OTP ref: erl_map.c:146-153.
#[test]
fn map_size_badmap_on_non_map() {
    let arg = int(42);
    let err = call_with_exception_value("map_size", std::slice::from_ref(&arg)).unwrap_err();
    assert_badmap(&err, &arg);
}

#[test]
fn map_size_ok_on_map() {
    let m = map_term(vec![(atom_term("a"), int(1)), (atom_term("b"), int(2))]);
    let result = call("map_size", 1, &[m]).unwrap();
    assert_eq!(result, int(2));
}

// erlang:map_get/2 on a non-map raises {badmap, Map}.
// OTP ref: erl_map.c:250-263.
#[test]
fn map_get_badmap_on_non_map() {
    let arg = atom_term("not_a_map");
    let err = call_with_exception_value("map_get", &[atom_term("k"), arg.clone()]).unwrap_err();
    assert_badmap(&err, &arg);
}

// erlang:is_map_key/2 on a non-map raises {badmap, Map}.
// OTP ref: erl_map.c:1185-1190.
#[test]
fn is_map_key_badmap_on_non_map() {
    let arg = nil();
    let err = call_with_exception_value("is_map_key", &[atom_term("k"), arg.clone()]).unwrap_err();
    assert_badmap(&err, &arg);
}
