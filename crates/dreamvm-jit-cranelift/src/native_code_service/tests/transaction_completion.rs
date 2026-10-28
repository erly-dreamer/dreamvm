//! Real scheduler completion and fresh transaction entry controls.

use super::*;
use dreamvm_sched::{
    RunResult, SchedulerExitReason, SelectedNativeServiceBackendFactory,
    SelectedNativeServiceConstruction, SelectedNativeServiceFactory,
};
use erly_etf::Term;

struct TransactionFactory;
impl SelectedNativeServiceBackendFactory for TransactionFactory {
    fn build(&self, plan: VmNativeTextPlan) -> SelectedNativeServiceConstruction {
        execution_word_invocation::build_selected(plan).0
    }
}

#[test]
fn parked_server_reenters_at_original_receive_successor() {
    use crate::execution_word_lowering::term_invocation::transaction_observation;
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let mut paths = otp.ebin_dirs().expect("pinned OTP ebin");
    let fixture = dreamvm_test_fixtures::fixture_path("ring");
    paths.insert(0, fixture.parent().expect("fixture directory").to_owned());
    let bifs = dreamvm::build_bif_table();
    let path = paths
        .iter()
        .map(|path| path.join("gen_server.beam"))
        .find(|path| path.is_file())
        .expect("pinned gen_server");
    let bytes = std::fs::read(path).expect("pinned gen_server bytes");
    let beam = parse_beam(&bytes).expect("gen_server parses");
    let server = lower(&beam, &bifs).expect("gen_server lowers");
    let mut receive_entries = Vec::new();
    for function in &server.functions {
        if !matches!(function.arity, 4 | 5)
            || server
                .atom(function.name)
                .is_none_or(|name| name.as_str() != "loop")
        {
            continue;
        }
        let plan = dreamvm_native_statepoint::prepare_transaction_plan(&server, function)
            .expect("server loop source plan");
        for site in plan.sites() {
            if matches!(
                &server.instructions[site.source.offset.index()],
                dreamvm_ir::Instruction::LoopRec { .. }
            ) {
                let successor = dreamvm_ir::InstructionSource {
                    function: site.source.function,
                    offset: dreamvm_ir::InstructionOffset::new(site.source.offset.index() + 1),
                };
                if let Some(ordinal) = plan.source_entry(successor) {
                    receive_entries.push((*plan.fingerprint(), ordinal));
                }
            }
        }
    }
    assert!(
        !receive_entries.is_empty(),
        "a real server receive successor is source qualified"
    );
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("runtime");
    let _entered = runtime.enter();
    let identity = RuntimeIdentity {
        otp_release: dreamvm_interp::pinned_otp_version().to_owned(),
        runtime_profile: "minimal".to_owned(),
        runtime_archives: BTreeMap::new(),
        features: BTreeSet::new(),
        capabilities: BTreeSet::new(),
        helper_abi: dreamvm_native_code::helper_abi_fingerprint(),
        bif_abi: Fingerprint::new(*bifs.abi_fingerprint().expect("BIF ABI").as_bytes()),
    };
    let mut vm = dreamvm::Vm::new();
    vm.configure_code_path(dreamvm_code_server::CodePath::from_dirs(paths));
    let input = VmNativeTextPlanExpectation::new(identity, BTreeSet::new()).bind_runtime(
        dreamvm_interp::pinned_otp_version(),
        "minimal",
        BTreeMap::new(),
    );
    vm.configure_native_code_service(input, SelectedNativeServiceFactory::new(TransactionFactory));
    let mut scheduler = vm.build_persistent_scheduler().expect("real scheduler");
    let driver = scheduler
        .activate_portable_module(lowered_fixture_module("ping_pong_bench", &bifs))
        .expect("original request driver");
    let run = scheduler.atom_table().intern("run").expect("run atom");
    let entry = scheduler
        .prepare_selected_direct_entry(run, &[Term::Integer(1024)])
        .expect("request entry");
    let driver_pid = scheduler
        .try_spawn_activated_boot_driver(driver, entry)
        .expect("original request actor");
    transaction_observation::clear();
    let mut parked = Vec::new();
    let mut confirmed_wake = false;
    for _ in 0..1_000_000 {
        let before = transaction_observation::completed_entries();
        let result = scheduler.run_one();
        let after = transaction_observation::completed_entries();
        let server_entry = receive_entries.iter().any(|key| {
            after.get(key).copied().unwrap_or_default()
                > before.get(key).copied().unwrap_or_default()
        });
        match result {
            RunResult::Waiting(pid) => {
                if server_entry && parked.contains(&pid) {
                    confirmed_wake = true;
                }
                parked.push(pid);
            }
            RunResult::Yielded(pid) if server_entry && parked.contains(&pid) => {
                confirmed_wake = true;
            }
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == driver_pid => {
                let value = dreamvm_etf::owned_to_etf(value).expect("request result");
                assert!(matches!(value, Term::Integer(1024)));
                assert!(
                    confirmed_wake,
                    "a previously parked server entered its exact receive successor"
                );
                return;
            }
            RunResult::Exception(pid, error) => panic!("{pid:?}: {error:?}"),
            RunResult::Drained => std::thread::yield_now(),
            _ => {}
        }
    }
    panic!("original request workload did not finish");
}

#[test]
#[allow(
    clippy::result_large_err,
    reason = "the real scheduler error retains its original owner"
)]
fn selected_send_completion_reenters_its_original_successor_once() {
    use crate::execution_word_lowering::term_invocation::transaction_observation;
    use dreamvm_sched::Scheduler;

    let bifs = dreamvm::build_bif_table();
    let plan = production_plan(&bifs);
    let module = lowered_fixture_module("soak_mailbox", &bifs);
    let function = module
        .functions
        .iter()
        .find(|function| {
            function.arity == 3
                && module
                    .atom(function.name)
                    .is_some_and(|name| name.as_str() == "producer")
        })
        .expect("real producer function");
    let source_plan = dreamvm_native_statepoint::prepare_transaction_plan(&module, function)
        .expect("producer source plan");
    let send = source_plan
        .sites()
        .iter()
        .find(|site| {
            matches!(
                &module.instructions[site.source.offset.index()],
                dreamvm_ir::Instruction::Send
            )
        })
        .expect("real producer send")
        .source;
    let successor = dreamvm_ir::InstructionSource {
        function: send.function,
        offset: dreamvm_ir::InstructionOffset::new(send.offset.index() + 1),
    };
    let ordinal = source_plan
        .source_entry(successor)
        .expect("send successor source qualification");
    let key = (*source_plan.fingerprint(), ordinal);
    let head = source_plan.sites()[source_plan.entry() as usize]
        .source
        .offset
        .index();
    let (construction, provider) = execution_word_invocation::build_selected((*plan).clone());
    let service = provider.upgrade().expect("original native service");
    let waiter = pending(service.request_transaction_head(
        &module,
        head,
        3,
        &bifs,
        declaration(plan.limits()),
    ));
    assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
    drop(waiter);
    drop(service);
    let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
        std::iter::empty::<(String, String)>(),
    ));
    let mut scheduler = Scheduler::with_environment_and_native_code_service(
        dreamvm_atom_table::AtomTable::default(),
        bifs,
        environment,
        construction,
    )
    .expect("real scheduler");
    let target = scheduler.test_admit_resident(Default::default());
    let owner = scheduler
        .activate_portable_module(module)
        .expect("producer publication");
    let producer = scheduler
        .atom_table()
        .intern("producer")
        .expect("producer atom");
    let entry = scheduler
        .prepare_selected_direct_entry(
            producer,
            &[
                Term::Integer(7),
                Term::Integer(1),
                Term::Pid(target.to_erly()),
            ],
        )
        .expect("real producer entry");
    let pid = scheduler
        .try_spawn_activated_boot_driver(owner, entry)
        .expect("real producer actor");
    transaction_observation::clear();
    let (result, forced) =
        dreamvm_interp::with_forced_selected_send_request(send, || scheduler.run_entry(&pid));
    assert!(
        forced,
        "the actual selected send reached its original scheduler request"
    );
    let value = dreamvm_etf::owned_to_etf(result.expect("producer returns")).expect("result");
    assert_eq!(value, Term::Atom(erly_symbols::Atom::known("ok")));
    assert_eq!(
        transaction_observation::completed_entries().get(&key),
        Some(&1),
        "the exact committed send successor enters once"
    );
    let message = scheduler
        .test_take_mailbox_message(&target)
        .expect("mailbox read")
        .expect("one original receiver message");
    let message = dreamvm_etf::owned_to_etf(message).expect("message decode");
    let Term::Tuple(ref fields) = message else {
        panic!("original work tuple expected")
    };
    assert_eq!(fields.len(), 3);
    assert_eq!(fields[0], Term::Atom(erly_symbols::Atom::known("work")));
    assert!(matches!(
        fields[1],
        Term::SmallInteger(7) | Term::Integer(7)
    ));
    assert!(matches!(
        fields[2],
        Term::SmallInteger(1) | Term::Integer(1)
    ));
    assert!(
        scheduler
            .test_take_mailbox_message(&target)
            .expect("mailbox read")
            .is_none(),
        "the committed message is not replayed"
    );
}

#[test]
fn explicit_moving_gc_preserves_transaction_roots() {
    use dreamvm_sched::Scheduler;

    let bifs = dreamvm::build_bif_table();
    let plan = production_plan(&bifs);
    let module = lowered_fixture_module("observed_gc", &bifs);
    let function = module
        .functions
        .iter()
        .find(|function| {
            function.arity == 1
                && module
                    .atom(function.name)
                    .is_some_and(|name| name.as_str() == "run")
        })
        .expect("real GC function");
    let source_plan = dreamvm_native_statepoint::prepare_transaction_plan(&module, function)
        .expect("GC source plan");
    let head = source_plan.sites()[source_plan.entry() as usize]
        .source
        .offset
        .index();
    let (construction, provider) = execution_word_invocation::build_selected((*plan).clone());
    let service = provider.upgrade().expect("original native service");
    let waiter = pending(service.request_transaction_head(
        &module,
        head,
        1,
        &bifs,
        declaration(plan.limits()),
    ));
    assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
    drop(waiter);
    drop(service);
    let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
        std::iter::empty::<(String, String)>(),
    ));
    let mut scheduler = Scheduler::with_environment_and_native_code_service(
        dreamvm_atom_table::AtomTable::default(),
        bifs,
        environment,
        construction,
    )
    .expect("real scheduler");
    scheduler
        .activate_portable_module(lowered_fixture_module(
            "otp/erlang",
            &dreamvm::build_bif_table(),
        ))
        .expect("real erlang wrapper publication");
    let owner = scheduler
        .activate_portable_module(module)
        .expect("GC fixture publication");
    let run = scheduler.atom_table().intern("run").expect("run atom");
    let input = Term::Tuple(vec![
        Term::Atom(erly_symbols::Atom::known("alpha")),
        Term::Atom(erly_symbols::Atom::known("beta")),
    ]);
    let entry = scheduler
        .prepare_selected_direct_entry(run, std::slice::from_ref(&input))
        .expect("rooted input");
    let pid = scheduler
        .try_spawn_activated_boot_driver(owner, entry)
        .expect("real GC actor");
    let before = scheduler.vm_registries().gc_accounting.totals().0;
    dreamvm_gc::reset_gc_observation();
    let mut seen_collection = false;
    for _ in 0..10000 {
        let result = scheduler.run_one();
        seen_collection |= scheduler.vm_registries().gc_accounting.totals().0 > before;
        match result {
            RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                let result = dreamvm_etf::owned_to_etf(value).expect("GC fixture result");
                assert_eq!(
                    result,
                    Term::Tuple(vec![
                        input.clone(),
                        Term::Tuple(vec![
                            Term::Atom(erly_symbols::Atom::known("retained")),
                            input,
                        ])
                    ])
                );
                assert!(seen_collection, "explicit collection completed");
                let observation = dreamvm_gc::take_gc_observation();
                assert!(
                    observation.major_full_sweep_passes > 0,
                    "the real major collector ran"
                );
                return;
            }
            RunResult::Exception(owner, error) if owner == pid => {
                panic!("GC actor failed: {error:?}")
            }
            RunResult::Drained => std::thread::yield_now(),
            _ => {}
        }
    }
    panic!("real GC actor did not finish");
}

#[test]
fn queued_self_gc_reenters_original_source() {
    use crate::execution_word_lowering::term_invocation::transaction_observation;
    use dreamvm_sched::Scheduler;

    let bifs = dreamvm::build_bif_table();
    let plan = production_plan(&bifs);
    let module = lowered_fixture_module("selected_self_gc_settlement", &bifs);
    let function = module
        .functions
        .iter()
        .find(|function| {
            function.arity == 0
                && module
                    .atom(function.name)
                    .is_some_and(|name| name.as_str() == "run")
        })
        .expect("real GC function");
    let source_plan = dreamvm_native_statepoint::prepare_transaction_plan(&module, function)
        .expect("GC source plan");
    let call = source_plan.sites().iter().find(|site| {
        matches!(&module.instructions[site.source.offset.index()], dreamvm_ir::Instruction::CallExt { dest, .. }
            if module.atom(dest.module).is_some_and(|atom| atom.as_str() == "erts_internal")
                && module.atom(dest.function).is_some_and(|atom| atom.as_str() == "garbage_collect"))
    }).expect("real explicit GC call").source;
    let successor = dreamvm_ir::InstructionSource {
        function: call.function,
        offset: dreamvm_ir::InstructionOffset::new(call.offset.index() + 1),
    };
    let ordinal = source_plan
        .source_entry(successor)
        .expect("GC successor source qualification");
    let key = (*source_plan.fingerprint(), ordinal);
    let head = source_plan.sites()[source_plan.entry() as usize]
        .source
        .offset
        .index();
    let (construction, provider) = execution_word_invocation::build_selected((*plan).clone());
    let service = provider.upgrade().expect("original native service");
    let waiter = pending(service.request_transaction_head(
        &module,
        head,
        0,
        &bifs,
        declaration(plan.limits()),
    ));
    assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
    drop(waiter);
    drop(service);
    let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
        std::iter::empty::<(String, String)>(),
    ));
    let mut scheduler = Scheduler::with_environment_and_native_code_service(
        dreamvm_atom_table::AtomTable::default(),
        bifs,
        environment,
        construction,
    )
    .expect("real scheduler");
    let owner = scheduler
        .activate_portable_module(module)
        .expect("GC fixture publication");
    let run = scheduler.atom_table().intern("run").expect("run atom");
    let entry = scheduler
        .prepare_selected_direct_entry(run, &[])
        .expect("real GC entry");
    let pid = scheduler
        .try_spawn_activated_boot_driver(owner, entry)
        .expect("real GC actor");
    let before = scheduler.vm_registries().gc_accounting.totals().0;
    dreamvm_gc::reset_gc_observation();
    transaction_observation::clear();
    let first = scheduler.run_one();
    assert!(
        matches!(&first, RunResult::Yielded(owner) if owner == &pid),
        "non-tail self-GC ends its original scheduler slot: {first:?}"
    );
    assert_eq!(
        scheduler.vm_registries().gc_accounting.totals().0,
        before + 1,
        "major collection commits before the original continuation"
    );
    let mut seen_collection = true;
    let mut seen_entry_after_collection = false;
    for _ in 0..10000 {
        let result = scheduler.run_one();
        seen_collection |= scheduler.vm_registries().gc_accounting.totals().0 > before;
        if seen_collection
            && transaction_observation::scheduled_entries()
                .get(&key)
                .copied()
                .unwrap_or(0)
                > 0
        {
            seen_entry_after_collection = true;
        }
        match result {
            RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                let result = dreamvm_etf::owned_to_etf(value).expect("GC fixture result");
                assert_eq!(
                    result,
                    Term::Tuple(vec![
                        Term::Tuple(vec![
                            Term::Atom(erly_symbols::Atom::known("badarg")),
                            Term::Atom(erly_symbols::Atom::known("badarg")),
                            Term::List {
                                elements: vec![Term::SmallInteger(11), Term::SmallInteger(13)],
                                tail: Box::new(Term::Nil)
                            },
                        ]),
                        Term::Atom(erly_symbols::Atom::known("true")),
                    ])
                );
                assert!(seen_collection, "explicit collection completed");
                let observation = dreamvm_gc::take_gc_observation();
                assert!(
                    observation.major_full_sweep_passes > 0,
                    "the real major collector ran"
                );
                assert!(
                    seen_entry_after_collection,
                    "the queued GC service entered its exact original successor: \
                     expected {key:?}, scheduled {:?}, completed {:?}",
                    transaction_observation::scheduled_entries(),
                    transaction_observation::completed_entries(),
                );
                return;
            }
            RunResult::Exception(owner, error) if owner == pid => {
                panic!("GC actor failed: {error:?}")
            }
            RunResult::Drained => std::thread::yield_now(),
            _ => {}
        }
    }
    panic!("real GC actor did not finish");
}
