//! Bounded Loom proof over the real ArrivalIngress candidate methods.
//!
//! The `loom-model` build substitutes Loom mutexes, condition variables, and
//! candidate-B atomics inside the actual route cohort, ingress, packed wake,
//! and notice lanes. This file does not mirror candidate state.
//!
//! The directory Seat and its std `Arc`/`Weak` tombstone lifetime are outside
//! this bounded proof and remain covered by deterministic tests. Likewise,
//! validation-only post-fault injection is not compiled with `loom-model`.

#![cfg(feature = "loom-model")]
#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use arrival_ingress_choice::common::{
    CellId, NoticeTransport, Payload, PostFault, PostResult, ProtocolError, RoutePhase, StageClass,
    TransportOutcome, WaitOutcome,
};
use loom::model::Builder;
use loom::sync::atomic::AtomicBool;
use loom::thread;

fn bounded_model(f: impl Fn() + Send + Sync + 'static) {
    let mut builder = Builder::new();
    builder.max_threads = 4;
    builder.max_branches = 1_024;
    builder.max_permutations = Some(10_000);
    builder.preemption_bound = Some(2);
    builder.check(f);
}

#[test]
fn generic_lane_wait_predicate_orders_enqueue_notify_coalescing_and_shutdown() {
    bounded_model(|| {
        let transport = NoticeTransport::new(1, 4);
        assert!(matches!(
            transport.post(1_u8, 0, PostFault::None),
            PostResult::Transferred(TransportOutcome::Complete)
        ));
        match transport.wait_and_take(0) {
            WaitOutcome::Batch(batch) => assert_eq!(batch.into_iter().collect::<Vec<_>>(), vec![1]),
            WaitOutcome::Closed => panic!("notice queued before wait must remain visible"),
        }

        let waiting_transport = Arc::clone(&transport);
        let waiter = thread::spawn(move || waiting_transport.wait_and_take(0));
        let posting_transport = Arc::clone(&transport);
        let poster = thread::spawn(move || {
            thread::yield_now();
            assert!(matches!(
                posting_transport.post(2_u8, 0, PostFault::None),
                PostResult::Transferred(TransportOutcome::Complete)
            ));
            assert!(matches!(
                posting_transport.post(3_u8, 0, PostFault::None),
                PostResult::Transferred(TransportOutcome::Complete)
            ));
        });
        poster.join().expect("poster joins");
        match waiter.join().expect("waiter joins") {
            WaitOutcome::Batch(batch) => {
                let mut observed = batch.into_iter().collect::<Vec<_>>();
                observed.extend(transport.take(0));
                assert_eq!(observed, vec![2, 3]);
            }
            WaitOutcome::Closed => panic!("notify must release the predicate waiter"),
        }
    });

    bounded_model(|| {
        let transport = NoticeTransport::<u8>::new(1, 0);
        let waiting_transport = Arc::clone(&transport);
        let waiter = thread::spawn(move || waiting_transport.wait_and_take(0));
        let closing_transport = Arc::clone(&transport);
        let closer = thread::spawn(move || {
            thread::yield_now();
            closing_transport.shutdown()
        });
        let drained = closer.join().expect("shutdown joins");
        assert!(drained.iter().all(VecDeque::is_empty));
        assert!(matches!(
            waiter.join().expect("shutdown waiter joins"),
            WaitOutcome::Closed
        ));
    });
}

#[test]
#[should_panic(expected = "take without the predicate can miss the prompt")]
fn negative_control_take_without_wait_omits_the_lane_law() {
    bounded_model(|| {
        let transport = NoticeTransport::new(1, 1);
        let posting_transport = Arc::clone(&transport);
        let poster = thread::spawn(move || {
            thread::yield_now();
            let _ = posting_transport.post(1_u8, 0, PostFault::None);
        });
        assert!(
            !transport.take(0).is_empty(),
            "take without the predicate can miss the prompt"
        );
        poster.join().expect("poster joins");
    });
}

macro_rules! candidate_suite {
    ($module_name:ident, $candidate:ident) => {
        mod $module_name {
            use super::*;
            use arrival_ingress_choice::$candidate as candidate;

            type Transport = NoticeTransport<candidate::WakeNotice>;

            fn setup(cell_id: u64, homes: usize) -> (Arc<Transport>, Arc<candidate::Cell>) {
                let transport = NoticeTransport::new(homes, 16);
                let cell =
                    candidate::Cell::new_with_transport_and_id(0, 16, &transport, CellId(cell_id));
                (transport, cell)
            }

            fn stage(
                cell: &Arc<candidate::Cell>,
                transport: &Arc<Transport>,
                sender: u64,
                sequence: u64,
            ) -> Result<Option<candidate::WakeClaim>, ProtocolError> {
                cell.resolve_with_transport(transport)?
                    .try_stage(Payload::new(sender, sequence), StageClass::SendPlain)
            }

            fn dispatch_home(transport: &Arc<Transport>, home: usize) -> usize {
                transport
                    .take(home)
                    .into_iter()
                    .map(|notice| candidate::Cell::dispatch_notice(notice, transport))
                    .map(|(_, applied)| applied)
                    .sum()
            }

            fn dispatch_all(transport: &Arc<Transport>) -> usize {
                let mut applied = 0;
                for _ in 0..8 {
                    applied += (0..transport.homes())
                        .map(|home| dispatch_home(transport, home))
                        .sum::<usize>();
                    if transport.pending() == 0 {
                        return applied;
                    }
                }
                assert_eq!(transport.pending(), 0, "bounded dispatch must quiesce");
                applied
            }

            #[test]
            fn stage_vs_close_preserves_conservation_and_terminal_ownership() {
                bounded_model(|| {
                    let (transport, cell) = setup(10, 1);
                    let admission = cell
                        .resolve_with_transport(&transport)
                        .expect("live admission resolves");

                    let stager = thread::spawn(move || {
                        thread::yield_now();
                        match admission.try_stage(Payload::new(1, 0), StageClass::SendPlain) {
                            Ok(Some(claim)) => claim.post().map(|_| ()),
                            Ok(None) => Ok(()),
                            Err(error) => Err(error),
                        }
                    });
                    let closing_cell = Arc::clone(&cell);
                    let closer = thread::spawn(move || {
                        thread::yield_now();
                        closing_cell.close()
                    });

                    let stage_result = stager.join().expect("stager joins");
                    assert!(matches!(stage_result, Ok(()) | Err(ProtocolError::Closed)));
                    let terminal = closer
                        .join()
                        .expect("closer joins")
                        .expect("close succeeds");
                    let _ = dispatch_all(&transport);
                    let snapshot = cell.snapshot();
                    snapshot.assert_conserved();
                    assert_eq!(snapshot.phase, RoutePhase::Closed);
                    assert_eq!(snapshot.observed, 0);
                    assert_eq!(snapshot.accepted, snapshot.terminal);
                    assert_eq!(terminal.len() as u64, snapshot.terminal);
                    drop(terminal);
                });
            }

            #[test]
            fn admitted_nif_commit_and_trace_drop_race_close_without_loss() {
                bounded_model(|| {
                    let (transport, cell) = setup(11, 1);
                    let reservation = cell
                        .resolve_with_transport(&transport)
                        .expect("NIF admission")
                        .try_reserve_nif()
                        .expect("NIF reservation");
                    let close_finished = Arc::new(AtomicBool::new(false));
                    let closing_cell = Arc::clone(&cell);
                    let closing_finished = Arc::clone(&close_finished);
                    let closer = thread::spawn(move || {
                        let terminal = closing_cell.close();
                        closing_finished.store(true, Ordering::Release);
                        terminal
                    });

                    thread::yield_now();
                    assert!(!close_finished.load(Ordering::Acquire));
                    reservation
                        .commit_payload(Payload::new(2, 0))
                        .expect("admitted NIF commits while closing");
                    let terminal = closer
                        .join()
                        .expect("NIF closer joins")
                        .expect("NIF close succeeds");
                    let _ = dispatch_all(&transport);
                    let snapshot = cell.snapshot();
                    snapshot.assert_conserved();
                    assert_eq!(snapshot.phase, RoutePhase::Closed);
                    assert_eq!(snapshot.accepted, 1);
                    assert_eq!(snapshot.terminal, 1);
                    drop(terminal);
                });

                bounded_model(|| {
                    let (transport, cell) = setup(12, 1);
                    let mut reservation = cell
                        .resolve_with_transport(&transport)
                        .expect("trace admission")
                        .try_reserve_nif()
                        .expect("trace reservation");
                    reservation
                        .record_trace(Payload::new(2, 1))
                        .expect("trace entry stages");
                    let close_finished = Arc::new(AtomicBool::new(false));
                    let closing_cell = Arc::clone(&cell);
                    let closing_finished = Arc::clone(&close_finished);
                    let closer = thread::spawn(move || {
                        let terminal = closing_cell.close();
                        closing_finished.store(true, Ordering::Release);
                        terminal
                    });

                    thread::yield_now();
                    assert!(!close_finished.load(Ordering::Acquire));
                    drop(reservation);
                    let terminal = closer
                        .join()
                        .expect("trace closer joins")
                        .expect("trace close succeeds");
                    let _ = dispatch_all(&transport);
                    let snapshot = cell.snapshot();
                    snapshot.assert_conserved();
                    assert_eq!(snapshot.accepted, 1);
                    assert_eq!(snapshot.terminal, 1);
                    drop(terminal);
                });
            }

            #[test]
            fn movement_restamps_an_old_home_notice() {
                bounded_model(|| {
                    let (transport, cell) = setup(13, 2);
                    stage(&cell, &transport, 3, 0)
                        .expect("old-home stage")
                        .expect("old-home claim")
                        .post()
                        .expect("old-home post");
                    cell.move_to_with_transport(1, &transport)
                        .expect("movement seats destination");
                    assert_eq!(dispatch_home(&transport, 0), 0);
                    assert_eq!(dispatch_home(&transport, 1), 1);
                    assert!(cell.park_ready());
                    assert_eq!(cell.snapshot().route.home, 1);
                });
            }

            #[test]
            fn post_racing_movement_applies_once() {
                bounded_model(|| {
                    let (transport, cell) = setup(14, 2);
                    let claim = stage(&cell, &transport, 3, 1)
                        .expect("racing stage")
                        .expect("racing claim");
                    let poster = thread::spawn(move || claim.post());
                    let moving_cell = Arc::clone(&cell);
                    let moving_transport = Arc::clone(&transport);
                    let mover = thread::spawn(move || {
                        thread::yield_now();
                        moving_cell.move_to_with_transport(1, &moving_transport)
                    });
                    poster
                        .join()
                        .expect("poster joins")
                        .expect("poster settles");
                    mover
                        .join()
                        .expect("mover joins")
                        .expect("movement settles");
                    assert_eq!(dispatch_all(&transport), 1);
                    assert!(cell.park_ready());
                });
            }

            #[test]
            fn stage_racing_movement_is_restamped_or_cleanly_rejected() {
                bounded_model(|| {
                    let (transport, cell) = setup(26, 2);
                    let admission = cell
                        .resolve_with_transport(&transport)
                        .expect("pre-move admission resolves");
                    let stager = thread::spawn(move || {
                        thread::yield_now();
                        match admission.try_stage(Payload::new(3, 3), StageClass::SendPlain) {
                            Ok(Some(claim)) => claim.post().map(|_| true),
                            Ok(None) => Ok(true),
                            Err(error) => Err(error),
                        }
                    });
                    let moving_cell = Arc::clone(&cell);
                    let moving_transport = Arc::clone(&transport);
                    let mover = thread::spawn(move || {
                        moving_cell.move_to_with_transport(1, &moving_transport)
                    });

                    let staged = stager.join().expect("moving stager joins");
                    mover
                        .join()
                        .expect("moving-stage mover joins")
                        .expect("moving-stage movement settles");
                    let expected = match staged {
                        Ok(true) => 1,
                        Ok(false) => unreachable!("successful stage reports acceptance"),
                        Err(ProtocolError::Closed) => 0,
                        Err(error) => panic!("unexpected moving-stage error: {error:?}"),
                    };
                    assert_eq!(dispatch_all(&transport), expected);
                    let snapshot = cell.snapshot();
                    snapshot.assert_conserved();
                    assert_eq!(snapshot.observed as usize, expected);
                    assert_eq!(snapshot.route.home, 1);
                });
            }

            #[test]
            fn movement_racing_close_applies_once_or_terminalizes() {
                bounded_model(|| {
                    let (transport, cell) = setup(15, 2);
                    stage(&cell, &transport, 3, 2)
                        .expect("move-close stage")
                        .expect("move-close claim")
                        .post()
                        .expect("move-close post");
                    let moving_cell = Arc::clone(&cell);
                    let moving_transport = Arc::clone(&transport);
                    let mover = thread::spawn(move || {
                        moving_cell.move_to_with_transport(1, &moving_transport)
                    });
                    let closing_cell = Arc::clone(&cell);
                    let closer = thread::spawn(move || {
                        thread::yield_now();
                        closing_cell.close()
                    });
                    let move_result = mover.join().expect("move-close mover joins");
                    assert!(matches!(
                        move_result,
                        Ok(()) | Err(ProtocolError::Closed) | Err(ProtocolError::Busy)
                    ));
                    let terminal = closer
                        .join()
                        .expect("move-close closer joins")
                        .expect("move-close closes");
                    assert_eq!(dispatch_all(&transport), 0);
                    let snapshot = cell.snapshot();
                    snapshot.assert_conserved();
                    assert_eq!(snapshot.phase, RoutePhase::Closed);
                    assert_eq!(snapshot.terminal, 1);
                    drop(terminal);
                });
            }

            #[test]
            fn owner_drop_reposts_the_exact_claim() {
                bounded_model(|| {
                    let (transport, cell) = setup(16, 1);
                    let claim = stage(&cell, &transport, 4, 0)
                        .expect("first stage")
                        .expect("first claim");
                    assert!(
                        stage(&cell, &transport, 4, 1)
                            .expect("second stage")
                            .is_none()
                    );
                    claim.post().expect("first post");

                    let notice = transport.take(0).pop_front().expect("owner notice");
                    let owner = cell
                        .accept_notice(notice, &transport)
                        .expect("owner accepts exact notice");
                    drop(owner);

                    assert_eq!(dispatch_all(&transport), 2);
                    let snapshot = cell.snapshot();
                    snapshot.assert_conserved();
                    assert_eq!(snapshot.accepted, 2);
                    assert_eq!(snapshot.observed, 2);
                    assert!(cell.park_ready());
                });
            }

            #[test]
            fn batch_and_entry_drop_recover_before_a_later_coalesced_stage() {
                bounded_model(|| {
                    let (transport, cell) = setup(25, 1);
                    let claim = stage(&cell, &transport, 4, 0)
                        .expect("first stage")
                        .expect("first claim");
                    assert!(
                        stage(&cell, &transport, 4, 1)
                            .expect("second stage")
                            .is_none()
                    );
                    claim.post().expect("first post");

                    let notice = transport.take(0).pop_front().expect("batch notice");
                    let owner = cell
                        .accept_notice(notice, &transport)
                        .expect("owner accepts batch notice");
                    let mut batch = owner.begin_batch().expect("batch begins");
                    let entry = batch.next_entry().expect("borrow first entry");
                    drop(entry);
                    drop(batch);
                    assert!(
                        stage(&cell, &transport, 4, 2)
                            .expect("later stage succeeds")
                            .is_none()
                    );

                    assert_eq!(dispatch_all(&transport), 3);
                    let snapshot = cell.snapshot();
                    snapshot.assert_conserved();
                    assert_eq!(snapshot.accepted, 3);
                    assert_eq!(snapshot.observed, 3);
                    assert!(cell.park_ready());
                });
            }

            #[test]
            fn candidate_wait_notify_coalesces_one_wake_and_shutdown_releases_waiter() {
                bounded_model(|| {
                    let (transport, cell) = setup(17, 1);
                    let waiting_transport = Arc::clone(&transport);
                    let waiter = thread::spawn(move || waiting_transport.wait_and_take(0));

                    let producing_cell = Arc::clone(&cell);
                    let producing_transport = Arc::clone(&transport);
                    let producer = thread::spawn(move || {
                        let claim = stage(&producing_cell, &producing_transport, 5, 0)
                            .expect("wait first stage")
                            .expect("wait first claim");
                        assert!(
                            stage(&producing_cell, &producing_transport, 5, 1)
                                .expect("wait second stage")
                                .is_none()
                        );
                        claim.post().expect("wait post");
                    });
                    producer.join().expect("wait producer joins");
                    match waiter.join().expect("candidate waiter joins") {
                        WaitOutcome::Batch(notices) => {
                            assert_eq!(notices.len(), 1);
                            let applied = notices
                                .into_iter()
                                .map(|notice| {
                                    candidate::Cell::dispatch_notice(notice, &transport).1
                                })
                                .sum::<usize>();
                            assert_eq!(applied, 2);
                        }
                        WaitOutcome::Closed => panic!("candidate notify must release waiter"),
                    }
                    assert!(cell.park_ready());
                });

                bounded_model(|| {
                    let transport = NoticeTransport::<candidate::WakeNotice>::new(1, 2);
                    let cell =
                        candidate::Cell::new_with_transport_and_id(0, 2, &transport, CellId(30));
                    stage(&cell, &transport, 2, 0)
                        .expect("shutdown stage")
                        .expect("shutdown claim")
                        .post()
                        .expect("shutdown post");
                    let terminal = cell.close().expect("cell terminalizes before shutdown");
                    let waiting_transport = Arc::clone(&transport);
                    let waiter = thread::spawn(move || waiting_transport.wait_and_take(0));
                    let closing_transport = Arc::clone(&transport);
                    let closer = thread::spawn(move || closing_transport.shutdown());
                    let drained = closer.join().expect("candidate shutdown joins");
                    let waiter_notices =
                        match waiter.join().expect("candidate shutdown waiter joins") {
                            WaitOutcome::Batch(notices) => notices,
                            WaitOutcome::Closed => VecDeque::new(),
                        };
                    let applied = drained
                        .into_iter()
                        .flatten()
                        .chain(waiter_notices)
                        .map(|notice| candidate::Cell::dispatch_notice(notice, &transport).1)
                        .sum::<usize>();
                    assert_eq!(applied, 0);
                    assert_eq!(cell.snapshot().terminal, 1);
                    drop(terminal);
                });
            }

            #[test]
            fn shared_lane_close_one_cell_never_steals_the_other_cell_notice() {
                bounded_model(|| {
                    let transport = NoticeTransport::new(1, 8);
                    let first =
                        candidate::Cell::new_with_transport_and_id(0, 8, &transport, CellId(18));
                    let second =
                        candidate::Cell::new_with_transport_and_id(0, 8, &transport, CellId(19));
                    let first_admission = first
                        .resolve_with_transport(&transport)
                        .expect("first admission");
                    let second_admission = second
                        .resolve_with_transport(&transport)
                        .expect("second admission");

                    let first_stager = thread::spawn(move || {
                        match first_admission.try_stage(Payload::new(6, 0), StageClass::SendPlain) {
                            Ok(Some(claim)) => claim.post().map(|_| ()),
                            Ok(None) => Ok(()),
                            Err(error) => Err(error),
                        }
                    });
                    let second_stager = thread::spawn(move || {
                        let claim = second_admission
                            .try_stage(Payload::new(7, 0), StageClass::SendPlain)
                            .expect("second shared stage")
                            .expect("second shared claim");
                        claim.post().expect("second shared post");
                    });
                    let closing_first = Arc::clone(&first);
                    let closer = thread::spawn(move || {
                        thread::yield_now();
                        closing_first.close()
                    });

                    let first_result = first_stager.join().expect("first stager joins");
                    assert!(matches!(first_result, Ok(()) | Err(ProtocolError::Closed)));
                    second_stager.join().expect("second stager joins");
                    let terminal = closer
                        .join()
                        .expect("shared closer joins")
                        .expect("first closes");

                    assert_eq!(dispatch_home(&transport, 0), 1);
                    let first_snapshot = first.snapshot();
                    first_snapshot.assert_conserved();
                    assert_eq!(first_snapshot.phase, RoutePhase::Closed);
                    let second_snapshot = second.snapshot();
                    second_snapshot.assert_conserved();
                    assert_eq!(second_snapshot.observed, 1);
                    drop(terminal);
                });
            }

            #[test]
            fn close_waits_for_begun_batch() {
                bounded_model(|| {
                    let (transport, cell) = setup(20, 1);
                    stage(&cell, &transport, 8, 0)
                        .expect("batch-close stage")
                        .expect("batch-close claim")
                        .post()
                        .expect("batch-close post");
                    let notice = transport.take(0).pop_front().expect("batch-close notice");
                    let owner = cell
                        .accept_notice(notice, &transport)
                        .expect("batch-close owner");
                    let batch = owner.begin_batch().expect("batch-close begins");
                    let close_finished = Arc::new(AtomicBool::new(false));
                    let closing_cell = Arc::clone(&cell);
                    let closing_finished = Arc::clone(&close_finished);
                    let closer = thread::spawn(move || {
                        let terminal = closing_cell.close();
                        closing_finished.store(true, Ordering::Release);
                        terminal
                    });
                    thread::yield_now();
                    assert!(!close_finished.load(Ordering::Acquire));
                    drop(batch);
                    let terminal = closer
                        .join()
                        .expect("batch-close closer joins")
                        .expect("batch-close succeeds");
                    let snapshot = cell.snapshot();
                    snapshot.assert_conserved();
                    assert_eq!(snapshot.phase, RoutePhase::Closed);
                    assert_eq!(snapshot.terminal, 1);
                    drop(terminal);
                });
            }

            #[test]
            fn close_does_not_wait_for_prompt_claim_or_queued_notice() {
                bounded_model(|| {
                    let (transport, cell) = setup(21, 1);
                    let claim = stage(&cell, &transport, 8, 1)
                        .expect("held-claim stage")
                        .expect("held prompt claim");
                    let terminal = cell.close().expect("claim does not fence close");
                    assert_eq!(terminal.len(), 1);
                    drop(claim);
                    drop(terminal);

                    let (transport, cell) = setup(22, 1);
                    stage(&cell, &transport, 8, 2)
                        .expect("queued-prompt stage")
                        .expect("queued prompt claim")
                        .post()
                        .expect("queued prompt post");
                    let terminal = cell.close().expect("queued prompt does not fence close");
                    assert_eq!(transport.pending(), 1);
                    assert_eq!(dispatch_all(&transport), 0);
                    let snapshot = cell.snapshot();
                    snapshot.assert_conserved();
                    assert_eq!(snapshot.phase, RoutePhase::Closed);
                    drop(terminal);
                });
            }

            #[test]
            #[should_panic(expected = "wrong-cell application omits central dispatch")]
            fn negative_control_wrong_cell_application_omits_dispatch_law() {
                bounded_model(|| {
                    let transport = NoticeTransport::new(1, 4);
                    let first =
                        candidate::Cell::new_with_transport_and_id(0, 4, &transport, CellId(23));
                    let second =
                        candidate::Cell::new_with_transport_and_id(0, 4, &transport, CellId(24));
                    stage(&second, &transport, 9, 0)
                        .expect("second seed stage")
                        .expect("second seed claim")
                        .post()
                        .expect("second seed post");
                    assert_eq!(dispatch_all(&transport), 1);

                    stage(&first, &transport, 9, 1)
                        .expect("first negative stage")
                        .expect("first negative claim")
                        .post()
                        .expect("first negative post");
                    let notice = transport.take(0).pop_front().expect("first notice");
                    let applied = second.apply_notice(notice, &transport).1;
                    assert_eq!(applied, 1, "wrong-cell application omits central dispatch");
                });
            }

            #[test]
            #[should_panic(expected = "omitting owner Drop loses its mandatory repost")]
            fn negative_control_forgetting_owner_omits_drop_repost() {
                bounded_model(|| {
                    let (transport, cell) = setup(27, 1);
                    stage(&cell, &transport, 9, 2)
                        .expect("Drop negative stage")
                        .expect("Drop negative claim")
                        .post()
                        .expect("Drop negative post");
                    let notice = transport.take(0).pop_front().expect("Drop negative notice");
                    let owner = cell
                        .accept_notice(notice, &transport)
                        .expect("Drop negative owner");
                    std::mem::forget(owner);
                    assert_eq!(
                        dispatch_all(&transport),
                        1,
                        "omitting owner Drop loses its mandatory repost"
                    );
                });
            }
        }
    };
}

candidate_suite!(candidate_a, candidate_a);
candidate_suite!(candidate_b, candidate_b);
