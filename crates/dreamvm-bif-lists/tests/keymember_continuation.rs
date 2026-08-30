//! Bounded `lists:keymember/3` continuation contract.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use dreamvm_bif_lists::BifTable;
use dreamvm_error::{NativeOutcome, YieldingBifStep};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

fn atom(name: &[u8]) -> Term {
    Term::atom(Atom::from_utf8(name).expect("valid atom"))
}

fn repeated_rows(count: usize) -> Term {
    let row = Term::tuple(vec![atom(b"present"), Term::int(1)]);
    (0..count).fold(Term::nil(), |tail, _| Term::cons(row.clone(), tail))
}

fn dispatch_keymember(list: Term) -> Result<NativeOutcome, dreamvm_error::Exception> {
    let table = BifTable::new();
    let bif = table
        .lookup("lists", "keymember", 3)
        .expect("lists:keymember/3 is registered");
    table.dispatch(bif, &[atom(b"missing"), Term::int(1), list])
}

#[test]
fn keymember_yields_only_after_one_complete_otp_slice() {
    assert!(matches!(
        dispatch_keymember(repeated_rows(40_000)),
        Ok(NativeOutcome::Return(_))
    ));
    assert!(matches!(
        dispatch_keymember(repeated_rows(40_001)),
        Ok(NativeOutcome::Yielding(_))
    ));
}

#[test]
fn large_keymember_miss_reports_bounded_slices() {
    let outcome = dispatch_keymember(repeated_rows(100_000)).expect("keymember dispatch succeeds");
    let NativeOutcome::Yielding(mut continuation) = outcome else {
        panic!("a miss beyond one OTP slice must retain a CPU continuation");
    };
    assert_eq!(continuation.term_root_count(), 2);

    let mut yielded = 1usize;
    loop {
        match continuation.resume() {
            YieldingBifStep::Yielded { reductions } => {
                yielded += 1;
                assert_eq!(reductions, 4_000);
            }
            YieldingBifStep::Complete { result, reductions } => {
                assert_eq!(reductions, 0, "OTP charges only exhausted slices");
                let value = result.expect("proper-list miss completes");
                match value.view() {
                    ReprView::Atom(atom) => assert_eq!(atom.atom().as_str(), "false"),
                    other => panic!("expected false, got {other:?}"),
                }
                break;
            }
        }
    }
    assert!(yielded >= 2);
}
