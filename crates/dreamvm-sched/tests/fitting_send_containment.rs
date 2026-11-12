//! A burst of real BEAM sends reuses one terminal preparation per Dispatcher.
#![cfg(all(feature = "beam", feature = "test-observability"))]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler, SchedulerSet, effect_counters};
use erly_etf::Term;

#[test]
fn fitting_send_burst_reuses_dispatcher_containment() {
    run_fitting_send_burst(1, false);
}

#[test]
fn fitting_send_burst_uses_quiet_local_routes_with_sibling_schedulers() {
    run_fitting_send_burst(4, false);
}

#[test]
fn fitting_send_burst_publishes_to_a_sibling_without_dispatcher_stops() {
    run_fitting_send_burst(2, true);
}

fn run_fitting_send_burst(scheduler_count: usize, remote_producer: bool) {
    std::thread::Builder::new()
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let _entered = runtime.enter();
            let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
            let mut bifs = BifTable::new();
            bifs.extend_process_bif_resolver();
            let primary = Scheduler::new(AtomTable::default(), bifs).unwrap();
            let mut schedulers = if remote_producer {
                // Production birth placement distributes the producer cohort.
                SchedulerSet::build(primary, scheduler_count)
            } else {
                SchedulerSet::build_with_home_of(primary, scheduler_count, Arc::new(|_| 0))
            }
            .into_schedulers();
            let scheduler = &mut schedulers[0];
            let mut module = None;
            for name in ["otp/erlang", "otp/maps", "soak_mailbox"] {
                let parsed =
                    dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
                let lowered =
                    dreamvm_ir::lower(&parsed, scheduler.arc_environment().bifs.bif_table.as_ref())
                        .unwrap();
                let activated = scheduler
                    .activate_portable_module(Arc::new(lowered))
                    .unwrap();
                if name == "soak_mailbox" {
                    module = Some(activated);
                }
            }
            let function = scheduler.atom_table().intern("fitting_run").unwrap();
            let producers = if remote_producer { 2 } else { 1 };
            let total = producers * 128;
            let entry = scheduler
                .prepare_selected_direct_entry(
                    function,
                    &[Term::Integer(producers), Term::Integer(128)],
                )
                .unwrap();
            drop(effect_counters::take());
            // Keep the receiver's storage comfortably above the complete
            // 128-message burst: each work tuple needs four words, while this
            // minimum also leaves room for launch and map-tracking work.
            // fitting_run performs a real collection before launch, which
            // materializes the minimum as vacant RegionSet storage. Setting
            // the spawn policy alone does not establish a fitting tail.
            let pid = scheduler.spawn_activated_module(
                module.unwrap(),
                entry,
                SpawnOpts {
                    min_heap_size: Some(128 * 32),
                    ..SpawnOpts::default()
                },
            );
            let mut finished = false;
            let mut sibling_active = false;
            for _ in 0..500_000 {
                for (home, scheduler) in schedulers.iter_mut().enumerate() {
                    let step = scheduler.run_one();
                    if home != 0 && !matches!(&step, RunResult::Drained) {
                        sibling_active = true;
                    }
                    match step {
                        RunResult::Exited(exited, _, value) if exited == pid => {
                            assert_eq!(
                                dreamvm_etf::owned_to_etf(value).unwrap(),
                                Term::Tuple(vec![
                                    Term::Atom(erly_symbols::Atom::known("ok")),
                                    if total <= 255 {
                                        Term::SmallInteger(total as u8)
                                    } else {
                                        Term::Integer(total)
                                    },
                                    Term::Atom(erly_symbols::Atom::known("true")),
                                ])
                            );
                            finished = true;
                            break;
                        }
                        RunResult::Exception(exited, error) if exited == pid => {
                            panic!("the real burst fixture raised {error:?}");
                        }
                        _ => {}
                    }
                }
                if finished {
                    break;
                }
            }
            assert!(finished, "the receiver finishes its FIFO and count checks");
            if remote_producer {
                assert!(
                    sibling_active,
                    "the producer executes on its configured sibling home"
                );
            }
            let counts = effect_counters::take();
            assert_eq!(
                counts.fitting_sends_published,
                (total + 1) as u64,
                "all work messages and the final sentinel must fit: {counts:?}"
            );
            assert_eq!(
                counts.stops_of("SelectedSendRequested"),
                0,
                "the complete measured burst retains its fitting capacity: {counts:?}"
            );
            assert!(
                counts.fitting_effect_containment_preparations > 0,
                "{counts:?}"
            );
            assert!(
                counts.fitting_sends_published > counts.fitting_effect_containment_preparations,
                "a burst reuses its prepared cleanup allocation: {counts:?}"
            );
            assert!(
                counts.fitting_effect_containment_preparations <= counts.dispatcher_runs,
                "each dispatcher prepares containment at most once: {counts:?}"
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn oversized_sibling_send_falls_back_once_and_preserves_the_original_payload() {
    std::thread::Builder::new()
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let primary = Scheduler::new(AtomTable::default(), BifTable::new()).unwrap();
            let mut schedulers = SchedulerSet::build(primary, 2).into_schedulers();
            let parsed = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
                "selected_send_destinations",
            ))
            .unwrap();
            let lowered = dreamvm_ir::lower(
                &parsed,
                schedulers[0].arc_environment().bifs.bif_table.as_ref(),
            )
            .unwrap();
            let module = schedulers[0]
                .activate_portable_module(Arc::new(lowered))
                .unwrap();
            let receive_two = schedulers[0].atom_table().intern("receive_two").unwrap();
            let receiver = schedulers[1].spawn_activated_module(
                Arc::clone(&module),
                dreamvm_sched::EntryPoint {
                    function: receive_two,
                    args: Vec::new(),
                },
                SpawnOpts::default(),
            );
            let payload = Term::Tuple(vec![Term::SmallInteger(7); 1024]);
            let entry = schedulers[0]
                .prepare_selected_direct_entry(
                    schedulers[0].atom_table().intern("bang").unwrap(),
                    &[Term::Pid(receiver.to_erly()), payload.clone()],
                )
                .unwrap();
            let sender = schedulers[0].spawn_activated_module(module, entry, SpawnOpts::default());
            drop(effect_counters::take());
            let mut sent = false;
            let mut received = false;
            for _ in 0..1000 {
                for scheduler in &mut schedulers {
                    match scheduler.run_one() {
                        RunResult::Exited(pid, _, value) if pid == sender => {
                            assert!(!sent, "the original sender completes once");
                            assert_eq!(dreamvm_etf::owned_to_etf(value).unwrap(), payload);
                            sent = true;
                        }
                        RunResult::Exited(pid, _, value) if pid == receiver => {
                            assert_eq!(
                                dreamvm_etf::owned_to_etf(value).unwrap(),
                                Term::Tuple(vec![
                                    payload.clone(),
                                    Term::Atom(erly_symbols::Atom::known("after_original")),
                                ])
                            );
                            received = true;
                        }
                        RunResult::Exception(pid, failure) => panic!("{pid:?}: {failure:?}"),
                        _ => {}
                    }
                }
                if sent {
                    assert!(schedulers[1].test_deliver_owned_message(
                        &receiver,
                        dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known(
                            "after_original"
                        )),
                    ));
                    break;
                }
            }
            assert!(sent);
            for _ in 0..1000 {
                if received {
                    break;
                }
                match schedulers[1].run_one() {
                    RunResult::Exited(pid, _, value) if pid == receiver => {
                        assert_eq!(
                            dreamvm_etf::owned_to_etf(value).unwrap(),
                            Term::Tuple(vec![
                                payload.clone(),
                                Term::Atom(erly_symbols::Atom::known("after_original")),
                            ])
                        );
                        received = true;
                    }
                    RunResult::Exception(pid, failure) => panic!("{pid:?}: {failure:?}"),
                    _ => {}
                }
            }
            assert!(
                received,
                "the original payload precedes the sentinel with no duplicate"
            );
            let counts = effect_counters::take();
            assert_eq!(counts.fitting_sends_published, 0, "{counts:?}");
            assert_eq!(counts.stops_of("SelectedSendRequested"), 1, "{counts:?}");
        })
        .unwrap()
        .join()
        .unwrap();
}
