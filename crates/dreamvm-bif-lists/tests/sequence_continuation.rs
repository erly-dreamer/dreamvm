//! Bounded `lists:seq/2,3` continuation contract.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use dreamvm_bif_lists::BifTable;
use dreamvm_error::{NativeOutcome, YieldingBifStep, extra_reductions::take_extra_reductions};
use dreamvm_term::{ReprView, Term};

fn dispatch_seq(args: &[Term]) -> Result<NativeOutcome, dreamvm_error::Exception> {
    let table = BifTable::new();
    let bif = table
        .lookup("lists", "seq", args.len() as u32)
        .expect("lists:seq is registered");
    table.dispatch(bif, args)
}

fn finish(mut outcome: NativeOutcome) -> (Term, u32) {
    let mut reductions = take_extra_reductions();
    loop {
        match outcome {
            NativeOutcome::Return(term) => return (term, reductions),
            NativeOutcome::Yielding(mut continuation) => {
                assert_eq!(continuation.term_root_count(), 1);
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
                        return (result.expect("validated sequence completes"), reductions);
                    }
                }
            }
            _ => panic!("sequence returned an unexpected native outcome"),
        }
    }
}

fn integer_list_shape(term: &Term) -> (usize, i64, i64) {
    let mut current = term;
    let mut count = 0;
    let mut first = None;
    let mut last = 0;
    loop {
        match current.view() {
            ReprView::Nil => {
                return (count, first.expect("test sequence is non-empty"), last);
            }
            ReprView::Cons(head, tail) => {
                let ReprView::Int(value) = head.view() else {
                    panic!("sequence element must be an integer");
                };
                first.get_or_insert(value);
                last = value;
                count += 1;
                current = tail;
            }
            other => panic!("sequence must be a proper list, got {other:?}"),
        }
    }
}

#[test]
fn seq_yields_after_one_otp_loop_slice() {
    let _ = take_extra_reductions();
    assert!(matches!(
        dispatch_seq(&[Term::int(1), Term::int(15_997)]),
        Ok(NativeOutcome::Return(_))
    ));
    let _ = take_extra_reductions();

    assert!(matches!(
        dispatch_seq(&[Term::int(1), Term::int(15_998)]),
        Ok(NativeOutcome::Yielding(_))
    ));
    let _ = take_extra_reductions();
}

#[test]
fn seq_charges_each_unrolled_terminal_clause() {
    for (count, expected_reductions) in [(1, 1), (2, 2), (3, 2), (4, 2), (5, 2), (6, 3)] {
        let _ = take_extra_reductions();
        let outcome = dispatch_seq(&[Term::int(1), Term::int(count)])
            .expect("small sequence dispatch succeeds");
        let (result, reductions) = finish(outcome);
        assert_eq!(integer_list_shape(&result).0, count as usize);
        assert_eq!(
            reductions, expected_reductions,
            "seq_loop clause reductions for {count} elements"
        );
    }
}

#[test]
fn seq_two_retains_one_root_and_charges_partial_final_work() {
    let _ = take_extra_reductions();
    let outcome =
        dispatch_seq(&[Term::int(1), Term::int(16_001)]).expect("sequence dispatch succeeds");
    let (result, reductions) = finish(outcome);

    assert_eq!(reductions, 4_001);
    assert_eq!(integer_list_shape(&result), (16_001, 1, 16_001));
}

#[test]
fn descending_seq_three_preserves_step_across_slices() {
    let _ = take_extra_reductions();
    let outcome = dispatch_seq(&[Term::int(40_000), Term::int(0), Term::int(-2)])
        .expect("descending sequence dispatch succeeds");
    let (result, reductions) = finish(outcome);

    assert_eq!(reductions, 5_001);
    assert_eq!(integer_list_shape(&result), (20_001, 40_000, 0));
}
