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
    run_fitting_send_burst(1);
}

#[test]
fn fitting_send_burst_uses_quiet_local_routes_with_sibling_schedulers() {
    run_fitting_send_burst(4);
}

fn run_fitting_send_burst(scheduler_count: usize) {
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
            // Keep both real BEAM processes on home zero while sibling homes
            // enable the shared PID directory and its Routed::Local routes.
            let mut schedulers =
                SchedulerSet::build_with_home_of(primary, scheduler_count, Arc::new(|_| 0))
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
            let entry = scheduler
                .prepare_selected_direct_entry(function, &[Term::Integer(1), Term::Integer(128)])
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
            for _ in 0..500_000 {
                match scheduler.run_one() {
                    RunResult::Exited(exited, _, value) if exited == pid => {
                        assert_eq!(
                            dreamvm_etf::owned_to_etf(value).unwrap(),
                            Term::Tuple(vec![
                                Term::Atom(erly_symbols::Atom::known("ok")),
                                Term::SmallInteger(128),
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
            assert!(finished, "the receiver finishes its FIFO and count checks");
            let counts = effect_counters::take();
            assert_eq!(
                counts.fitting_sends_published, 129,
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
