use super::*;

use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
use erly_etf::Term;
use erly_symbols::Atom;

fn run_boot_driver(scheduler: &mut Scheduler, pid: dreamvm_term::Pid, max_slots: usize) -> Term {
    for _ in 0..max_slots {
        match scheduler.run_one() {
            RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                return dreamvm_etf::owned_to_etf(value).expect("normal fixture result");
            }
            RunResult::Exception(owner, error) if owner == pid => {
                let dreamvm_interp::InterpError::OwnedUncaughtException(exception) = error else {
                    panic!("borrowed-loop fixture raised: {error:?}");
                };
                let (class, flags, reason, stacktrace) = exception.into_parts();
                let reason = dreamvm_etf::owned_to_etf(reason).expect("owned exception reason");
                let stacktrace =
                    dreamvm_etf::owned_to_etf(stacktrace).expect("owned exception stacktrace");
                let observation = borrowed_loop_observation_snapshot();
                panic!(
                    "borrowed-loop fixture raised: class={class:?} flags={flags:?} reason={reason:?} stacktrace={stacktrace:?} observation={observation:?}"
                );
            }
            RunResult::Exited(owner, reason, value) if owner == pid => {
                panic!(
                    "borrowed-loop fixture exited abnormally: {reason:?}, {:?}",
                    dreamvm_etf::owned_to_etf(value)
                );
            }
            RunResult::NodeTerminated(reason) => {
                panic!("node terminated during borrowed-loop fixture: {reason:?}");
            }
            _ => {}
        }
    }
    panic!("borrowed-loop fixture exceeded the scheduler-slot bound");
}

fn activate_pinned_subsys_dependencies(scheduler: &mut Scheduler) {
    for name in ["otp/erlang", "otp/erts_internal", "otp/lists"] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .unwrap_or_else(|error| panic!("parse pinned {name}: {error:?}"));
        let module = dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
            .unwrap_or_else(|error| panic!("lower pinned {name}: {error:?}"));
        scheduler
            .activate_portable_module(Arc::new(module))
            .unwrap_or_else(|error| panic!("activate pinned {name}: {error:?}"));
    }
}

#[test]
fn real_boot_driver_preserves_append_and_cold_counter_loop_effects() {
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let plan = production_plan(&bifs);

    // The short append case deliberately prebuilds its exact loop head. The
    // second case below is independent and must nominate from a cold run.
    let append_module = lowered_fixture_module("callext_bif_loop", &bifs);
    let append_head = append_module
        .functions
        .iter()
        .find(|head| {
            head.arity == 2
                && append_module
                    .atom_image
                    .get(head.name)
                    .is_some_and(|name| name.as_str() == "run")
        })
        .expect("real append loop head");
    let append_ip = *append_module
        .label_offsets
        .get(&append_head.entry)
        .expect("append loop entry");
    let (append_construction, append_provider) =
        execution_word_invocation::build_selected((*plan).clone());
    let append_service = append_provider.upgrade().expect("append service owner");
    let append_waiter = pending(append_service.request_borrowed_loop_head(
        &append_module,
        append_ip,
        append_head.arity,
        &bifs,
        declaration(plan.limits()),
    ));
    assert_eq!(await_terminal(&append_waiter), NativeTextTerminal::Owned);
    drop(append_waiter);

    let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
        std::iter::empty::<(String, String)>(),
    ));
    let mut append_scheduler = Scheduler::with_environment_and_native_code_service(
        dreamvm_atom_table::AtomTable::default(),
        bifs,
        environment,
        append_construction,
    )
    .expect("append scheduler construction");
    let append_activated = append_scheduler
        .activate_portable_module(append_module)
        .expect("append fixture publication");
    let call_run = append_scheduler
        .atom_table()
        .intern("call_run")
        .expect("append wrapper atom");
    let accumulator = Term::List {
        elements: vec![Term::Atom(Atom::known("seed"))],
        tail: Box::new(Term::Nil),
    };
    let append_entry = append_scheduler
        .prepare_selected_direct_entry(call_run, &[Term::Integer(3), accumulator.clone()])
        .expect("real append wrapper entry");
    let append_pid = append_scheduler
        .try_spawn_activated_boot_driver(append_activated, append_entry)
        .expect("append boot-driver entry");
    borrowed_loop_observation_reset();
    assert_eq!(
        run_boot_driver(&mut append_scheduler, append_pid, 10_000),
        accumulator,
        "the compound accumulator survives each original ++/2 CallExt"
    );
    let append_observation = borrowed_loop_observation_snapshot();
    assert_eq!(
        append_observation.generated_entries, 1,
        "{append_observation:?}"
    );
    assert_eq!(
        append_observation.call_ext_completions, 3,
        "{append_observation:?}"
    );
    drop(append_scheduler);
    append_service.close();
    await_closed(&append_service);

    let mut counter_bifs = BifTable::new();
    counter_bifs.extend_process_bif_resolver();
    let counter_plan = production_plan(&counter_bifs);
    let counters_module = lowered_fixture_module("subsys_counters", &counter_bifs);
    let (counter_construction, counter_provider) =
        execution_word_invocation::build_selected((*counter_plan).clone());
    let counter_service = counter_provider.upgrade().expect("counter service owner");
    let counter_environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
        std::iter::empty::<(String, String)>(),
    ));
    let mut counter_scheduler = Scheduler::with_environment_and_native_code_service(
        dreamvm_atom_table::AtomTable::default(),
        counter_bifs,
        counter_environment,
        counter_construction,
    )
    .expect("counter scheduler construction");
    activate_pinned_subsys_dependencies(&mut counter_scheduler);
    let counter_activated = counter_scheduler
        .activate_portable_module(counters_module)
        .expect("counter fixture publication");
    let run = counter_scheduler
        .atom_table()
        .intern("run")
        .expect("counter runner atom");
    const WORKERS: i32 = 1;
    const PER_WORKER: i32 = 20_000;
    let counter_entry = counter_scheduler
        .prepare_selected_direct_entry(run, &[Term::Integer(WORKERS), Term::Integer(PER_WORKER)])
        .expect("real subsys_counters runner entry");
    let counter_pid = counter_scheduler
        .try_spawn_activated_boot_driver(counter_activated, counter_entry)
        .expect("counter boot-driver entry");
    borrowed_loop_observation_reset();
    assert_eq!(
        run_boot_driver(&mut counter_scheduler, counter_pid, 1_000_000),
        Term::Tuple(vec![
            Term::SmallInteger(WORKERS as u8),
            Term::Integer(PER_WORKER),
            Term::Integer(WORKERS * PER_WORKER),
        ]),
        "the pinned counters:add/3 loop returns its exact total"
    );
    let counter_observation = borrowed_loop_observation_snapshot();
    assert!(
        counter_observation.generated_entries > 0,
        "cold run entered generated borrowed-loop code: {counter_observation:?}"
    );
    assert!(
        counter_observation.call_ext_completions > 0,
        "cold generated code completed canonical CallExt effects: {counter_observation:?}"
    );
    assert!(
        counter_observation.budget_exits > 0,
        "long generated counter loop yielded at its source budget: {counter_observation:?}"
    );
    assert_eq!(
        counter_observation.call_ext_retirements, counter_observation.budget_exits,
        "every budget exit retired the current generated suffix once"
    );
    drop(counter_scheduler);
    counter_service.close();
    await_closed(&counter_service);
}

#[test]
fn real_boot_driver_preserves_carried_arguments_across_call_ext() {
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let plan = production_plan(&bifs);
    let module = lowered_fixture_module("borrowed_loop_swap", &bifs);
    let head = module
        .functions
        .iter()
        .find(|head| {
            head.arity == 3
                && module
                    .atom_image
                    .get(head.name)
                    .is_some_and(|name| name.as_str() == "run")
        })
        .expect("real carried-argument borrowed-loop head");
    let ip = *module
        .label_offsets
        .get(&head.entry)
        .expect("carried loop entry");
    let (construction, provider) = execution_word_invocation::build_selected((*plan).clone());
    let service = provider.upgrade().expect("carried loop service owner");
    let waiter = pending(service.request_borrowed_loop_head(
        &module,
        ip,
        head.arity,
        &bifs,
        declaration(plan.limits()),
    ));
    assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
    drop(waiter);

    let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
        std::iter::empty::<(String, String)>(),
    ));
    let mut scheduler = Scheduler::with_environment_and_native_code_service(
        dreamvm_atom_table::AtomTable::default(),
        bifs,
        environment,
        construction,
    )
    .expect("carried loop scheduler construction");
    let activated = scheduler
        .activate_portable_module(module)
        .expect("carried loop fixture publication");
    let call_run = scheduler
        .atom_table()
        .intern("call_run")
        .expect("carried loop wrapper atom");
    let left = Term::List {
        elements: vec![Term::Atom(Atom::known("left"))],
        tail: Box::new(Term::Nil),
    };
    let right = Term::List {
        elements: vec![Term::Atom(Atom::known("right"))],
        tail: Box::new(Term::Nil),
    };
    for (iterations, expected, expected_effects) in
        [(2_i32, left.clone(), 2_u64), (3_i32, right.clone(), 3_u64)]
    {
        let entry = scheduler
            .prepare_selected_direct_entry(
                call_run.clone(),
                &[left.clone(), right.clone(), Term::Integer(iterations)],
            )
            .expect("real carried-loop entry");
        let pid = scheduler
            .try_spawn_activated_boot_driver(activated.clone(), entry)
            .expect("carried loop boot-driver entry");
        borrowed_loop_observation_reset();
        assert_eq!(
            run_boot_driver(&mut scheduler, pid, 10_000),
            expected,
            "{iterations} carried-argument transfers preserve the correct result"
        );
        let observation = borrowed_loop_observation_snapshot();
        assert_eq!(
            observation.generated_entries, 1,
            "all effects run within one generated invocation: {observation:?}"
        );
        assert_eq!(
            observation.call_ext_completions, expected_effects,
            "the CallExt result feeds the next carried argument: {observation:?}"
        );
    }
    drop(scheduler);
    service.close();
    await_closed(&service);
}
