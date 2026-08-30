//! Bounded `lists:reverse/1,2` continuation contract.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use dreamvm_bif_lists::BifTable;
use dreamvm_error::{NativeOutcome, YieldingBifStep};
use dreamvm_term::{ReprView, Term};

fn repeated_list(count: usize) -> Term {
    (0..count).fold(Term::nil(), |tail, _| Term::cons(Term::int(1), tail))
}

fn dispatch_reverse(list: Term) -> Result<NativeOutcome, dreamvm_error::Exception> {
    let table = BifTable::new();
    let bif = table
        .lookup("lists", "reverse", 2)
        .expect("lists:reverse/2 is registered");
    table.dispatch(bif, &[list, Term::nil()])
}

fn dispatch_reverse_one(list: Term) -> Result<NativeOutcome, dreamvm_error::Exception> {
    let table = BifTable::new();
    let bif = table
        .lookup("lists", "reverse", 1)
        .expect("lists:reverse/1 is registered");
    table.dispatch(bif, &[list])
}

#[test]
fn reverse_yields_only_after_one_complete_otp_slice() {
    assert!(matches!(
        dispatch_reverse(repeated_list(160_000)),
        Ok(NativeOutcome::Return(_))
    ));
    assert!(matches!(
        dispatch_reverse(repeated_list(160_001)),
        Ok(NativeOutcome::Yielding(_))
    ));

    // reverse/1 consumes its first two cells in the Erlang clause shape, then
    // starts the same reverse/2 slice over the remainder.
    assert!(matches!(
        dispatch_reverse_one(repeated_list(160_002)),
        Ok(NativeOutcome::Return(_))
    ));
    assert!(matches!(
        dispatch_reverse_one(repeated_list(160_003)),
        Ok(NativeOutcome::Yielding(_))
    ));
}

#[test]
fn large_reverse_reports_bounded_slices_and_complete_result() {
    let outcome = dispatch_reverse(repeated_list(400_000)).expect("reverse dispatch succeeds");
    let NativeOutcome::Yielding(mut continuation) = outcome else {
        panic!("a reversal beyond one OTP slice must retain a CPU continuation");
    };
    assert_eq!(continuation.term_root_count(), 2);

    let mut yielded = 1usize;
    let result = loop {
        match continuation.resume() {
            YieldingBifStep::Yielded { reductions } => {
                yielded += 1;
                assert_eq!(reductions, 4_000);
            }
            YieldingBifStep::Complete { result, reductions } => {
                assert!(reductions <= 4_000);
                break result.expect("proper reversal completes");
            }
        }
    };
    assert!(yielded >= 2);

    let mut count = 0usize;
    let mut current = &result;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(_, tail) => {
                count += 1;
                current = tail;
            }
            other => panic!("expected proper reversed list, got {other:?}"),
        }
    }
    assert_eq!(count, 400_000);
}
