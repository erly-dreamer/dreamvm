//! Model-check the real packed demand-cell transitions under Loom.
//!
//! This target imports `owner_grant` directly instead of recreating a reduced
//! state machine. It therefore checks the same relaxed packed-word operations
//! used by normal builds. The word publishes no side data; later queue,
//! channel, and lifecycle owners provide the happens-before edges for their
//! own payloads.
//!
//! Run with:
//!
//! ```text
//! RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources \
//!   --test loom_demand_cell
//! ```

#![cfg(loom)]

use dreamvm_resources::owner_grant::{
    DEMAND_MAX_GENERATION, DemandAdvance, DemandCell, DemandPermanentClose, DemandPhase,
    DemandPublish, DemandTable, DemandTicket,
};
use loom::sync::Arc;

const SCHEDULERS: usize = 3;
const SOURCE_A: usize = 1;
const SOURCE_B: usize = 2;

fn cell() -> DemandCell {
    DemandTable::new(SCHEDULERS)
        .expect("loom topology is valid")
        .expect("multi-scheduler topology installs cells")
        .into_cells()
        .into_vec()
        .pop()
        .expect("installed table has a cell")
}

fn published(cell: &DemandCell) -> DemandTicket {
    match cell.publish() {
        DemandPublish::Published(ticket) => ticket,
        other => panic!("expected a fresh demand generation, got {other:?}"),
    }
}

fn accepted(cell: &DemandCell) -> DemandTicket {
    let ticket = published(cell);
    assert!(cell.offer(SOURCE_A, ticket));
    assert!(cell.accept(SOURCE_A, ticket));
    ticket
}

#[test]
fn only_one_source_can_offer_the_real_packed_generation() {
    loom::model(|| {
        let cell = Arc::new(cell());
        let ticket = published(&cell);

        let left_cell = Arc::clone(&cell);
        let left = loom::thread::spawn(move || left_cell.offer(SOURCE_A, ticket));
        let right_cell = Arc::clone(&cell);
        let right = loom::thread::spawn(move || right_cell.offer(SOURCE_B, ticket));

        let left_won = left.join().expect("source A panicked");
        let right_won = right.join().expect("source B panicked");
        assert_ne!(left_won, right_won);

        let state = cell.snapshot();
        assert!(state.is_canonical());
        assert_eq!(state.phase(), DemandPhase::Offered);
        assert!(matches!(state.source(), Some(SOURCE_A | SOURCE_B)));
    });
}

#[test]
fn offer_and_destination_cancellation_leave_one_advanced_generation() {
    loom::model(|| {
        let cell = Arc::new(cell());
        let ticket = published(&cell);

        let source_cell = Arc::clone(&cell);
        let offer = loom::thread::spawn(move || source_cell.offer(SOURCE_A, ticket));
        let destination_cell = Arc::clone(&cell);
        let cancel = loom::thread::spawn(move || destination_cell.cancel_open(ticket));

        let _offered = offer.join().expect("source panicked");
        assert!(matches!(
            cancel.join().expect("destination panicked"),
            DemandAdvance::Idle(next) if next.generation() == 1
        ));
        assert_eq!(cell.snapshot().phase(), DemandPhase::Idle);
        assert_eq!(cell.snapshot().generation(), 1);
    });
}

#[test]
fn accepted_cancellation_and_flight_publication_have_one_winner() {
    loom::model(|| {
        let cell = Arc::new(cell());
        let ticket = accepted(&cell);

        let source_cell = Arc::clone(&cell);
        let flight = loom::thread::spawn(move || source_cell.begin_flight(SOURCE_A, ticket));
        let destination_cell = Arc::clone(&cell);
        let cancel =
            loom::thread::spawn(move || destination_cell.cancel_accepted(SOURCE_A, ticket));

        let flight_won = flight.join().expect("source panicked");
        let cancel_result = cancel.join().expect("destination panicked");
        if flight_won {
            assert_eq!(cancel_result, DemandAdvance::Lost);
            assert_eq!(cell.snapshot().phase(), DemandPhase::InFlight);
        } else {
            assert!(matches!(
                cancel_result,
                DemandAdvance::Idle(next) if next.generation() == 1
            ));
            assert_eq!(cell.snapshot().phase(), DemandPhase::Idle);
        }
    });
}

#[test]
fn coalescing_hint_has_one_setter_and_one_claimer() {
    loom::model(|| {
        let cell = Arc::new(cell());

        let first_cell = Arc::clone(&cell);
        let first = loom::thread::spawn(move || first_cell.set_source_hint());
        let second_cell = Arc::clone(&cell);
        let second = loom::thread::spawn(move || second_cell.set_source_hint());

        let first_set = first.join().expect("first setter panicked");
        let second_set = second.join().expect("second setter panicked");
        assert_ne!(first_set, second_set);
        assert!(cell.source_hint_is_set());

        let first_cell = Arc::clone(&cell);
        let first = loom::thread::spawn(move || first_cell.take_source_hint());
        let second_cell = Arc::clone(&cell);
        let second = loom::thread::spawn(move || second_cell.take_source_hint());

        let first_took = first.join().expect("first claimer panicked");
        let second_took = second.join().expect("second claimer panicked");
        assert_ne!(first_took, second_took);
        assert!(!cell.source_hint_is_set());
        assert_eq!(cell.snapshot().phase(), DemandPhase::Idle);
    });
}

#[test]
fn final_generation_cancellation_and_completion_terminalize_without_wrap() {
    loom::model(|| {
        let cancelled = DemandCell::for_proof(SCHEDULERS, DEMAND_MAX_GENERATION);
        let ticket = published(&cancelled);
        assert_eq!(cancelled.cancel_open(ticket), DemandAdvance::Exhausted);
        assert_eq!(cancelled.snapshot().phase(), DemandPhase::Exhausted);
        assert_eq!(cancelled.publish(), DemandPublish::Exhausted);

        let completed = DemandCell::for_proof(SCHEDULERS, DEMAND_MAX_GENERATION);
        let ticket = accepted(&completed);
        assert!(completed.begin_flight(SOURCE_A, ticket));
        assert_eq!(
            completed.complete_flight(SOURCE_A, ticket),
            DemandAdvance::Exhausted
        );
        assert_eq!(completed.snapshot().phase(), DemandPhase::Exhausted);
        assert_eq!(completed.snapshot().generation(), DEMAND_MAX_GENERATION);
    });
}

#[test]
fn reusable_and_terminal_closing_completion_have_one_winner() {
    loom::model(|| {
        let cell = Arc::new(cell());
        let ticket = accepted(&cell);
        assert!(cell.begin_flight(SOURCE_A, ticket));
        assert!(cell.begin_closing_flight(SOURCE_A, ticket));

        let reusable_cell = Arc::clone(&cell);
        let reusable =
            loom::thread::spawn(move || reusable_cell.complete_closing_reusable(SOURCE_A, ticket));
        let terminal_cell = Arc::clone(&cell);
        let terminal =
            loom::thread::spawn(move || terminal_cell.complete_closing_terminal(SOURCE_A, ticket));

        let reusable_result = reusable.join().expect("reusable cleanup panicked");
        let terminal_result = terminal.join().expect("terminal cleanup panicked");
        if terminal_result {
            assert_eq!(reusable_result, DemandAdvance::Lost);
            assert_eq!(cell.snapshot().phase(), DemandPhase::Closed);
        } else {
            assert!(matches!(
                reusable_result,
                DemandAdvance::Idle(next) if next.generation() == 1
            ));
            assert_eq!(cell.snapshot().phase(), DemandPhase::Idle);
        }
    });
}

#[test]
fn recovery_failure_and_flight_completion_have_one_winner() {
    loom::model(|| {
        let cell = Arc::new(cell());
        let ticket = accepted(&cell);
        assert!(cell.begin_flight(SOURCE_A, ticket));
        let flight = cell.snapshot();

        let recovery_cell = Arc::clone(&cell);
        let recovery = loom::thread::spawn(move || recovery_cell.fail_after_recovery(flight));
        let completion_cell = Arc::clone(&cell);
        let completion =
            loom::thread::spawn(move || completion_cell.complete_flight(SOURCE_A, ticket));

        let recovery_won = recovery.join().expect("recovery panicked");
        let completion_result = completion.join().expect("completion panicked");
        if recovery_won {
            assert_eq!(completion_result, DemandAdvance::Lost);
            assert_eq!(cell.snapshot().phase(), DemandPhase::Failed);
        } else {
            assert!(matches!(
                completion_result,
                DemandAdvance::Idle(next) if next.generation() == 1
            ));
            assert_eq!(cell.snapshot().phase(), DemandPhase::Idle);
        }
    });
}

#[test]
fn flight_completion_and_permanent_close_reconcile_the_published_owner() {
    loom::model(|| {
        let cell = Arc::new(cell());
        let ticket = accepted(&cell);
        assert!(cell.begin_flight(SOURCE_A, ticket));

        let completion_cell = Arc::clone(&cell);
        let completion =
            loom::thread::spawn(move || completion_cell.complete_flight(SOURCE_A, ticket));
        let close_cell = Arc::clone(&cell);
        let close = loom::thread::spawn(move || close_cell.close_permanently());

        let completion_result = completion.join().expect("completion panicked");
        let close_result = close.join().expect("closer panicked");
        if matches!(completion_result, DemandAdvance::Idle(_)) {
            assert_eq!(close_result, DemandPermanentClose::Closed);
            let state = cell.snapshot();
            assert_eq!(state.phase(), DemandPhase::Closed);
            assert_eq!(state.generation(), 1);
        } else {
            assert_eq!(completion_result, DemandAdvance::Lost);
            assert!(matches!(
                close_result,
                DemandPermanentClose::ClosingFlight {
                    ticket: closing_ticket,
                    source: SOURCE_A,
                    newly_started: true,
                } if closing_ticket == ticket
            ));
            assert_eq!(cell.snapshot().phase(), DemandPhase::ClosingInFlight);
            assert!(cell.complete_closing_terminal(SOURCE_A, ticket));
            assert_eq!(cell.snapshot().phase(), DemandPhase::Closed);
        }
    });
}

#[test]
fn permanent_close_and_flight_publication_have_one_authority_winner() {
    loom::model(|| {
        let cell = Arc::new(cell());
        let ticket = accepted(&cell);

        let source_cell = Arc::clone(&cell);
        let source = loom::thread::spawn(move || source_cell.begin_flight(SOURCE_A, ticket));
        let close_cell = Arc::clone(&cell);
        let close = loom::thread::spawn(move || close_cell.close_permanently());

        let source_won = source.join().expect("source panicked");
        let close_result = close.join().expect("closer panicked");
        let state = cell.snapshot();

        if source_won {
            assert!(matches!(
                close_result,
                DemandPermanentClose::ClosingFlight {
                    ticket: closing_ticket,
                    source: SOURCE_A,
                    ..
                } if closing_ticket == ticket
            ));
            assert_eq!(state.phase(), DemandPhase::ClosingInFlight);
        } else {
            assert_eq!(close_result, DemandPermanentClose::Closed);
            assert_eq!(state.phase(), DemandPhase::Closed);
        }
    });
}
