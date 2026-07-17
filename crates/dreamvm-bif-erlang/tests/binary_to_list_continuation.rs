//! Bounded `erlang:binary_to_list/1` continuation contract.

use dreamvm_bif_erlang::BifTable;
use dreamvm_error::{NativeOutcome, YieldingBifStep};
use dreamvm_term::{ReprView, Term};

const OTP_CONTEXT_REDS: usize = 4_000;
const BYTES_PER_REDUCTION: usize = 256;
const OTP_FIRST_CHUNK: usize = (OTP_CONTEXT_REDS + 1) * BYTES_PER_REDUCTION;

fn dispatch_binary_to_list(size: usize) -> NativeOutcome {
    let table = BifTable::new();
    let bif = table
        .lookup("erlang", "binary_to_list", 1)
        .expect("erlang:binary_to_list/1 is registered");
    table.dispatch(bif, &[Term::binary((0..size).map(|i| i as u8).collect())])
}

#[test]
fn binary_to_list_yields_only_after_one_complete_otp_chunk() {
    assert!(matches!(
        dispatch_binary_to_list(OTP_FIRST_CHUNK),
        NativeOutcome::Return(_)
    ));
    assert!(matches!(
        dispatch_binary_to_list(OTP_FIRST_CHUNK + 1),
        NativeOutcome::Yielding(_)
    ));
}

#[test]
fn large_binary_to_list_reports_exact_roots_charges_and_result() {
    let size = OTP_FIRST_CHUNK * 2 + 17;
    let outcome = dispatch_binary_to_list(size);
    let NativeOutcome::Yielding(mut continuation) = outcome else {
        panic!("a conversion beyond one OTP chunk must retain a CPU continuation");
    };
    assert_eq!(continuation.term_root_count(), 2);

    let mut yielded = 1usize;
    let result = loop {
        match continuation.resume() {
            YieldingBifStep::Yielded { reductions } => {
                yielded += 1;
                assert_eq!(reductions, 4_001);
            }
            YieldingBifStep::Complete { result, reductions } => {
                assert_eq!(reductions, 1);
                break result.expect("byte-aligned binary conversion completes");
            }
        }
    };
    assert_eq!(yielded, 2);

    let mut count = 0usize;
    let mut current = &result;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(head, tail) => {
                assert_eq!(head, &Term::int(count as u8 as i64));
                count += 1;
                current = tail;
            }
            other => panic!("expected proper byte list, got {other:?}"),
        }
    }
    assert_eq!(count, size);
}
