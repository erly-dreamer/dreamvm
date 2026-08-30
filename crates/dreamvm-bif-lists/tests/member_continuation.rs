//! Bounded `lists:member/2` continuation contract.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use dreamvm_bif_lists::BifTable;
use dreamvm_error::{NativeOutcome, YieldingBifStep};
use dreamvm_term::{ReprView, Term};

fn repeated_list(count: usize, value: Term) -> Term {
    (0..count).fold(Term::nil(), |tail, _| Term::cons(value.clone(), tail))
}

fn dispatch_member(list: Term) -> Result<NativeOutcome, dreamvm_error::Exception> {
    let table = BifTable::new();
    let bif = table
        .lookup("lists", "member", 2)
        .expect("lists:member/2 is registered");
    table.dispatch(bif, &[Term::int(2), list])
}

#[test]
fn member_yields_only_after_one_complete_otp_slice() {
    let one_slice = repeated_list(64_000, Term::int(1));
    assert!(
        matches!(dispatch_member(one_slice), Ok(NativeOutcome::Return(_))),
        "a list ending exactly at the 64,000-cell boundary completes"
    );

    let over_slice = repeated_list(64_001, Term::int(1));
    assert!(
        matches!(dispatch_member(over_slice), Ok(NativeOutcome::Yielding(_))),
        "the first unvisited cell is retained for the next turn"
    );
}

#[test]
fn large_member_miss_yields_at_the_otp_slice_bound() {
    let list = repeated_list(200_000, Term::int(1));

    let outcome = dispatch_member(list).expect("member dispatch succeeds");
    let NativeOutcome::Yielding(mut continuation) = outcome else {
        panic!("a miss beyond one OTP slice must retain a CPU continuation");
    };
    assert_eq!(continuation.term_root_count(), 2);

    let mut yielded = 1usize;
    loop {
        match continuation.resume() {
            YieldingBifStep::Yielded { reductions } => {
                yielded += 1;
                assert_eq!(reductions, 4_000, "every full slice is bounded");
            }
            YieldingBifStep::Complete { result, reductions } => {
                assert!(reductions <= 4_000, "the final slice is bounded");
                let value = result.expect("proper-list miss completes");
                match value.view() {
                    ReprView::Atom(atom) => assert_eq!(atom.atom().as_str(), "false"),
                    other => panic!("expected false, got {other:?}"),
                }
                break;
            }
        }
    }
    assert!(yielded >= 3, "200,000 cells require several bounded slices");
}
