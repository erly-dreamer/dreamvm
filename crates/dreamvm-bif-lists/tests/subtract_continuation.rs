//! Bounded `lists:subtract/2` continuation contract.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use dreamvm_bif_lists::BifTable;
use dreamvm_error::{NativeOutcome, YieldingBifStep};
use dreamvm_term::{ReprView, Term};

fn repeated_list(count: usize, value: i64) -> Term {
    (0..count).fold(Term::nil(), |tail, _| Term::cons(Term::int(value), tail))
}

fn int_list(values: &[i64]) -> Term {
    values.iter().rev().fold(Term::nil(), |tail, value| {
        Term::cons(Term::int(*value), tail)
    })
}

fn dispatch_subtract(lhs: Term, rhs: Term) -> Result<NativeOutcome, dreamvm_error::Exception> {
    let table = BifTable::new();
    let bif = table
        .lookup("lists", "subtract", 2)
        .expect("lists:subtract/2 is registered");
    table.dispatch(bif, &[lhs, rhs])
}

fn proper_list_len(term: &Term) -> usize {
    let mut count = 0usize;
    let mut current = term;
    loop {
        match current.view() {
            ReprView::Nil => return count,
            ReprView::Cons(_, tail) => {
                count += 1;
                current = tail;
            }
            other => panic!("expected proper list, got {other:?}"),
        }
    }
}

#[test]
fn subtract_yields_only_after_one_complete_otp_length_slice() {
    assert!(matches!(
        dispatch_subtract(repeated_list(128_000, 1), Term::nil()),
        Ok(NativeOutcome::Return(_))
    ));
    assert!(matches!(
        dispatch_subtract(repeated_list(128_001, 1), Term::nil()),
        Ok(NativeOutcome::Yielding(_))
    ));
}

#[test]
fn subtract_multiset_removes_duplicate_requests_in_order() {
    let outcome = dispatch_subtract(int_list(&[1, 2, 1, 3, 1]), int_list(&[1, 1]))
        .expect("subtract dispatch succeeds");
    let NativeOutcome::Return(result) = outcome else {
        panic!("small subtraction completes in its first activation");
    };
    assert_eq!(result, int_list(&[2, 3, 1]));
}

#[test]
fn large_subtract_exposes_every_retained_term_and_completes() {
    let lhs = repeated_list(200_000, 1);
    let rhs = Term::cons(Term::int(2), Term::nil());
    let outcome = dispatch_subtract(lhs, rhs).expect("subtract dispatch succeeds");
    let NativeOutcome::Yielding(mut continuation) = outcome else {
        panic!("subtraction beyond one OTP length slice must retain a CPU continuation");
    };

    let mut yielded = 1usize;
    let result = loop {
        let declared_roots = continuation.term_root_count();
        assert_eq!(continuation.term_roots_mut().count(), declared_roots);
        match continuation.resume() {
            YieldingBifStep::Yielded { reductions } => {
                yielded += 1;
                assert_eq!(reductions, 4_000);
            }
            YieldingBifStep::Complete { result, reductions } => {
                assert!(reductions <= 4_000);
                break result.expect("proper subtraction completes");
            }
        }
    };
    assert!(yielded >= 2);
    assert_eq!(proper_list_len(&result), 200_000);
}
