//! Bounded `binary:longest_common_prefix/1` and suffix continuation contract.

use dreamvm_bif_erlang::BifTable;
use dreamvm_error::{NativeOutcome, YieldingBifStep, extra_reductions::take_extra_reductions};
use dreamvm_term::Term;

fn binary_list(binaries: Vec<Vec<u8>>) -> Term {
    binaries.into_iter().rev().fold(Term::nil(), |tail, bytes| {
        Term::cons(Term::binary(bytes), tail)
    })
}

fn dispatch(function: &str, binaries: Term) -> NativeOutcome {
    let table = BifTable::new();
    let bif = table
        .lookup("binary", function, 1)
        .expect("longest-common BIF is registered");
    table.dispatch(bif, &[binaries])
}

fn finish(mut outcome: NativeOutcome) -> (Term, u32) {
    let mut reductions = take_extra_reductions();
    loop {
        match outcome {
            NativeOutcome::Return(term) => return (term, reductions),
            NativeOutcome::Yielding(mut continuation) => {
                assert_eq!(continuation.term_root_count(), 2);
                assert_eq!(continuation.term_roots_mut().count(), 2);
                match continuation.resume() {
                    YieldingBifStep::Yielded { reductions: slice } => {
                        assert_eq!(slice, 4_000);
                        reductions += slice;
                        outcome = NativeOutcome::Yielding(continuation);
                    }
                    YieldingBifStep::Complete {
                        result,
                        reductions: slice,
                    } => {
                        assert!(slice <= 4_000);
                        reductions += slice;
                        return (result.expect("comparison completes"), reductions);
                    }
                }
            }
            _ => panic!("unexpected longest-common outcome"),
        }
    }
}

#[test]
fn prefix_yields_after_otp_common_loop_budget() {
    let _ = take_extra_reductions();
    assert!(matches!(
        dispatch(
            "longest_common_prefix",
            binary_list(vec![vec![b'x'; 5_056], vec![b'x'; 5_056]])
        ),
        NativeOutcome::Return(_)
    ));
    let _ = take_extra_reductions();

    assert!(matches!(
        dispatch(
            "longest_common_prefix",
            binary_list(vec![vec![b'x'; 5_057], vec![b'x'; 5_057]])
        ),
        NativeOutcome::Yielding(_)
    ));
    let _ = take_extra_reductions();
}

#[test]
fn prefix_retains_binary_roots_and_charges_bit_work() {
    let _ = take_extra_reductions();
    let outcome = dispatch(
        "longest_common_prefix",
        binary_list(vec![vec![b'x'; 5_001], vec![b'x'; 5_001]]),
    );
    let (result, reductions) = finish(outcome);
    assert_eq!(result, Term::int(5_001));
    assert_eq!(reductions, 4_000);
}

#[test]
fn suffix_preserves_direction_across_slices() {
    let _ = take_extra_reductions();
    let mut first = vec![b'a'];
    first.extend(vec![b'x'; 5_001]);
    let mut second = vec![b'b'];
    second.extend(vec![b'x'; 5_001]);

    let (result, reductions) = finish(dispatch(
        "longest_common_suffix",
        binary_list(vec![first, second]),
    ));
    assert_eq!(result, Term::int(5_001));
    assert_eq!(reductions, 4_000);
}
