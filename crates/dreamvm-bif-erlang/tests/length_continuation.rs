//! Bounded `erlang:length/1` continuation contract.
//!
//! OTP's `erts_trapping_length_1` (`erts/emulator/beam/erl_bif_guard.c`) walks
//! at most `ERTS_BIF_REDS_LEFT(p) * 16` cons cells per activation, charges
//! `(cells walked) / 16` and, on a non-`[]` final tail, raises `badarg` naming
//! the ORIGINAL list -- `reg[live+2]` in the `i_length` opcode, kept live
//! across every slice precisely so the error can name it.

use dreamvm_bif_erlang::BifTable;
use dreamvm_error::{
    Class, NativeOutcome, YieldingBifStep, extra_reductions::take_extra_reductions,
};
use dreamvm_term::{ReprView, Term};

const CELLS_PER_REDUCTION: i64 = 16;
const REDUCTIONS_PER_SLICE: i64 = 4_000;
const CELLS_PER_SLICE: i64 = CELLS_PER_REDUCTION * REDUCTIONS_PER_SLICE;

fn list_of(cells: i64, tail: Term) -> Term {
    (0..cells).fold(tail, |acc, n| Term::cons(Term::int(n), acc))
}

fn dispatch_length(list: Term) -> NativeOutcome {
    let table = BifTable::new();
    let bif = table
        .lookup("erlang", "length", 1)
        .expect("erlang:length/1 is registered");
    let _ = take_extra_reductions();
    table.dispatch(bif, &[list])
}

/// A list that fits in one slice never installs a continuation, so the
/// overwhelming majority of `length/1` calls pay nothing for the seam.
#[test]
fn length_yields_only_past_one_otp_slice() {
    assert!(matches!(
        dispatch_length(list_of(CELLS_PER_SLICE, Term::nil())),
        NativeOutcome::Return(_)
    ));
    assert!(matches!(
        dispatch_length(list_of(CELLS_PER_SLICE + 1, Term::nil())),
        NativeOutcome::Yielding(_)
    ));
}

/// The total charged for a list of length N stays exactly `N / 16` however
/// many slices it took -- the figure the pre-slicing `len(arg1) / 16`
/// descriptor charged in one lump.
#[test]
fn length_charges_exactly_one_reduction_per_sixteen_cells_across_slices() {
    let cells = CELLS_PER_SLICE * 2 + 173;
    let outcome = dispatch_length(list_of(cells, Term::nil()));
    let mut charged = i64::from(take_extra_reductions());

    let NativeOutcome::Yielding(mut continuation) = outcome else {
        panic!("a walk beyond one slice must retain a CPU continuation");
    };
    // The original list plus the unvisited remainder: OTP keeps the same two.
    assert_eq!(continuation.term_root_count(), 2);

    let mut slices = 1usize;
    let result = loop {
        match continuation.resume() {
            YieldingBifStep::Yielded { reductions } => {
                slices += 1;
                charged += i64::from(reductions);
                assert_eq!(
                    reductions, REDUCTIONS_PER_SLICE as u32,
                    "a full slice is exactly {REDUCTIONS_PER_SLICE} reductions"
                );
            }
            YieldingBifStep::Complete { result, reductions } => {
                slices += 1;
                charged += i64::from(reductions);
                break result.expect("a proper list completes");
            }
        }
    };

    assert_eq!(slices, 3);
    assert_eq!(result, Term::int(cells));
    assert_eq!(charged, cells / CELLS_PER_REDUCTION);
}

/// A partial walk that then meets a non-list tail raises `badarg` -- never the
/// count it had reached -- and charges only for the cells it actually walked.
#[test]
fn length_over_a_long_improper_list_raises_badarg_naming_the_original_list() {
    let cells = CELLS_PER_SLICE + 32;
    let tail = Term::atom(erly_symbols::Atom::from_utf8(b"not_a_list").expect("atom"));
    let original = list_of(cells, tail);

    let NativeOutcome::Yielding(mut continuation) = dispatch_length(original.clone()) else {
        panic!("a walk beyond one slice must retain a CPU continuation");
    };
    let YieldingBifStep::Complete { result, .. } = continuation.resume() else {
        panic!("the second slice reaches the improper tail");
    };
    let exception = result.expect_err("an improper list must raise");

    assert_eq!(exception.class, Class::Error);
    let frame = exception
        .synthetic_top_frame
        .as_ref()
        .expect("OTP names erlang:length/1 as the top frame");
    let (module, function, args) = frame.as_ref();
    assert_eq!(
        module,
        &Term::atom(erly_symbols::Atom::from_utf8(b"erlang").unwrap())
    );
    assert_eq!(
        function,
        &Term::atom(erly_symbols::Atom::from_utf8(b"length").unwrap())
    );
    // The ORIGINAL list, not the remainder the walk had reached.
    let ReprView::Cons(head, rest) = args.view() else {
        panic!("the top frame carries a one-element argument list");
    };
    assert!(matches!(rest.view(), ReprView::Nil));
    assert_eq!(head, &original);
    assert!(
        exception.top_frame_error_info.is_some(),
        "a genuine erlang-module BIF fault carries the EEP-54 error_info map"
    );
}

/// A short improper list faults inside the first slice, before any
/// continuation is installed, and must reach the identical exception.
#[test]
fn a_short_improper_list_faults_with_the_same_frame_without_yielding() {
    let tail = Term::atom(erly_symbols::Atom::from_utf8(b"not_a_list").expect("atom"));
    let original = list_of(3, tail);
    let NativeOutcome::Except(exception) = dispatch_length(original.clone()) else {
        panic!("a three-cell improper list faults synchronously");
    };
    let frame = exception
        .synthetic_top_frame
        .as_ref()
        .expect("the synchronous path names the same frame");
    let (_, _, args) = frame.as_ref();
    let ReprView::Cons(head, _) = args.view() else {
        panic!("the top frame carries a one-element argument list");
    };
    assert_eq!(head, &original);
}
