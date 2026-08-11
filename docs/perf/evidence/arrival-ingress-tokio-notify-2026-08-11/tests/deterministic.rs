#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::sync::{Arc, Barrier, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use arrival_ingress_tokio_notify::common::{
    CellId, NoticeTransport, Payload, PayloadAudit, PostFault, ProtocolError, RoutePhase,
    StageClass, WaitOutcome, WakeGeneration,
};

macro_rules! candidate_suite {
    ($module_name:ident, $candidate:ident) => {
        mod $module_name {
            use super::*;
            use arrival_ingress_tokio_notify::$candidate as candidate;

            trait TestCellOps {
                fn stage(
                    &self,
                    payload: Payload,
                    class: StageClass,
                ) -> Result<Option<candidate::WakeClaim>, ProtocolError>;
                fn reserve_trace(&self) -> Result<candidate::TraceReservation, ProtocolError>;
                fn transport(
                    &self,
                ) -> Arc<arrival_ingress_tokio_notify::common::NoticeTransport<candidate::WakeNotice>>;
                fn drain_transport(&self, home: usize) -> (u64, usize);
            }

            impl TestCellOps for Arc<candidate::Cell> {
                fn stage(
                    &self,
                    payload: Payload,
                    class: StageClass,
                ) -> Result<Option<candidate::WakeClaim>, ProtocolError> {
                    self.resolve()?.try_stage(payload, class)
                }

                fn reserve_trace(&self) -> Result<candidate::TraceReservation, ProtocolError> {
                    self.resolve()?.try_reserve_nif()
                }

                fn transport(
                    &self,
                ) -> Arc<arrival_ingress_tokio_notify::common::NoticeTransport<candidate::WakeNotice>>
                {
                    self.transport_root().expect("test transport online")
                }

                fn drain_transport(&self, home: usize) -> (u64, usize) {
                    let transport = self.transport();
                    let mut digest = 0_u64;
                    let mut applied = 0_usize;
                    for notice in transport.take(home) {
                        let (entry_digest, entry_applied) =
                            candidate::Cell::dispatch_notice(notice, &transport);
                        digest ^= entry_digest.rotate_left((applied % 63) as u32);
                        applied += entry_applied;
                    }
                    (digest, applied)
                }
            }

            fn cell() -> Arc<candidate::Cell> {
                candidate::Cell::new(0, 2, 64, 128)
            }

            fn drain_all(cell: &Arc<candidate::Cell>) -> usize {
                let (_, left) = cell.drain_transport(0);
                let (_, right) = cell.drain_transport(1);
                left + right
            }

            #[test]
            fn every_grouped_stage_class_including_no_producer_classes_coalesces() {
                let cell = cell();
                let mut first = None;
                for (index, class) in StageClass::ALL.into_iter().enumerate() {
                    let claim = cell
                        .stage(Payload::new(index as u64, 0), class)
                        .expect("stage class admits");
                    if first.is_none() {
                        first = claim;
                    } else {
                        assert!(claim.is_none());
                    }
                }
                first.expect("first stage claims wake").post().unwrap();
                assert_eq!(drain_all(&cell), StageClass::ALL.len());
                let snapshot = cell.snapshot();
                snapshot.assert_conserved();
                assert_eq!(snapshot.accepted, StageClass::ALL.len() as u64);
                assert_eq!(snapshot.observed, snapshot.accepted);
                let counters = cell.counters();
                assert_eq!(counters.transactions, StageClass::ALL.len() as u64);
                assert_eq!(counters.entries, StageClass::ALL.len() as u64);
                assert_eq!(counters.initial_notices, 1);
                assert!(cell.park_ready());
            }

            #[test]
            fn reserve_and_wake_preflight_fail_without_publishing_bytes_or_state() {
                let cell = cell();
                let before = cell.snapshot();
                cell.fail_next_reserve_for_test();
                assert!(matches!(
                    cell.stage(Payload::new(0, 0), StageClass::SendPlain),
                    Err(ProtocolError::Capacity)
                ));
                assert_eq!(cell.snapshot(), before);

                let max = candidate::Cell::max_wake_generation_for_test();
                cell.force_frontiers_for_test(0, 0, max);
                let before = cell.snapshot();
                assert!(matches!(
                    cell.stage(Payload::new(0, 1), StageClass::SendPlain),
                    Err(ProtocolError::WakeGenerationExhausted)
                        | Err(ProtocolError::PackedWakeExhausted)
                ));
                assert_eq!(cell.snapshot(), before);

                cell.force_frontiers_for_test(u64::MAX, u64::MAX, 0);
                let before = cell.snapshot();
                assert!(matches!(
                    cell.stage(Payload::new(0, 2), StageClass::SendPlain),
                    Err(ProtocolError::FrontierExhausted)
                ));
                assert_eq!(cell.snapshot(), before);
                let counters = cell.counters();
                assert_eq!(counters.delivery_attempts, 3);
                assert_eq!(counters.delivery_rejects, 3);
                assert_eq!(counters.transactions, 0);
                assert_eq!(counters.entries, 0);
            }

            #[test]
            fn claim_transport_faults_retry_with_exact_notice_pins() {
                for (fault, expected_notices, expected_reposts) in [
                    (PostFault::BeforeEnqueue, 1, 0),
                    (PostFault::AfterEnqueue, 2, 1),
                    (PostFault::AfterNotify, 2, 1),
                ] {
                    let cell = cell();
                    let claim = cell
                        .stage(Payload::new(0, 0), StageClass::SendPlain)
                        .unwrap()
                        .unwrap();
                    assert!(claim.post_with_fault(fault).is_err());
                    assert_eq!(cell.transport().pending(), expected_notices);
                    assert!(cell.transport().notify_count() >= 1);
                    assert_eq!(drain_all(&cell), 1);
                    let counters = cell.counters();
                    assert_eq!(counters.initial_notices, 1);
                    assert_eq!(counters.reposts, expected_reposts);
                    assert!(cell.park_ready());
                }
            }

            #[test]
            fn owner_and_partial_batch_drop_recover_ordered_suffix() {
                let cell = cell();
                let first = cell
                    .stage(Payload::new(7, 0), StageClass::SendPlain)
                    .unwrap()
                    .unwrap();
                cell.stage(Payload::new(7, 1), StageClass::SendPlain)
                    .unwrap();
                cell.stage(Payload::new(7, 2), StageClass::SendPlain)
                    .unwrap();
                first.post().unwrap();

                let notice = cell.transport().take(0).pop_front().unwrap();
                let transport = cell.transport();
                let owner = cell.accept_notice(notice, &transport).unwrap();
                drop(owner);
                let notice = cell.transport().take(0).pop_front().unwrap();
                let owner = cell.accept_notice(notice, &transport).unwrap();
                let mut batch = owner.begin_batch().unwrap();
                let first = batch.next_entry().unwrap();
                assert_eq!(first.payload().sequence(), 0);
                first.commit();
                let second = batch.next_entry().unwrap();
                assert_eq!(second.payload().sequence(), 1);
                drop(second);
                drop(batch);

                assert_eq!(drain_all(&cell), 2);
                let snapshot = cell.snapshot();
                assert_eq!(snapshot.accepted, 3);
                assert_eq!(snapshot.observed, 3);
                snapshot.assert_conserved();
                let counters = cell.counters();
                assert_eq!(counters.initial_notices, 1);
                assert_eq!(counters.reposts, 2);
            }

            #[test]
            fn stable_cell_stages_during_movement_and_restamps_after_seating() {
                let cell = cell();
                cell.begin_move_for_test().unwrap();
                let claim = cell
                    .stage(Payload::new(0, 0), StageClass::SendPlain)
                    .unwrap()
                    .unwrap();
                drop(claim);
                let moving = cell.snapshot();
                assert_eq!(moving.phase, RoutePhase::Moving);
                assert_eq!(moving.wake_tag, 4);
                assert_eq!(cell.transport().pending(), 0);
                cell.finish_move_for_test(1).unwrap();
                assert_eq!(cell.transport().pending(), 1);
                assert_eq!(cell.drain_transport(1).1, 1);
                assert!(cell.park_ready());
                let counters = cell.counters();
                assert_eq!(counters.initial_notices, 1);
                assert_eq!(counters.reposts, 0);

                let moved_post = candidate::Cell::new(0, 2, 8, 16);
                moved_post
                    .stage(Payload::new(0, 1), StageClass::SendPlain)
                    .unwrap()
                    .unwrap()
                    .post()
                    .unwrap();
                moved_post.begin_move_for_test().unwrap();
                moved_post.finish_move_for_test(1).unwrap();
                assert_eq!(moved_post.drain_transport(1).1, 1);
                assert_eq!(moved_post.drain_transport(0).1, 0);
                let counters = moved_post.counters();
                assert_eq!(counters.initial_notices, 1);
                assert_eq!(counters.reposts, 1);
            }

            #[test]
            fn move_and_reuse_preflight_are_failure_atomic_and_live_is_last() {
                let cell = cell();
                cell.force_route_for_test(1, u64::MAX, RoutePhase::Live);
                let before = cell.snapshot();
                assert_eq!(cell.move_to(1), Err(ProtocolError::RouteEpochExhausted));
                assert_eq!(cell.snapshot(), before);

                let transport: Arc<NoticeTransport<candidate::WakeNotice>> =
                    NoticeTransport::new(2, 8);
                let seat = candidate::Seat::new_with_transport(0, 8, &transport, CellId(30_001));
                seat.force_route_for_test(u64::MAX, 1, RoutePhase::Live);
                let claim = seat
                    .resolve()
                    .unwrap()
                    .try_stage(Payload::new(0, 0), StageClass::SendPlain)
                    .unwrap()
                    .unwrap();
                claim.post().unwrap();
                let notice = transport.take(0).pop_front().unwrap();
                assert_eq!(candidate::Cell::dispatch_notice(notice, &transport).1, 1);
                drop(seat.close().unwrap());
                let before = seat.snapshot();
                assert!(matches!(
                    seat.publish_fresh(0),
                    Err(ProtocolError::CellGenerationExhausted)
                ));
                assert_eq!(seat.snapshot(), before);
                assert!(matches!(
                    seat.publish_fresh(usize::MAX),
                    Err(ProtocolError::Stale)
                ));
                assert_eq!(seat.snapshot(), before);
            }

            #[test]
            fn close_before_install_publishes_only_a_fresh_generation() {
                let transport: Arc<NoticeTransport<candidate::WakeNotice>> =
                    NoticeTransport::new(1, 8);
                let seat = candidate::Seat::new_with_transport(0, 8, &transport, CellId(30_002));
                assert!(!seat.snapshot().installed);
                assert!(seat.close().unwrap().is_empty());
                assert_eq!(seat.snapshot().phase, RoutePhase::Closed);
                seat.publish_fresh(0).unwrap();
                assert_eq!(seat.snapshot().phase, RoutePhase::Live);
                assert!(!seat.snapshot().installed);
                seat.resolve()
                    .unwrap()
                    .try_stage(Payload::new(0, 0), StageClass::SendPlain)
                    .unwrap()
                    .unwrap()
                    .post()
                    .unwrap();
                let notice = transport.take(0).pop_front().unwrap();
                assert_eq!(candidate::Cell::dispatch_notice(notice, &transport).1, 1);
            }

            #[test]
            fn stale_forged_and_old_generation_notices_are_rejected() {
                let cell = cell();
                let forged = candidate::WakeNotice::new(
                    Arc::clone(&cell),
                    cell.snapshot().route,
                    WakeGeneration(77),
                );
                assert!(!cell.notice_is_current_for_test(&forged));
                drop(forged);

                let claim = cell
                    .stage(Payload::new(0, 0), StageClass::SendPlain)
                    .unwrap()
                    .unwrap();
                claim.post().unwrap();
                let old = cell.transport().take(0).pop_front().unwrap();
                let old_route = old.route();
                let old_wake = old.wake();
                assert!(cell.notice_is_current_for_test(&old));
                let transport = cell.transport();
                let owner = cell.accept_notice(old, &transport).unwrap();
                let mut batch = owner.begin_batch().unwrap();
                while let Some(entry) = batch.next_entry() {
                    entry.commit();
                }
                assert!(batch.finish().unwrap().is_none());
                cell.close().unwrap();
                let stale = candidate::WakeNotice::new(Arc::clone(&cell), old_route, old_wake);
                assert!(!cell.notice_is_current_for_test(&stale));
                drop(stale);
            }

            #[test]
            fn nif_denominators_cover_payload_trace_recursion_move_and_drop() {
                let payload_only = cell();
                payload_only
                    .reserve_trace()
                    .unwrap()
                    .commit_payload(Payload::new(1, 0))
                    .unwrap();
                assert_eq!(drain_all(&payload_only), 1);
                assert_eq!(payload_only.counters().transactions, 1);
                assert_eq!(payload_only.counters().reservation_attempts, 1);
                assert_eq!(payload_only.counters().reservation_commits, 1);

                let trace_payload = cell();
                let mut reservation = trace_payload.reserve_trace().unwrap();
                reservation.record_trace(Payload::new(2, 0)).unwrap();
                reservation.commit_payload(Payload::new(2, 1)).unwrap();
                assert_eq!(drain_all(&trace_payload), 2);
                assert_eq!(trace_payload.counters().initial_notices, 1);

                let trace_only = cell();
                let mut reservation = trace_only.reserve_trace().unwrap();
                reservation.record_trace(Payload::new(3, 0)).unwrap();
                drop(reservation);
                assert_eq!(drain_all(&trace_only), 1);
                assert_eq!(trace_only.counters().reservation_drops, 1);
                assert_eq!(trace_only.counters().reservation_commits, 0);

                let before_trace = cell();
                drop(before_trace.reserve_trace().unwrap());
                assert_eq!(before_trace.counters().transactions, 0);
                assert_eq!(before_trace.counters().reservation_drops, 1);

                let self_trace = cell();
                let mut reservation = self_trace.reserve_trace().unwrap();
                reservation.record_trace(Payload::new(4, 0)).unwrap();
                assert_eq!(
                    reservation.record_trace(Payload::new(4, 1)),
                    Err(ProtocolError::Busy)
                );
                reservation.commit_payload(Payload::new(4, 2)).unwrap();
                assert_eq!(drain_all(&self_trace), 2);
                let counters = self_trace.counters();
                assert_eq!(counters.transactions, 1);
                assert_eq!(counters.entries, 2);
                assert_eq!(counters.initial_notices, 1);

                let moving = cell();
                let mut reservation = moving.reserve_trace().unwrap();
                reservation.record_trace(Payload::new(5, 0)).unwrap();
                moving.begin_move_for_test().unwrap();
                reservation.commit_payload(Payload::new(5, 1)).unwrap();
                moving.finish_move_for_test(1).unwrap();
                assert_eq!(moving.drain_transport(1).1, 2);

                // A different tracer is a distinct exact cell and therefore a
                // distinct reservation/transaction, never folded into the
                // target cell's denominator.
                let other_tracer = cell();
                let mut reservation = other_tracer.reserve_trace().unwrap();
                reservation.record_trace(Payload::new(6, 0)).unwrap();
                drop(reservation);
                assert_eq!(drain_all(&other_tracer), 1);
                assert_eq!(other_tracer.counters().transactions, 1);
                assert_eq!(moving.counters().transactions, 1);

                // A trace callback can re-enter route resolution. Checked
                // exhaustion changes neither the reservation nor its first
                // claim, and the later payload still commits exactly once.
                let reentrant = cell();
                let mut reservation = reentrant.reserve_trace().unwrap();
                reservation.record_trace(Payload::new(7, 0)).unwrap();
                reentrant.force_route_for_test(1, u64::MAX, RoutePhase::Live);
                let before = reentrant.snapshot();
                assert_eq!(
                    reentrant.move_to(1),
                    Err(ProtocolError::RouteEpochExhausted)
                );
                assert_eq!(reentrant.snapshot(), before);
                reservation.commit_payload(Payload::new(7, 1)).unwrap();
                assert_eq!(drain_all(&reentrant), 2);
            }

            #[test]
            fn close_waits_for_trace_reservation_without_holding_route_or_ingress() {
                let cell = cell();
                let reservation = cell.reserve_trace().unwrap();
                let barrier = Arc::new(Barrier::new(2));
                let worker_cell = Arc::clone(&cell);
                let worker_barrier = Arc::clone(&barrier);
                let worker = thread::spawn(move || {
                    worker_barrier.wait();
                    worker_cell.close().unwrap()
                });
                barrier.wait();
                thread::yield_now();
                drop(reservation);
                assert!(worker.join().unwrap().is_empty());
                assert_eq!(cell.snapshot().phase, RoutePhase::Closed);
            }

            #[test]
            fn admitted_nif_commits_through_closing_then_close_settles_it() {
                let audit = Box::leak(Box::new(PayloadAudit::new()));
                let cell = cell();
                let mut reservation = cell.reserve_trace().unwrap();
                let closing = Arc::clone(&cell);
                let worker = thread::spawn(move || closing.close().unwrap());
                let deadline = Instant::now() + Duration::from_secs(1);
                while cell.snapshot().phase != RoutePhase::Closing {
                    assert!(Instant::now() < deadline, "close did not seal route");
                    thread::yield_now();
                }
                reservation
                    .record_trace(Payload::new_with_audit(9, 0, audit))
                    .unwrap();
                reservation
                    .commit_payload(Payload::new_with_audit(9, 1, audit))
                    .unwrap();
                let retired = worker.join().unwrap();
                drop(retired);
                let snapshot = cell.snapshot();
                assert_eq!(snapshot.phase, RoutePhase::Closed);
                assert_eq!(snapshot.accepted, 2);
                assert_eq!(snapshot.terminal, 2);
                snapshot.assert_conserved();
                assert_eq!(audit.snapshot(), (2, 2));
                let counters = cell.counters();
                assert_eq!(counters.reservation_attempts, 1);
                assert_eq!(
                    counters.reservation_attempts,
                    counters.reservation_commits
                        + counters.reservation_rejects
                        + counters.reservation_drops
                );
            }

            #[test]
            fn movement_seating_loses_cleanly_when_close_wins() {
                let cell = cell();
                cell.begin_move_for_test().unwrap();
                drop(
                    cell.stage(Payload::new(0, 0), StageClass::SendPlain)
                        .unwrap()
                        .unwrap(),
                );
                let publish_pin = cell.hold_publish_for_test();
                let moving = Arc::clone(&cell);
                let worker = thread::spawn(move || moving.finish_move_for_test(1));
                let deadline = Instant::now() + Duration::from_secs(1);
                while cell.snapshot().phase != RoutePhase::MovingSeating {
                    assert!(
                        Instant::now() < deadline,
                        "movement did not seal publishers"
                    );
                    thread::yield_now();
                }
                let retired = cell.close().unwrap();
                drop(publish_pin);
                assert_eq!(worker.join().unwrap(), Err(ProtocolError::Closed));
                assert_eq!(retired.len(), 1);
                drop(retired);
                let snapshot = cell.snapshot();
                assert_eq!(snapshot.phase, RoutePhase::Closed);
                assert_eq!(snapshot.accepted, 1);
                assert_eq!(snapshot.terminal, 1);
                snapshot.assert_conserved();
            }

            #[test]
            fn shutdown_transport_terminally_disarms_prompt_drop() {
                let closed_transport: Arc<NoticeTransport<candidate::WakeNotice>> =
                    NoticeTransport::new(1, 8);
                let closed_cell = candidate::Cell::new_with_transport(0, 8, &closed_transport);
                let claim = closed_cell
                    .resolve()
                    .unwrap()
                    .try_stage(Payload::new(0, 0), StageClass::SendPlain)
                    .unwrap()
                    .unwrap();
                let drained = closed_transport.shutdown();
                assert!(drained.iter().all(VecDeque::is_empty));
                drop(claim);
                let snapshot = closed_cell.snapshot();
                assert_eq!(snapshot.terminal, 1);
                snapshot.assert_conserved();

                let queued_transport: Arc<NoticeTransport<candidate::WakeNotice>> =
                    NoticeTransport::new(1, 8);
                let queued_cell = candidate::Cell::new_with_transport(0, 8, &queued_transport);
                queued_cell
                    .resolve()
                    .unwrap()
                    .try_stage(Payload::new(0, 1), StageClass::SendPlain)
                    .unwrap()
                    .unwrap()
                    .post()
                    .unwrap();
                let retired = queued_cell.close().unwrap();
                let drained = queued_transport.shutdown();
                let applied = drained
                    .into_iter()
                    .flatten()
                    .map(|notice| candidate::Cell::dispatch_notice(notice, &queued_transport).1)
                    .sum::<usize>();
                assert_eq!(applied, 0);
                assert_eq!(queued_cell.snapshot().terminal, 1);
                drop(retired);
            }

            #[test]
            fn poison_recovery_preserves_queue_before_poke_and_conservation() {
                let cell = cell();
                drop(cell.reserve_trace().unwrap());
                cell.poison_for_test();
                let claim = cell
                    .stage(Payload::new(0, 0), StageClass::SendPlain)
                    .unwrap()
                    .unwrap();
                claim.post().unwrap();
                assert_eq!(cell.transport().pending(), 1);
                assert!(cell.transport().notify_count() >= 1);
                assert_eq!(drain_all(&cell), 1);
                cell.snapshot().assert_conserved();
            }

            #[test]
            fn pristine_n1_has_zero_ingress_touch_and_installed_n1_reconciles() {
                let cell = candidate::Cell::new(0, 1, 8, 16);
                let _digest = candidate::Cell::local_n1_bypass(Payload::new(0, 0));
                assert!(!cell.is_installed());
                assert!(cell.park_ready());
                let claim = cell
                    .stage(Payload::new(1, 0), StageClass::SendPlain)
                    .unwrap()
                    .unwrap();
                claim.post().unwrap();
                assert!(cell.is_installed());
                assert!(!cell.park_ready());
                assert_eq!(cell.drain_transport(0).1, 1);
                assert!(cell.park_ready());
            }

            #[test]
            fn two_real_producers_coalesce_without_losing_entries() {
                let cell = cell();
                let mut workers = Vec::new();
                for sender in 0..2_u64 {
                    let cell = Arc::clone(&cell);
                    workers.push(thread::spawn(move || {
                        let mut claims = Vec::new();
                        for sequence in 0..64_u64 {
                            if let Some(claim) = cell
                                .stage(Payload::new(sender, sequence), StageClass::SendPlain)
                                .unwrap()
                            {
                                claims.push(claim);
                            }
                        }
                        for claim in claims {
                            claim.post().unwrap();
                        }
                    }));
                }
                for worker in workers {
                    worker.join().unwrap();
                }
                assert_eq!(drain_all(&cell), 128);
                let snapshot = cell.snapshot();
                assert_eq!(snapshot.accepted, 128);
                assert_eq!(snapshot.observed, 128);
                snapshot.assert_conserved();
            }

            #[test]
            fn shared_lane_dispatch_preserves_foreign_work_and_fences_fresh_generation() {
                let transport: Arc<NoticeTransport<candidate::WakeNotice>> =
                    NoticeTransport::new(1, 8);
                let first = candidate::Seat::new_with_transport(0, 8, &transport, CellId(40_001));
                let second = candidate::Seat::new_with_transport(0, 8, &transport, CellId(40_002));
                first
                    .resolve()
                    .unwrap()
                    .try_stage(Payload::new(1, 0), StageClass::SendPlain)
                    .unwrap()
                    .unwrap()
                    .post()
                    .unwrap();
                second
                    .resolve()
                    .unwrap()
                    .try_stage(Payload::new(2, 0), StageClass::SendPlain)
                    .unwrap()
                    .unwrap()
                    .post()
                    .unwrap();
                let first_generation = first.snapshot().route.cell;
                let retired = first.close().unwrap();
                assert_eq!(retired.len(), 1);
                drop(retired);
                assert!(matches!(first.publish_fresh(0), Err(ProtocolError::Busy)));

                let notices = transport.take(0);
                assert_eq!(notices.len(), 2);
                assert_eq!(notices[0].route().cell_id, CellId(40_001));
                assert_eq!(notices[1].route().cell_id, CellId(40_002));
                let mut applied = 0;
                for notice in notices {
                    applied += candidate::Cell::dispatch_notice(notice, &transport).1;
                }
                assert_eq!(applied, 1);
                assert_eq!(second.snapshot().observed, 1);
                first.publish_fresh(0).unwrap();
                assert_ne!(first.snapshot().route.cell, first_generation);
            }

            #[test]
            fn tokio_queue_predicate_covers_notify_order_coalescing_and_shutdown() {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .unwrap();
                let cell = cell();
                let transport = cell.transport();
                let first = cell
                    .stage(Payload::new(0, 0), StageClass::SendPlain)
                    .unwrap()
                    .unwrap();
                cell.stage(Payload::new(0, 1), StageClass::SendPlain)
                    .unwrap();
                first.post().unwrap();
                let WaitOutcome::Batch(notices) = runtime.block_on(transport.wait_and_take(0)) else {
                    panic!("queued work precedes wait")
                };
                assert_eq!(notices.len(), 1);
                assert_eq!(
                    candidate::Cell::dispatch_notice(
                        notices.into_iter().next().unwrap(),
                        &transport,
                    )
                    .1,
                    2
                );

                let waiter_transport = Arc::clone(&transport);
                let waiter = runtime.spawn(async move { waiter_transport.wait_and_take(0).await });
                thread::yield_now();
                cell.stage(Payload::new(0, 2), StageClass::SendPlain)
                    .unwrap()
                    .unwrap()
                    .post()
                    .unwrap();
                let WaitOutcome::Batch(notices) = runtime.block_on(waiter).unwrap() else {
                    panic!("post wakes waiter")
                };
                assert_eq!(
                    candidate::Cell::dispatch_notice(
                        notices.into_iter().next().unwrap(),
                        &transport,
                    )
                    .1,
                    1
                );

                let shutdown_transport: Arc<NoticeTransport<candidate::WakeNotice>> =
                    NoticeTransport::new(1, 0);
                let waiter_transport = Arc::clone(&shutdown_transport);
                let waiter = runtime.spawn(async move { waiter_transport.wait_and_take(0).await });
                thread::yield_now();
                let drained = shutdown_transport.shutdown();
                assert!(drained.iter().all(VecDeque::is_empty));
                assert!(matches!(
                    runtime.block_on(waiter).unwrap(),
                    WaitOutcome::Closed
                ));
            }

            #[test]
            fn close_waits_only_payload_owners_not_prompt_or_arrival_pins() {
                let transport: Arc<NoticeTransport<candidate::WakeNotice>> =
                    NoticeTransport::new(1, 8);
                let seat = candidate::Seat::new_with_transport(0, 8, &transport, CellId(50_001));
                let stale_pin = seat.resolve().unwrap();
                let prompt = seat
                    .resolve()
                    .unwrap()
                    .try_stage(Payload::new(0, 0), StageClass::SendPlain)
                    .unwrap()
                    .unwrap();
                let retired = seat.close().unwrap();
                assert_eq!(retired.len(), 1);
                assert!(matches!(
                    stale_pin.try_stage(Payload::new(0, 1), StageClass::SendPlain),
                    Err(ProtocolError::Closed)
                ));
                assert!(matches!(seat.publish_fresh(0), Err(ProtocolError::Busy)));
                drop(prompt);
                drop(retired);
                seat.publish_fresh(0).unwrap();

                let batch_cell = cell();
                batch_cell
                    .stage(Payload::new(0, 0), StageClass::SendPlain)
                    .unwrap()
                    .unwrap()
                    .post()
                    .unwrap();
                let notice = batch_cell.transport().take(0).pop_front().unwrap();
                let batch_transport = batch_cell.transport();
                let batch = batch_cell
                    .accept_notice(notice, &batch_transport)
                    .unwrap()
                    .begin_batch()
                    .unwrap();
                let (done_tx, done_rx) = mpsc::channel();
                let closing = Arc::clone(&batch_cell);
                let worker = thread::spawn(move || {
                    let retired = closing.close().unwrap();
                    done_tx.send(retired).unwrap();
                });
                thread::sleep(Duration::from_millis(5));
                assert!(matches!(done_rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
                drop(batch);
                let retired = done_rx.recv_timeout(Duration::from_secs(1)).unwrap();
                worker.join().unwrap();
                assert_eq!(retired.len(), 0);
                assert_eq!(batch_cell.snapshot().terminal, 1);
            }

            #[test]
            fn every_repost_path_uses_the_same_fault_aware_armed_post() {
                let owner_cell = cell();
                owner_cell
                    .stage(Payload::new(0, 0), StageClass::SendPlain)
                    .unwrap()
                    .unwrap()
                    .post()
                    .unwrap();
                let notice = owner_cell.transport().take(0).pop_front().unwrap();
                let owner_transport = owner_cell.transport();
                let owner = owner_cell.accept_notice(notice, &owner_transport).unwrap();
                assert!(owner.abandon_with_fault(PostFault::AfterEnqueue).is_err());
                assert_eq!(owner_cell.transport().pending(), 2);
                assert_eq!(drain_all(&owner_cell), 1);

                let batch_cell = cell();
                batch_cell
                    .stage(Payload::new(0, 0), StageClass::SendPlain)
                    .unwrap()
                    .unwrap()
                    .post()
                    .unwrap();
                let notice = batch_cell.transport().take(0).pop_front().unwrap();
                let batch_transport = batch_cell.transport();
                let batch = batch_cell
                    .accept_notice(notice, &batch_transport)
                    .unwrap()
                    .begin_batch()
                    .unwrap();
                assert!(batch.abandon_with_fault(PostFault::BeforeEnqueue).is_err());
                assert_eq!(batch_cell.transport().pending(), 1);
                assert_eq!(drain_all(&batch_cell), 1);

                let moving = cell();
                moving.begin_move_for_test().unwrap();
                drop(
                    moving
                        .stage(Payload::new(0, 0), StageClass::SendPlain)
                        .unwrap()
                        .unwrap(),
                );
                assert!(
                    moving
                        .finish_move_with_fault_for_test(1, PostFault::AfterNotify)
                        .is_err()
                );
                assert_eq!(moving.transport().pending(), 2);
                assert_eq!(moving.drain_transport(1).1, 1);
            }

            #[test]
            fn payload_construction_drop_and_terminal_ownership_balance_exactly() {
                let audit = Box::leak(Box::new(PayloadAudit::new()));
                let cell = cell();
                let claim = cell
                    .stage(Payload::new_with_audit(0, 0, audit), StageClass::SendPlain)
                    .unwrap()
                    .unwrap();
                claim.post().unwrap();
                assert_eq!(drain_all(&cell), 1);
                assert_eq!(audit.snapshot(), (1, 1));

                let claim = cell
                    .stage(Payload::new_with_audit(0, 1, audit), StageClass::SendPlain)
                    .unwrap()
                    .unwrap();
                claim.post().unwrap();
                let retired = cell.close().unwrap();
                assert_eq!(retired.len(), 1);
                assert_eq!(cell.snapshot().terminal, 1);
                assert_eq!(audit.snapshot(), (2, 1));
                drop(retired);
                assert_eq!(audit.snapshot(), (2, 2));
            }
        }
    };
}

candidate_suite!(candidate_a, candidate_a);
