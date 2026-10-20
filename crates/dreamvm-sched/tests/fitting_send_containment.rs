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
    std::thread::Builder::new()
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let _entered = runtime.enter();
            let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
            let mut bifs = BifTable::new();
            bifs.extend_process_bif_resolver();
            let primary = Scheduler::new(AtomTable::default(), bifs).unwrap();
            let mut schedulers = SchedulerSet::build(primary, 1).into_schedulers();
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
            let function = scheduler.atom_table().intern("run").unwrap();
            let entry = scheduler
                .prepare_selected_direct_entry(function, &[Term::Integer(1), Term::Integer(128)])
                .unwrap();
            drop(effect_counters::take());
            let pid =
                scheduler.spawn_activated_module(module.unwrap(), entry, SpawnOpts::default());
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
