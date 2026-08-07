//! Tests for the string/charlist/iolist/NIF-sentinel BIFs added in v0.5 Phase 2:
//!   `erlang:atom_to_list/1`, `erlang:list_to_atom/1`,
//!   `erlang:integer_to_list/1`, `erlang:iolist_to_binary/1`,
//!   `erlang:display/1`, `erlang:nif_error/1`, `erlang:nif_error/2`.
//!
//! Coverage:
//! - Happy paths: canonical inputs return OTP-correct results.
//! - Edge cases: empty atom, empty list, zero, negative integer, unicode,
//!   deep iolist, bare binary.
//! - badarg paths: each BIF on a type it must reject.
//! - Cost assertions: all BIFs registered with cost = 1.

mod mock_interner;

use dreamvm_bif_erlang::BIF_REGISTRY;
use dreamvm_error::Class;
use dreamvm_term::Term;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers (mirrors data_bifs.rs conventions)
// ---------------------------------------------------------------------------

fn int(n: i64) -> Term {
    Term::from(n)
}

fn atom_term(name: &str) -> Term {
    let a = Atom::from_utf8(name.as_bytes()).expect("valid ASCII atom");
    Term::atom(a)
}

fn nil() -> Term {
    Term::nil()
}

fn cons(head: Term, tail: Term) -> Term {
    Term::cons(head, tail)
}

fn binary(bytes: Vec<u8>) -> Term {
    Term::binary(bytes)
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

fn call(function: &str, arity: u32, args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
    (find_bif(function, arity).func)(args).into_sync_result()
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
    assert_eq!(err.class, Class::Error);
}

#[test]
fn atom_to_list_badarg_on_list() {
    let err = call("atom_to_list", 1, &[cons(int(97), nil())]).unwrap_err();
    assert_eq!(err.class, Class::Error);
}

#[test]
fn atom_to_list_badarg_on_binary() {
    let err = call("atom_to_list", 1, &[binary(vec![97, 98])]).unwrap_err();
    assert_eq!(err.class, Class::Error);
}

#[test]
fn atom_to_list_cost_is_1() {
    assert_eq!(find_bif("atom_to_list", 1).cost_model.constant(), Some(1));
}

// ---------------------------------------------------------------------------
// erlang:list_to_atom/1 -- registration contract only
// ---------------------------------------------------------------------------
//
// `list_to_atom/1`'s real work moved to the interp intercept
// (`dreamvm-interp::dispatch::runtime_atom`) so it interns into the node-global
// atom table (DREAM's `erts_atom_table` analogue) -- the prerequisite for
// `list_to_existing_atom/1` raising `badarg` on an absent atom. The `#[bif]`
// registration is KEPT as a misroute stub: the BEAM compiler emits a `bif1`
// opcode for `list_to_atom`, and the IR lowerer resolves that opcode to a
// `BifRef` at LOAD time -- without the registration, every module that calls
// `list_to_atom` (e.g. `erl_scan`) fails to load with `UnknownBif`. We assert
// the registration exists here (the load-time contract); the conversion
// BEHAVIOUR is covered by `dispatch::runtime_atom`'s unit tests against a real
// node `AtomTable`. Calling the stub body directly would raise
// `dream_atom_misroute`, by design -- so this file no longer exercises results.

#[test]
fn list_to_atom_registration_exists() {
    // The load-time BifRef-resolution contract: a `bif1 list_to_atom` opcode
    // must resolve, or modules like erl_scan fail to load.
    assert_eq!(find_bif("list_to_atom", 1).cost_model.constant(), Some(1));
    assert_eq!(
        find_bif("list_to_existing_atom", 1).cost_model.constant(),
        Some(1)
    );
    assert_eq!(find_bif("binary_to_atom", 1).cost_model.constant(), Some(1));
    assert_eq!(find_bif("binary_to_atom", 2).cost_model.constant(), Some(1));
    assert_eq!(
        find_bif("binary_to_existing_atom", 1).cost_model.constant(),
        Some(1)
    );
    assert_eq!(
        find_bif("binary_to_existing_atom", 2).cost_model.constant(),
        Some(1)
    );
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
    assert_eq!(err.class, Class::Error);
}

#[test]
fn integer_to_list_badarg_on_float() {
    let err = call("integer_to_list", 1, &[Term::from(std::f64::consts::PI)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
}

#[test]
fn integer_to_list_badarg_on_list() {
    let err = call("integer_to_list", 1, &[cons(int(1), nil())]).unwrap_err();
    assert_eq!(err.class, Class::Error);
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
    assert_eq!(err.class, Class::Error);
}

#[test]
fn integer_to_list_2_base_too_large_is_badarg() {
    let err = call("integer_to_list", 2, &[int(255), int(37)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
}

#[test]
fn integer_to_list_2_non_integer_value_is_badarg() {
    let err = call("integer_to_list", 2, &[atom_term("foo"), int(16)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
}

#[test]
fn integer_to_list_2_non_integer_base_is_badarg() {
    let err = call("integer_to_list", 2, &[int(255), atom_term("foo")]).unwrap_err();
    assert_eq!(err.class, Class::Error);
}

#[test]
fn integer_to_list_2_cost_is_1() {
    assert_eq!(
        find_bif("integer_to_list", 2).cost_model.constant(),
        Some(1)
    );
}

// ---------------------------------------------------------------------------
// erlang:iolist_to_binary/1
// ---------------------------------------------------------------------------

#[test]
fn iolist_to_binary_empty_list_gives_empty_binary() {
    // OTP: iolist_to_binary([]) -> <<>>
    let result = call("iolist_to_binary", 1, &[nil()]).unwrap();
    assert_eq!(result, binary(vec![]));
}

#[test]
fn iolist_to_binary_flat_byte_list() {
    // OTP: iolist_to_binary([1,2,3]) -> <<1,2,3>>
    let l = list_of(&[int(1), int(2), int(3)]);
    let result = call("iolist_to_binary", 1, &[l]).unwrap();
    assert_eq!(result, binary(vec![1, 2, 3]));
}

#[test]
fn iolist_to_binary_bare_binary_passthrough() {
    // OTP: iolist_to_binary(<<1,2>>) -> <<1,2>>  (bare binary is valid iodata)
    let b = binary(vec![1, 2]);
    let result = call("iolist_to_binary", 1, std::slice::from_ref(&b)).unwrap();
    assert_eq!(result, b);
}

#[test]
fn iolist_to_binary_list_containing_binary() {
    // OTP: iolist_to_binary([<<1,2>>, 3]) -> <<1,2,3>>
    let l = list_of(&[binary(vec![1, 2]), int(3)]);
    let result = call("iolist_to_binary", 1, &[l]).unwrap();
    assert_eq!(result, binary(vec![1, 2, 3]));
}

#[test]
fn iolist_to_binary_nested_list() {
    // OTP: iolist_to_binary([[1,2],[3,4]]) -> <<1,2,3,4>>
    let inner1 = list_of(&[int(1), int(2)]);
    let inner2 = list_of(&[int(3), int(4)]);
    let outer = list_of(&[inner1, inner2]);
    let result = call("iolist_to_binary", 1, &[outer]).unwrap();
    assert_eq!(result, binary(vec![1, 2, 3, 4]));
}

#[test]
fn iolist_to_binary_badarg_on_out_of_range_byte() {
    // OTP: iolist_to_binary([256]) -> badarg  (byte must be 0..=255)
    let l = list_of(&[int(256)]);
    let err = call("iolist_to_binary", 1, &[l]).unwrap_err();
    assert_eq!(err.class, Class::Error);
}

#[test]
fn iolist_to_binary_badarg_on_atom_element() {
    // OTP: iolist_to_binary([ok]) -> badarg  (atoms are not valid iolist elements)
    let l = list_of(&[atom_term("ok")]);
    let err = call("iolist_to_binary", 1, &[l]).unwrap_err();
    assert_eq!(err.class, Class::Error);
}

#[test]
fn iolist_to_binary_badarg_on_integer_top_level() {
    // OTP: iolist_to_binary(42) -> badarg  (integer is not iodata)
    let err = call("iolist_to_binary", 1, &[int(42)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
}

#[test]
fn iolist_to_binary_cost_is_1() {
    assert_eq!(
        find_bif("iolist_to_binary", 1).cost_model.constant(),
        Some(1)
    );
}

// ---------------------------------------------------------------------------
// erlang:display/1
// ---------------------------------------------------------------------------

#[test]
fn display_returns_true_for_any_term() {
    // OTP: display(_) always returns true.
    // We can't easily capture stdout in a unit test, but we can verify
    // the return value is `true`.
    let result = call("display", 1, &[int(42)]).unwrap();
    assert_eq!(result, atom_term("true"));
}

#[test]
fn display_returns_true_for_atom() {
    let result = call("display", 1, &[atom_term("hello")]).unwrap();
    assert_eq!(result, atom_term("true"));
}

#[test]
fn display_returns_true_for_empty_list() {
    let result = call("display", 1, &[nil()]).unwrap();
    assert_eq!(result, atom_term("true"));
}

#[test]
fn display_returns_true_for_binary() {
    let result = call("display", 1, &[binary(vec![1, 2, 3])]).unwrap();
    assert_eq!(result, atom_term("true"));
}

#[test]
fn display_cost_is_1() {
    assert_eq!(find_bif("display", 1).cost_model.constant(), Some(1));
}

// ---------------------------------------------------------------------------
// erlang:nif_error/1 and erlang:nif_error/2
// ---------------------------------------------------------------------------

#[test]
fn nif_error_1_raises_error_with_reason() {
    // OTP: nif_error(not_loaded) raises error:not_loaded
    let err = call("nif_error", 1, &[atom_term("not_loaded")]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, atom_term("not_loaded"));
}

#[test]
fn nif_error_1_raises_error_with_tuple_reason() {
    // OTP: nif_error({badarg, foo}) raises error:{badarg, foo}
    let reason = Term::tuple(vec![atom_term("badarg"), atom_term("foo")]);
    let err = call("nif_error", 1, std::slice::from_ref(&reason)).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, reason);
}

#[test]
fn nif_error_2_raises_error_with_reason_args_carried_for_stacktrace() {
    // OTP nif_error/2: raises error:Reason with Args shaping the top stacktrace
    // frame (EXF_ARGLIST, same as error/2). The caught reason is still Reason --
    // Args is for the stacktrace, not for the exception value.
    let reason = atom_term("undef");
    let args = nil();
    let err = call("nif_error", 2, &[reason.clone(), args]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, reason);
    // Args is wired through (EXF_ARGLIST path, same as error/2).
    assert!(
        err.top_frame_args.is_some(),
        "nif_error/2 must set top_frame_args for stacktrace materialisation"
    );
}

#[test]
fn nif_error_2_args_list_becomes_top_frame_args() {
    // When Args is a non-empty list, it surfaces as the top frame's arg list
    // in the caught stacktrace, not as the reason.
    let reason = atom_term("badarg");
    let args = Term::cons(atom_term("foo"), nil());
    let err = call("nif_error", 2, &[reason.clone(), args.clone()]).unwrap_err();
    assert_eq!(
        err.value, reason,
        "reason must be Reason, not {{Args, Reason}}"
    );
    let top = err
        .top_frame_args
        .as_deref()
        .expect("top_frame_args must be set");
    assert_eq!(*top, args, "top_frame_args must hold the Args list");
}

#[test]
fn nif_error_1_cost_is_1() {
    assert_eq!(find_bif("nif_error", 1).cost_model.constant(), Some(1));
}

#[test]
fn nif_error_2_cost_is_1() {
    assert_eq!(find_bif("nif_error", 2).cost_model.constant(), Some(1));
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
    let mut t = Term::binary(b"x".to_vec());
    for _ in 0..depth {
        t = Term::cons(t, nil());
    }
    t
}

#[test]
fn iolist_to_binary_deep_nesting_does_not_use_the_native_stack() {
    let input = nested_iolist(200_000);
    let result = call("iolist_to_binary", 1, &[input]).expect("deeply nested iolist");
    match result.view() {
        dreamvm_term::ReprView::Binary(b) => assert_eq!(b, b"x"),
        other => panic!("expected <<\"x\">>, got {other:?}"),
    }
}

#[test]
fn iolist_size_deep_nesting_does_not_use_the_native_stack() {
    let input = nested_iolist(200_000);
    let result = call("iolist_size", 1, &[input]).expect("deeply nested iolist");
    assert_eq!(result, int(1));
}

#[test]
fn iolist_walk_charges_one_reduction_per_eight_cells() {
    use dreamvm_error::extra_reductions::take_extra_reductions;

    // A bare binary visits one element whatever its size, so it charges the
    // floor -- not `byte_size/8`, which a `len(arg1)` descriptor would give.
    let _ = take_extra_reductions();
    call("iolist_size", 1, &[Term::binary(vec![0u8; 64 * 1024])]).expect("binary iodata");
    assert_eq!(take_extra_reductions(), 1);

    // A flat list of 800 bytes visits 800 cons cells plus the terminating
    // `[]`: (801 - 1) / 8 + 1.
    let flat = (0..800)
        .rev()
        .fold(nil(), |t, i| Term::cons(int(i % 256), t));
    let _ = take_extra_reductions();
    call("iolist_size", 1, std::slice::from_ref(&flat)).expect("flat iodata");
    assert_eq!(take_extra_reductions(), 101);

    // `iolist_to_binary/1` walks the same structure and charges the same.
    let _ = take_extra_reductions();
    call("iolist_to_binary", 1, &[flat]).expect("flat iodata");
    assert_eq!(take_extra_reductions(), 101);
}

#[test]
fn iolist_walk_charges_the_work_that_found_a_bad_element() {
    use dreamvm_error::extra_reductions::take_extra_reductions;

    // OTP's `L_return` bumps reductions on the type-error exit too.
    let bad = (0..800)
        .rev()
        .fold(Term::cons(atom_term("nope"), nil()), |t, i| {
            Term::cons(int(i % 256), t)
        });
    let _ = take_extra_reductions();
    call("iolist_size", 1, &[bad]).expect_err("atom is not iodata");
    assert_eq!(take_extra_reductions(), 101);
}
