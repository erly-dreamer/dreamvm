//! Edge-case behaviour for `append/1` (improper inner lists) and `seq/2,3`
//! (i64 overflow), verified against OTP 28.3.
//!
//! These use constructed inputs (improper lists / extreme integers) that the
//! term-notation oracle cannot easily express, and pin DREAM to OTP-observed
//! results.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use dreamvm_bif_lists::BifTable;
use dreamvm_error::Class;
use dreamvm_term::Term;

fn int(n: i64) -> Term {
    Term::int(n)
}

fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}

fn nil() -> Term {
    Term::nil()
}

fn cons(head: Term, tail: Term) -> Term {
    Term::cons(head, tail)
}

fn list(elems: Vec<Term>) -> Term {
    let mut tail = nil();
    for e in elems.into_iter().rev() {
        tail = cons(e, tail);
    }
    tail
}

fn call(function: &str, args: &[Term]) -> Result<Term, dreamvm_error::Exception> {
    let table = BifTable::new();
    let bif = table
        .lookup("lists", function, args.len() as u32)
        .unwrap_or_else(|| panic!("lists:{}/{} not in BifTable", function, args.len()));
    table.dispatch(bif, args).map(|br| match br {
        dreamvm_error::NativeOutcome::Return(t) => t,
        dreamvm_error::NativeOutcome::Except(_) => {
            unreachable!("Except is surfaced via the outer Err")
        }
        dreamvm_error::NativeOutcome::Trap(_) => {
            unreachable!(
                "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
            )
        }
        dreamvm_error::NativeOutcome::Yielding(_) => {
            unreachable!("list BIF does not yield CPU continuations")
        }
        dreamvm_error::NativeOutcome::AwaitMailbox(_) => {
            unreachable!("AwaitMailbox unexpected in this test helper")
        }
        dreamvm_error::NativeOutcome::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    })
}

// ---------------------------------------------------------------------------
// append/1 -- tolerate improper inner lists (F-0015), per OTP lists.erl:251
// ---------------------------------------------------------------------------

#[test]
fn append_single_improper_inner_returned_as_is() {
    // OTP: lists:append([[1|2]]) -> [1|2]  (append([E]) -> E).
    let improper = cons(int(1), int(2));
    let r = call("append", &[list(vec![improper.clone()])]).unwrap();
    assert_eq!(r, improper);
}

#[test]
fn append_single_non_list_element_returned_as_is() {
    // OTP: lists:append([5]) -> 5 and lists:append([abc]) -> abc.
    assert_eq!(call("append", &[list(vec![int(5)])]).unwrap(), int(5));
    assert_eq!(
        call("append", &[list(vec![atom("abc")])]).unwrap(),
        atom("abc")
    );
}

#[test]
fn append_trailing_improper_inner_flows_through() {
    // OTP: lists:append([[1, 2], [3|4]]) -> [1, 2, 3|4].
    let tail = cons(int(3), int(4));
    let r = call("append", &[list(vec![list(vec![int(1), int(2)]), tail])]).unwrap();
    let expected = cons(int(1), cons(int(2), cons(int(3), int(4))));
    assert_eq!(r, expected);
}

#[test]
fn append_non_last_improper_inner_raises_badarg() {
    // OTP: lists:append([[1|2], [3]]) -> error:badarg
    // (the `[1|2] ++ [3]` step rejects an improper left operand).
    let improper = cons(int(1), int(2));
    let err = call("append", &[list(vec![improper, list(vec![int(3)])])]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, atom("badarg"));
}

#[test]
fn append_non_list_outer_raises_function_clause() {
    // OTP: lists:append(foo) -> error:function_clause.
    let err = call("append", &[atom("foo")]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, atom("function_clause"));
}

#[test]
fn append_empty_outer_returns_empty() {
    // OTP: lists:append([]) -> [].
    assert_eq!(call("append", &[nil()]).unwrap(), nil());
}

/// A long outer list must not put one native frame per element on the
/// scheduler thread's stack.
///
/// `H ++ append(T)` is body-recursive, and OTP grows that stack on the process
/// heap where only memory bounds it. Mirroring the recursion in Rust instead
/// capped the argument at the thread's stack size and aborted the OS process
/// past it -- not an exception a BEAM program can catch. 200,000 single-element
/// sub-lists overflowed the old shape comfortably.
#[test]
fn append_long_outer_list_does_not_use_the_native_stack() {
    const N: i64 = 200_000;
    let outer = list((0..N).map(|i| list(vec![int(i)])).collect());
    let got = call("append", &[outer]).expect("append/1 over a long outer list");

    // Walk the result rather than building a 200k-element expectation.
    let mut count = 0i64;
    let mut cur = got;
    loop {
        // Consume each cell: cloning a borrowed tail structurally copies the
        // remaining suffix under the safe backend and makes this check O(n^2).
        match cur.into_repr_owned() {
            dreamvm_term::ReprOwned::Nil => break,
            dreamvm_term::ReprOwned::Cons(h, tail) => {
                assert_eq!(h, int(count), "element {count}");
                count += 1;
                cur = tail;
            }
            other => panic!("improper result at {count}: {other:?}"),
        }
    }
    assert_eq!(count, N);
}

/// The deepest `append/2` still runs first, so the reported error is unchanged
/// when more than one element is bad.
///
/// OTP: `lists:append([[1|2], [3|4], [5]])` raises from the *second* element,
/// because `append(T)` is evaluated before the enclosing `++`.
#[test]
fn append_reports_the_innermost_bad_element_first() {
    let first = cons(int(1), int(2));
    let second = cons(int(3), int(4));
    let err = call("append", &[list(vec![first, second, list(vec![int(5)])])]).unwrap_err();
    assert_eq!(err.value, atom("badarg"));
}

// ---------------------------------------------------------------------------
// seq/2,3 -- an unbuildable element COUNT is system_limit
//
// Endpoint magnitude is never the bound: OTP's guards are `is_integer/1` and
// its body arithmetic is arbitrary precision, so a bignum endpoint is an
// ordinary sequence. What OTP cannot survive is building the list, and the
// BEAM error for "cannot allocate" is system_limit -- not badarg, which would
// claim the head guard failed when it did not.
// ---------------------------------------------------------------------------

#[test]
fn seq_2_unbuildable_count_raises_system_limit() {
    // Last - First + 1 is 2^64: one cell past what a u64 count can express.
    let err = call("seq", &[int(i64::MIN), int(i64::MAX)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, atom("system_limit"));
}

#[test]
fn seq_3_unbuildable_count_raises_system_limit() {
    let err = call("seq", &[int(i64::MIN), int(i64::MAX), int(1)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, atom("system_limit"));
}

#[test]
fn seq_3_normal_small_range_unaffected() {
    // Regression guard: ordinary ranges still work.
    // OTP: lists:seq(1, 5, 2) -> [1, 3, 5].
    let r = call("seq", &[int(1), int(5), int(2)]).unwrap();
    assert_eq!(r, list(vec![int(1), int(3), int(5)]));
}

// ---------------------------------------------------------------------------
// seq/2,3 -- large (>2^60) endpoints/increment are valid integers, not
// badarg. After the narrow-Term flip (ADR 0013) an i64 outside the i61
// immediate range is a boxed bignum (ReprView::BigInt), so the seq guards
// must accept it -- the small/big boundary is non-observable. Pre-fix the
// First/Last/Inc match arms saw only ReprView::Int and wrongly badarg'd.
// Probed on OTP 29.0.5:
//   lists:seq(1 bsl 61, (1 bsl 61) + 3)
//     -> [2305843009213693952, ..., 2305843009213693955]
//   lists:seq(1 bsl 61, (1 bsl 61) + 10, 5)
//     -> [2305843009213693952, 2305843009213693957, 2305843009213693962]
// ---------------------------------------------------------------------------

#[test]
fn seq_2_large_bignum_endpoints_return_list() {
    let base: i64 = 1 << 61; // out of i61 immediate range -> boxed bignum
    let r = call("seq", &[int(base), int(base + 3)]).unwrap();
    assert_eq!(
        r,
        list(vec![int(base), int(base + 1), int(base + 2), int(base + 3),])
    );
}

#[test]
fn seq_3_large_bignum_endpoints_and_inc_return_list() {
    let base: i64 = 1 << 61;
    let r = call("seq", &[int(base), int(base + 10), int(5)]).unwrap();
    assert_eq!(r, list(vec![int(base), int(base + 5), int(base + 10)]));
}

fn float(f: f64) -> Term {
    Term::float(f)
}

// ---------------------------------------------------------------------------
// reverse/1 -- OTP clause structure raises function_clause, not badarg, when
// no Erlang clause matches the argument (F-lists reverse class).
//
// OTP `lib/stdlib/src/lists.erl` reverse/1 clauses:
//   reverse([] = L) -> L;
//   reverse([_] = L) -> L;
//   reverse([A, B]) -> [B, A];
//   reverse([A, B | L]) -> lists:reverse(L, [B, A]).
// A non-list, or a single-element improper list `[X|Y]` (Y not a list),
// matches no clause -> function_clause. A 2+-element list with an improper
// tail matches `[A, B | L]` and delegates to the reverse/2 BIF, which raises
// badarg on the non-list `L`. Verified on live OTP 28.3.
// ---------------------------------------------------------------------------

#[test]
fn reverse_1_non_list_raises_function_clause() {
    // OTP: lists:reverse(42) -> error:function_clause.
    let err = call("reverse", &[int(42)]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, atom("function_clause"));
}

#[test]
fn reverse_1_atom_raises_function_clause() {
    // OTP: lists:reverse(foo) -> error:function_clause.
    let err = call("reverse", &[atom("foo")]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, atom("function_clause"));
}

#[test]
fn reverse_1_single_improper_raises_function_clause() {
    // OTP: lists:reverse([1|2]) -> error:function_clause
    // ([1|2] is one cons cell with a non-list tail; matches no clause).
    let err = call("reverse", &[cons(int(1), int(2))]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, atom("function_clause"));
}

#[test]
fn reverse_1_multi_element_improper_raises_badarg() {
    // OTP: lists:reverse([1,2|3]) -> error:badarg
    // (matches [A,B|L] with L=3; reverse/2 BIF rejects the non-list 3).
    let input = cons(int(1), cons(int(2), int(3)));
    let err = call("reverse", &[input]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, atom("badarg"));
}

#[test]
fn reverse_1_proper_list_unaffected() {
    // Regression guard: proper lists still reverse.
    // OTP: lists:reverse([1,2,3]) -> [3,2,1]; reverse([1]) -> [1]; reverse([]) -> [].
    assert_eq!(
        call("reverse", &[list(vec![int(1), int(2), int(3)])]).unwrap(),
        list(vec![int(3), int(2), int(1)])
    );
    assert_eq!(
        call("reverse", &[list(vec![int(1)])]).unwrap(),
        list(vec![int(1)])
    );
    assert_eq!(call("reverse", &[nil()]).unwrap(), nil());
}

// ---------------------------------------------------------------------------
// sum/1 -- OTP `sum(L) -> sum(L, 0)` then `sum([H|T], Sum) -> sum(T, Sum+H)`.
// A non-number element makes the `Sum + H` arithmetic fail -> badarith.
// A non-list arg, or an improper tail, matches no `sum/2` clause ->
// function_clause. Float elements promote the accumulator. Verified on OTP 28.3.
// ---------------------------------------------------------------------------

#[test]
fn sum_1_non_number_element_raises_badarith() {
    // OTP: lists:sum([1, a, 2]) -> error:badarith (the `Sum + a` fails).
    let err = call("sum", &[list(vec![int(1), atom("a"), int(2)])]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, atom("badarith"));
}

#[test]
fn sum_1_non_list_raises_function_clause() {
    // OTP: lists:sum(foo) -> error:function_clause.
    let err = call("sum", &[atom("foo")]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, atom("function_clause"));
}

#[test]
fn sum_1_improper_tail_raises_function_clause() {
    // OTP: lists:sum([1,2|3]) -> error:function_clause
    // (sum/2 reaches the non-list tail 3, which matches no clause).
    let input = cons(int(1), cons(int(2), int(3)));
    let err = call("sum", &[input]).unwrap_err();
    assert_eq!(err.class, Class::Error);
    assert_eq!(err.value, atom("function_clause"));
}

#[test]
fn sum_1_float_element_promotes_accumulator() {
    // OTP: lists:sum([1, 2.0, 3]) -> 6.0.
    let r = call("sum", &[list(vec![int(1), float(2.0), int(3)])]).unwrap();
    assert_eq!(r, float(6.0));
}

#[test]
fn sum_1_integer_list_unaffected() {
    // Regression guard: integer sums still work; empty list -> 0.
    assert_eq!(
        call("sum", &[list(vec![int(1), int(2), int(3)])]).unwrap(),
        int(6)
    );
    assert_eq!(call("sum", &[nil()]).unwrap(), int(0));
}
