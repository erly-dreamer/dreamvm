#![cfg(feature = "beam")]

//! Verified root-composition observation after ordinary collection commits.

#![cfg(feature = "test-observability")]

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
use erly_etf::Term;

#[test]
fn explicit_running_process_gc_records_verified_root_composition() {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut scheduler =
        Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
    let mut entry_owner = None;
    for name in ["otp/erlang", "observed_gc"] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse real GC fixture or wrapper");
        let module = dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
            .expect("lower real GC fixture or wrapper");
        let owner = scheduler
            .activate_portable_module(std::sync::Arc::new(module))
            .expect("activate real GC fixture or wrapper");
        if name == "observed_gc" {
            entry_owner = Some(owner);
        }
    }
    let input = Term::List {
        elements: vec![Term::SmallInteger(42)],
        tail: Box::new(Term::Nil),
    };
    let function = scheduler.atom_table().intern("run").expect("entry atom");
    let entry = scheduler
        .prepare_selected_direct_entry(function, std::slice::from_ref(&input))
        .expect("admit exact list argument");
    let pid = scheduler.spawn_activated_module(
        entry_owner.expect("activated fixture"),
        entry,
        SpawnOpts::default(),
    );
    let mut completed = false;
    for _ in 0..20 {
        match scheduler.run_one() {
            RunResult::Exited(exited, SchedulerExitReason::Normal, value) if exited == pid => {
                let result = dreamvm_etf::owned_to_etf(value).expect("project retained roots");
                assert_eq!(
                    result,
                    Term::Tuple(vec![
                        input.clone(),
                        Term::Tuple(vec![
                            Term::Atom(erly_symbols::Atom::known("retained")),
                            input
                        ]),
                    ]),
                );
                completed = true;
                break;
            }
            RunResult::Exited(exited, reason, _) if exited == pid => {
                panic!("GC fixture exited: {reason:?}")
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("GC fixture raised: {error:?}")
            }
            _ => {}
        }
    }
    assert!(
        completed,
        "GC fixture must complete within the original slot bound"
    );
    let roots = scheduler.take_running_process_gc_root_observation();
    assert_eq!(roots.running_process_collections(), 1);
    assert!(
        roots.y_stack_root_slots() > 0,
        "compiled fixture retains its values across the GC call"
    );
    assert!(roots.other_root_slots() > 0);
    assert_eq!(roots.category_seal_enumerations(), 1);
    assert_eq!(
        roots.category_seal_slots(),
        roots.running_process_root_slots()
    );
    assert!(roots.retained_zero_categories() > 0);
    assert_eq!(roots.inbox_front_slots(), 0);
    assert_eq!(roots.inbox_back_slots(), 0);
    assert!(roots.max_x_register_extent() >= roots.x_register_root_slots());
    assert!(roots.max_y_stack_extent() >= roots.y_stack_root_slots());
    assert_eq!(
        scheduler.running_process_gc_root_observation(),
        Default::default(),
        "taking the stopped snapshot resets counters"
    );
}
