#![forbid(unsafe_code)]

use std::sync::Arc;

use arrival_ingress_tokio_notify::common::{Payload, StageClass};

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }
}

macro_rules! property_suite {
    ($module_name:ident, $candidate:ident) => {
        mod $module_name {
            use super::*;
            use arrival_ingress_tokio_notify::$candidate as candidate;

            trait TestCellOps {
                fn stage(
                    &self,
                    payload: Payload,
                    class: StageClass,
                ) -> Result<
                    Option<candidate::WakeClaim>,
                    arrival_ingress_tokio_notify::common::ProtocolError,
                >;
                fn reserve_trace(
                    &self,
                ) -> Result<
                    candidate::TraceReservation,
                    arrival_ingress_tokio_notify::common::ProtocolError,
                >;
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
                ) -> Result<
                    Option<candidate::WakeClaim>,
                    arrival_ingress_tokio_notify::common::ProtocolError,
                > {
                    self.resolve()?.try_stage(payload, class)
                }

                fn reserve_trace(
                    &self,
                ) -> Result<
                    candidate::TraceReservation,
                    arrival_ingress_tokio_notify::common::ProtocolError,
                > {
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

            fn drain(cell: &Arc<candidate::Cell>) -> usize {
                let mut total = 0;
                for _ in 0..16 {
                    let current = cell.drain_transport(0).1 + cell.drain_transport(1).1;
                    total += current;
                    if cell.transport().pending() == 0 {
                        break;
                    }
                }
                total
            }

            fn partially_apply(cell: &Arc<candidate::Cell>, budget: usize) {
                let transport = cell.transport();
                for home in 0..2 {
                    for notice in transport.take(home) {
                        let Some(owner) = cell.accept_notice(notice, &transport) else {
                            continue;
                        };
                        if budget == 0 {
                            drop(owner);
                            continue;
                        }
                        let mut batch = owner.begin_batch().unwrap();
                        for index in 0..budget {
                            let Some(entry) = batch.next_entry() else {
                                break;
                            };
                            if index + 1 == budget && budget % 2 == 0 {
                                drop(entry);
                                break;
                            }
                            entry.commit();
                        }
                        let _ = batch.finish();
                    }
                }
            }

            #[test]
            fn deterministic_state_machine_conserves_every_committed_entry() {
                for seed in 1..=64_u64 {
                    let cell = candidate::Cell::new(0, 2, 32, 2048);
                    let mut rng = Lcg(seed);
                    let mut next_sequence = [0_u64; 2];
                    for _ in 0..512 {
                        match rng.next() % 8 {
                            0..=2 => {
                                let sender = (rng.next() & 1) as usize;
                                let payload = Payload::new(sender as u64, next_sequence[sender]);
                                next_sequence[sender] += 1;
                                if let Some(claim) = cell
                                    .stage(payload, StageClass::SendPlain)
                                    .expect("open cell stages")
                                {
                                    if rng.next() & 1 == 0 {
                                        claim.post().unwrap();
                                    } else {
                                        drop(claim);
                                    }
                                }
                            }
                            3 => partially_apply(&cell, (rng.next() % 5) as usize),
                            4 => {
                                drain(&cell);
                            }
                            5 => {
                                let destination = 1 - cell.snapshot().route.home;
                                cell.move_to(destination).unwrap();
                            }
                            6 => {
                                let mut reservation = cell.reserve_trace().unwrap();
                                if rng.next() & 1 == 0 {
                                    reservation
                                        .record_trace(Payload::new(9, rng.next()))
                                        .unwrap();
                                }
                                if rng.next() & 1 == 0 {
                                    reservation
                                        .commit_payload(Payload::new(10, rng.next()))
                                        .unwrap();
                                } else {
                                    drop(reservation);
                                }
                            }
                            _ => {
                                let snapshot = cell.snapshot();
                                snapshot.assert_conserved();
                                if snapshot.accepted == snapshot.observed {
                                    assert_eq!(snapshot.recoverable + snapshot.queued, 0);
                                }
                            }
                        }
                        cell.snapshot().assert_conserved();
                    }
                    for _ in 0..32 {
                        drain(&cell);
                        if cell.park_ready() {
                            break;
                        }
                    }
                    assert!(cell.park_ready(), "seed {seed} did not quiesce");
                    let snapshot = cell.snapshot();
                    assert_eq!(snapshot.accepted, snapshot.observed);
                    snapshot.assert_conserved();
                    assert!(cell.close().unwrap().is_empty());
                }
            }
        }
    };
}

property_suite!(candidate_a, candidate_a);
