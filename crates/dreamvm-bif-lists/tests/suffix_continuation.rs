//! Bounded `lists:suffix/2` continuation contract.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use dreamvm_bif_lists::BifTable;
use dreamvm_error::{NativeOutcome, YieldingBifStep};
use dreamvm_term::{ReprView, Term};

fn repeated_list(count: usize, tail: Term) -> Term {
    (0..count).fold(tail, |tail, _| Term::cons(Term::int(1), tail))
}

fn list(values: &[i64]) -> Term {
    values.iter().rev().fold(Term::nil(), |tail, value| {
        Term::cons(Term::int(*value), tail)
    })
}

fn dispatch_suffix(suffix: Term, list: Term) -> Result<NativeOutcome, dreamvm_error::Exception> {
    let table = BifTable::new();
    let bif = table
        .lookup("lists", "suffix", 2)
        .expect("lists:suffix/2 is registered");
    table.dispatch(bif, &[suffix, list])
}

fn atom_name(term: &Term) -> &str {
    let ReprView::Atom(atom) = term.view() else {
        panic!("expected atom result");
    };
    atom.atom().as_str()
}

#[test]
fn suffix_yields_only_after_one_complete_slice() {
    assert!(matches!(
        dispatch_suffix(Term::nil(), repeated_list(64_000, Term::nil())),
        Ok(NativeOutcome::Return(_))
    ));
    assert!(matches!(
        dispatch_suffix(Term::nil(), repeated_list(64_001, Term::nil())),
        Ok(NativeOutcome::Yielding(_))
    ));
}

#[test]
fn suffix_preserves_values_and_roots_across_slices() {
    let input = repeated_list(64_001, list(&[2, 3]));
    let outcome = dispatch_suffix(list(&[2, 3]), input).expect("suffix dispatch succeeds");
    let NativeOutcome::Yielding(mut continuation) = outcome else {
        panic!("a scan beyond one slice must yield");
    };
    assert_eq!(continuation.term_root_count(), 4);
    assert_eq!(continuation.term_roots_mut().count(), 4);

    let result = loop {
        match continuation.resume() {
            YieldingBifStep::Yielded { reductions } => assert_eq!(reductions, 4_000),
            YieldingBifStep::Complete { result, reductions } => {
                assert!(reductions <= 4_000);
                break result.expect("proper lists complete");
            }
        }
    };
    assert_eq!(atom_name(&result), "true");

    let NativeOutcome::Return(result) =
        dispatch_suffix(list(&[1]), list(&[1, 2, 3])).expect("suffix dispatch succeeds")
    else {
        panic!("small suffix check completes directly");
    };
    assert_eq!(atom_name(&result), "false");
}

#[test]
fn suffix_reports_a_late_improper_list_after_yielding() {
    let improper = repeated_list(64_001, Term::int(9));
    let NativeOutcome::Yielding(mut continuation) =
        dispatch_suffix(Term::nil(), improper).expect("initial slice is valid")
    else {
        panic!("the improper tail lies beyond the first slice");
    };

    let YieldingBifStep::Complete { result, reductions } = continuation.resume() else {
        panic!("the second slice reaches the improper tail");
    };
    assert!(result.is_err());
    assert!(reductions <= 4_000);
}
