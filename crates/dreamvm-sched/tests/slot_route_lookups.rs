//! A slot round trip resolves a process's PID route a bounded number of times.
//!
//! Every lease cycle re-proves that the resident still owns its directory row.
//! The proof is an invariant while this scheduler holds the body, so it needs
//! the directory only at acquisition and at restore. The law counts route
//! resolutions per `erlang:yield/0` round trip, the cheapest complete slot exit
//! and re-entry, as the difference between a short and a long run of the same
//! loop so that spawn and exit costs cancel.
#![cfg(feature = "test-observability")]

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler, SchedulerSet};
use erly_etf::Term;
use std::sync::Arc;

/// Route resolutions allowed for one yield round trip.
const MAX_RESOLUTIONS_PER_YIELD: u64 = 2;

#[test]
fn a_yield_round_trip_resolves_the_pid_route_a_bounded_number_of_times() {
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
            // PID routes exist only when more than one scheduler shares the
            // directory, which is the default daemon shape.
            let primary = Scheduler::new(AtomTable::default(), bifs).unwrap();
            let mut schedulers = SchedulerSet::build(primary, 2).into_schedulers();
            let scheduler = &mut schedulers[0];
            let mut module = None;
            for name in ["otp/erlang", "slot_route_lookups"] {
                let parsed =
                    dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
                let lowered =
                    dreamvm_ir::lower(&parsed, scheduler.arc_environment().bifs.bif_table.as_ref())
                        .unwrap();
                let activated = scheduler
                    .activate_portable_module(Arc::new(lowered))
                    .unwrap();
                if name == "slot_route_lookups" {
                    module = Some(activated);
                }
            }
            let module = module.unwrap();
            let resolutions_for = |scheduler: &mut Scheduler, n: i32| -> u64 {
                let function = scheduler.atom_table().intern("yield_loop").unwrap();
                let entry = scheduler
                    .prepare_selected_direct_entry(function, &[Term::Integer(n)])
                    .unwrap();
                let before = scheduler.test_route_resolutions();
                let pid = scheduler.spawn_activated_module(
                    Arc::clone(&module),
                    entry,
                    SpawnOpts::default(),
                );
                for _ in 0..(10 * n as usize + 1_000) {
                    match scheduler.run_one() {
                        RunResult::Exited(exited, _, _) if exited == pid => {
                            return scheduler.test_route_resolutions() - before;
                        }
                        RunResult::Exception(exited, error) if exited == pid => {
                            panic!("raised {error:?}")
                        }
                        _ => {}
                    }
                }
                panic!("yield loop did not finish");
            };
            let short = resolutions_for(scheduler, 100);
            let long = resolutions_for(scheduler, 1_100);
            let per_yield = (long - short) as f64 / 1_000.0;
            assert!(
                per_yield <= MAX_RESOLUTIONS_PER_YIELD as f64,
                "{per_yield} route resolutions per yield round trip \
                 (short run {short}, long run {long})"
            );
        })
        .unwrap()
        .join()
        .unwrap();
}
