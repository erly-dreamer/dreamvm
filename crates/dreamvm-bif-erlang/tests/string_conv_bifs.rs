//! Selected string, charlist, iolist, and NIF-sentinel BIF contracts:
//!   `erlang:atom_to_list/1`, `erlang:list_to_atom/1`,
//!   `erlang:integer_to_list/1`,
//!   `erlang:display/1`, `erlang:nif_error/1`, `erlang:nif_error/2`.
//!
//! Coverage:
//! - Happy paths: canonical inputs return OTP-correct results.
//! - Edge cases: empty atom, empty list, zero, negative integer, unicode,
//!   deep iolist.
//! - badarg paths: each BIF on a type it must reject.
//! - Cost assertions: canonical providers retain their declared costs.

use dreamvm_bif_erlang::BIF_REGISTRY;
use dreamvm_bif_traits::ExceptionSpec;
use erly_etf::Term;

#[path = "support/selected_bif.rs"]
mod selected_bif;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers (mirrors data_bifs.rs conventions)
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    if let Ok(n) = u8::try_from(n) {
        Term::SmallInteger(n)
    } else {
        Term::Integer(i32::try_from(n).expect("fixture integer fits ETF"))
    }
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

/// Build a charlist (list of codepoints as Int terms) from a &str.
fn charlist(s: &str) -> Term {
    let codepoints: Vec<Term> = s.chars().map(|c| int(c as i64)).collect();
    list_of(&codepoints)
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
// erlang:atom_to_list/1
// ---------------------------------------------------------------------------

#[test]
fn atom_to_list_simple_atom() {
    // OTP: atom_to_list(hello) -> [104,101,108,108,111]
    let result = call("atom_to_list", 1, &[atom_term("hello")]).unwrap();
    assert_eq!(result, charlist("hello"));
}

#[test]
fn atom_to_list_empty_atom_gives_nil() {
    // OTP: atom_to_list('') -> []
    let result = call("atom_to_list", 1, &[atom_term("")]).unwrap();
    assert_eq!(result, nil());
}

#[test]
fn atom_to_list_single_char_atom() {
    // OTP: atom_to_list(a) -> [97]
    let result = call("atom_to_list", 1, &[atom_term("a")]).unwrap();
    assert_eq!(result, charlist("a"));
}

#[test]
fn atom_to_list_true_atom() {
    // OTP: atom_to_list(true) -> [116,114,117,101]
    let result = call("atom_to_list", 1, &[atom_term("true")]).unwrap();
    assert_eq!(result, charlist("true"));
}

#[test]
fn atom_to_list_badarg_on_integer() {
    let err = call("atom_to_list", 1, &[int(42)]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn atom_to_list_badarg_on_list() {
    let err = call("atom_to_list", 1, &[cons(int(97), nil())]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn atom_to_list_badarg_on_binary() {
    let err = call("atom_to_list", 1, &[binary(vec![97, 98])]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn atom_to_list_cost_is_1() {
    assert_eq!(find_bif("atom_to_list", 1).cost_model.constant(), Some(1));
}

// ---------------------------------------------------------------------------
// erlang:list_to_atom/1 -- registration contract only
// ---------------------------------------------------------------------------
//
// Atom conversion uses the canonical process-scoped provider so newly
// interned names and existing-atom checks share the VM atom table.

#[test]
fn list_to_atom_registration_exists() {
    for (function, arity, cost) in [
        ("list_to_atom", 1, 1),
        ("list_to_existing_atom", 1, 1),
        ("binary_to_atom", 1, 3),
        ("binary_to_atom", 2, 1),
        ("binary_to_existing_atom", 1, 3),
        ("binary_to_existing_atom", 2, 1),
    ] {
        let entry = dreamvm_bif_erlang::SELECTED_PROCESS_BIF_REGISTRY
            .iter()
            .find(|entry| {
                entry.module == "erlang" && entry.function == function && entry.arity == arity
            })
            .expect("canonical atom conversion registration");
        assert_eq!(entry.cost_model.constant(), Some(cost));
    }
}

// ---------------------------------------------------------------------------
// erlang:integer_to_list/1
// ---------------------------------------------------------------------------

#[test]
fn integer_to_list_zero() {
    // OTP: integer_to_list(0) -> "0" = [48]
    let result = call("integer_to_list", 1, &[int(0)]).unwrap();
    assert_eq!(result, charlist("0"));
}

#[test]
fn integer_to_list_positive() {
    // OTP: integer_to_list(42) -> "42" = [52,50]
    let result = call("integer_to_list", 1, &[int(42)]).unwrap();
    assert_eq!(result, charlist("42"));
}

#[test]
fn integer_to_list_negative() {
    // OTP: integer_to_list(-7) -> "-7" = [45,55]
    let result = call("integer_to_list", 1, &[int(-7)]).unwrap();
    assert_eq!(result, charlist("-7"));
}

#[test]
fn integer_to_list_large_positive() {
    // OTP: integer_to_list(1000000) -> "1000000"
    let result = call("integer_to_list", 1, &[int(1_000_000)]).unwrap();
    assert_eq!(result, charlist("1000000"));
}

#[test]
fn integer_to_list_badarg_on_atom() {
    let err = call("integer_to_list", 1, &[atom_term("foo")]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn integer_to_list_badarg_on_float() {
    let err = call(
        "integer_to_list",
        1,
        &[Term::Float(
            erly_etf::EtfFloat::try_from(std::f64::consts::PI).expect("finite fixture float"),
        )],
    )
    .unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn integer_to_list_badarg_on_list() {
    let err = call("integer_to_list", 1, &[cons(int(1), nil())]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn integer_to_list_cost_is_1() {
    assert_eq!(
        find_bif("integer_to_list", 1).cost_model.constant(),
        Some(1)
    );
}

// ---------------------------------------------------------------------------
// erlang:integer_to_list/2 (base form)
//
// Differential against OTP 29.0.5 `erlang:integer_to_list/2`:
//   integer_to_list(130, 16)  -> "82"
//   integer_to_list(255, 16)  -> "FF"   (uppercase digits)
//   integer_to_list(-255, 16) -> "-FF"
//   integer_to_list(0, 16)    -> "0"
//   integer_to_list(5, 2)     -> "101"
//   integer_to_list(35, 36)   -> "Z"    (max base)
//   integer_to_list(255, 1)   -> badarg (base < 2)
//   integer_to_list(255, 37)  -> badarg (base > 36)
//   integer_to_list(foo, 16)  -> badarg (non-integer)
//   integer_to_list(255, foo) -> badarg (non-integer base)
//
// This is the BIF that OTP's io_lib_format:unprefixed_integer/6 calls for
// `~b`/`~B` with an explicit base (e.g. `io_lib:format("~2.16.0b", [130])`);
// its absence made the base-conversion controls raise `bad argument`.
// ---------------------------------------------------------------------------

#[test]
fn integer_to_list_2_base16() {
    let result = call("integer_to_list", 2, &[int(130), int(16)]).unwrap();
    assert_eq!(result, charlist("82"));
}

#[test]
fn integer_to_list_2_base16_uppercase_digits() {
    let result = call("integer_to_list", 2, &[int(255), int(16)]).unwrap();
    assert_eq!(result, charlist("FF"));
}

#[test]
fn integer_to_list_2_negative() {
    let result = call("integer_to_list", 2, &[int(-255), int(16)]).unwrap();
    assert_eq!(result, charlist("-FF"));
}

#[test]
fn integer_to_list_2_zero() {
    let result = call("integer_to_list", 2, &[int(0), int(16)]).unwrap();
    assert_eq!(result, charlist("0"));
}

#[test]
fn integer_to_list_2_base2() {
    // OTP: integer_to_list(5, 2) -> "101"
    let result = call("integer_to_list", 2, &[int(5), int(2)]).unwrap();
    assert_eq!(result, charlist("101"));
}

#[test]
fn integer_to_list_2_base36_max_digit() {
    // OTP: integer_to_list(35, 36) -> "Z"
    let result = call("integer_to_list", 2, &[int(35), int(36)]).unwrap();
    assert_eq!(result, charlist("Z"));
}

#[test]
fn integer_to_list_2_base_too_small_is_badarg() {
    let err = call("integer_to_list", 2, &[int(255), int(1)]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn integer_to_list_2_base_too_large_is_badarg() {
    let err = call("integer_to_list", 2, &[int(255), int(37)]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn integer_to_list_2_non_integer_value_is_badarg() {
    let err = call("integer_to_list", 2, &[atom_term("foo"), int(16)]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn integer_to_list_2_non_integer_base_is_badarg() {
    let err = call("integer_to_list", 2, &[int(255), atom_term("foo")]).unwrap_err();
    assert_eq!(err, ExceptionSpec::Badarg);
}

#[test]
fn integer_to_list_2_cost_is_1() {
    assert_eq!(
        find_bif("integer_to_list", 2).cost_model.constant(),
        Some(1)
    );
}

fn display(args: &[Term]) -> Result<Term, String> {
    let mut harness = dreamvm_test_harness::Harness::new();
    harness
        .load_fixture("fun_call_test")
        .expect("real selected apply wrapper");
    let value = harness
        .call(
            "fun_call_test",
            "apply_local",
            &[
                Term::Export(erly_etf::Export {
                    module: "erlang".parse().unwrap(),
                    function: "display".parse().unwrap(),
                    arity: 1,
                }),
                Term::List {
                    elements: args.to_vec(),
                    tail: Box::new(Term::Nil),
                },
            ],
        )
        .result
        .map_err(|error| error.to_string())?;
    dreamvm_etf::owned_to_etf(value).map_err(|error| error.to_string())
}

// ---------------------------------------------------------------------------
// erlang:display/1
// ---------------------------------------------------------------------------

#[test]
fn display_returns_true_for_any_term() {
    // OTP: display(_) always returns true.
    // We can't easily capture stdout in a unit test, but we can verify
    // the return value is `true`.
    let result = display(&[int(42)]).unwrap();
    assert_eq!(result, atom_term("true"));
}

#[test]
fn display_returns_true_for_atom() {
    let result = display(&[atom_term("hello")]).unwrap();
    assert_eq!(result, atom_term("true"));
}

#[test]
fn display_returns_true_for_empty_list() {
    let result = display(&[nil()]).unwrap();
    assert_eq!(result, atom_term("true"));
}

#[test]
fn display_returns_true_for_binary() {
    let result = display(&[binary(vec![1, 2, 3])]).unwrap();
    assert_eq!(result, atom_term("true"));
}

#[test]
fn display_cost_is_1() {
    assert_eq!(find_bif("display", 1).cost_model.constant(), Some(1));
}

// ---------------------------------------------------------------------------
// iolist depth and reduction charging
//
// `erts_iolist_size` and `erts_iolist_to_buf` walk with an explicit `ESTACK`
// and impose no depth limit, so DREAM cannot impose one either: putting the
// input's nesting on the scheduler thread's stack aborts the OS process
// instead of raising something a BEAM program can catch.
//
// The same walk decrements one yield count per cons cell and converts the
// total with `(yc - 1) / ERTS_IOLIST_SIZE_YIELDS_COUNT_PER_RED + 1`
// (`erl_iolist.c`), i.e. eight cells per reduction with a one-reduction floor.
// ---------------------------------------------------------------------------

/// Build `[[[...[<<"x">>]...]]]` nested `depth` levels deep.
fn nested_iolist(depth: usize) -> Term {
    let mut t = Term::Binary(b"x".to_vec());
    for _ in 0..depth {
        t = cons(t, nil());
    }
    t
}

#[test]
fn iolist_size_deep_nesting_does_not_use_the_native_stack() {
    let input = nested_iolist(200_000);
    let result = call("iolist_size", 1, &[input]).expect("deeply nested iolist");
    assert_eq!(result, int(1));
}

#[test]
fn iolist_walk_charges_one_reduction_per_eight_cells() {
    // A bare binary visits one element whatever its size, so it charges the
    // floor -- not `byte_size/8`, which a `len(arg1)` descriptor would give.
    let (result, reductions) = selected_bif::call_with_reductions(
        &dreamvm_bif_erlang::BifTable::new(),
        "erlang",
        "iolist_size",
        &[Term::Binary(vec![0u8; 64 * 1024])],
    );
    result.expect("binary iodata");
    assert_eq!(reductions, 1);

    // A flat list of 800 bytes visits 800 cons cells plus the terminating
    // `[]`: (801 - 1) / 8 + 1.
    let flat = (0..800).rev().fold(nil(), |t, i| cons(int(i % 256), t));
    let (result, reductions) = selected_bif::call_with_reductions(
        &dreamvm_bif_erlang::BifTable::new(),
        "erlang",
        "iolist_size",
        std::slice::from_ref(&flat),
    );
    result.expect("flat iodata");
    assert_eq!(reductions, 101);

    // Empty heads add no visit; each nonempty nested list has its own tail.
    // OTP erl_iolist.c decrements yc for cons cells and final tails only.
    for (head, size, expected_charge) in [(nil(), 0, 2), (list_of(&[int(1)]), 8, 4)] {
        let input = list_of(&vec![head; 8]);
        let (result, reductions) = selected_bif::call_with_reductions(
            &dreamvm_bif_erlang::BifTable::new(),
            "erlang",
            "iolist_size",
            &[input],
        );
        assert_eq!(result.unwrap(), int(size));
        assert_eq!(reductions, expected_charge);
    }
}

#[test]
fn iolist_walk_charges_the_work_that_found_a_bad_element() {
    // OTP's `L_return` bumps reductions on the type-error exit too.
    let bad = (0..800)
        .rev()
        .fold(cons(atom_term("nope"), nil()), |t, i| cons(int(i % 256), t));
    let (result, reductions) = selected_bif::call_with_reductions(
        &dreamvm_bif_erlang::BifTable::new(),
        "erlang",
        "iolist_size",
        &[bad],
    );
    assert_eq!(result.unwrap_err(), ExceptionSpec::Badarg);
    assert_eq!(reductions, 101);
}
