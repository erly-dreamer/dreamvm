//! Real observer changes while a transaction frontier is borrowed.

use super::*;
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
use erly_etf::Term;

fn interpreted_producer_reductions() -> u64 {
    let bifs = dreamvm::build_bif_table();
    let module = lowered_fixture_module("soak_mailbox", &bifs);
    let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
        std::iter::empty::<(String, String)>(),
    ));
    let mut scheduler =
        Scheduler::with_environment(dreamvm_atom_table::AtomTable::default(), bifs, environment)
            .expect("independent interpreter scheduler");
    let receiver = scheduler.test_admit_resident(Default::default());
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
                Term::Integer(2),
                Term::Pid(receiver.to_erly()),
            ],
        )
        .expect("interpreter producer entry");
    let pid = scheduler
        .try_spawn_activated_boot_driver(owner, entry)
        .expect("interpreter actor");
    for _ in 0..10000 {
        match scheduler.run_one() {
            RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                assert_eq!(
                    dreamvm_etf::owned_to_etf(value).expect("interpreter result"),
                    Term::Atom(erly_symbols::Atom::known("ok"))
                );
                return scheduler.vm_registries().runtime_metrics.reductions_total();
            }
            RunResult::Exception(owner, error) if owner == pid => {
                panic!("interpreter failed: {error:?}")
            }
            RunResult::Drained => std::thread::yield_now(),
            _ => {}
        }
    }
    panic!("independent interpreter producer did not finish");
}

#[derive(Clone, Copy)]
enum ObserverChange {
    Trace,
    Reload,
}

fn observer_change_interrupts_real_send_without_replay(change: ObserverChange) {
    use crate::execution_word_lowering::term_invocation::transaction_observation;
    let interpreter_reductions = interpreted_producer_reductions();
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
    let ordinal = source_plan.ordinal(send).expect("original send ordinal");
    let fingerprint = *source_plan.fingerprint();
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
    let receiver = scheduler.test_admit_resident(Default::default());
    let reload_module = Arc::clone(&module);
    let sibling = match change {
        ObserverChange::Reload => Some(scheduler.new_sibling(dreamvm_sched::SchedulerId(2))),
        ObserverChange::Trace => None,
    };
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
                Term::Integer(2),
                Term::Pid(receiver.to_erly()),
            ],
        )
        .expect("real producer entry");
    let pid = scheduler
        .try_spawn_activated_boot_driver(owner, entry)
        .expect("real producer actor");
    let environment = scheduler.arc_environment();
    let vm = Arc::clone(&environment.vm_registries);
    let trace_before = dreamvm_bif_erlang::trace::selected_trace_pattern_generation(&vm);
    let epoch_before = environment.code_load_epoch.load();
    let (arrived_tx, arrived_rx) = std::sync::mpsc::sync_channel(1);
    let (updated_tx, updated_rx) = std::sync::mpsc::sync_channel(1);
    transaction_observation::clear();
    transaction_observation::pause_on_frontier(fingerprint, ordinal, arrived_tx, updated_rx);
    let updater_vm = Arc::clone(&vm);
    let observer_pid = pid.clone();
    let updater = std::thread::spawn(move || {
        let update = arrived_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|error| format!("transaction send frontier was not reached: {error}"))
            .and_then(|()| match change {
                ObserverChange::Trace => change_forwarding_observer(
                    &updater_vm,
                    &observer_pid,
                    ForwardingObserverChange::SelectedCallCount,
                )
                .map(|_| ()),
                ObserverChange::Reload => sibling
                    .expect("reload sibling")
                    .activate_portable_module(reload_module)
                    .map(|_| ())
                    .map_err(|error| format!("real reload failed: {error:?}")),
            });
        let reply = update
            .as_ref()
            .map(|_| ())
            .map_err(std::string::ToString::to_string);
        let _ = updated_tx.send(reply);
        update
    });
    let execution = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        for _ in 0..10000 {
            match scheduler.run_one() {
                RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                    return dreamvm_etf::owned_to_etf(value).expect("producer result");
                }
                RunResult::Exception(owner, error) if owner == pid => {
                    panic!("producer failed: {error:?}")
                }
                RunResult::Drained => std::thread::yield_now(),
                _ => {}
            }
        }
        panic!("producer did not complete after trace publication");
    }));
    let update = updater.join().expect("observer thread did not panic");
    let result = match execution {
        Ok(result) => result,
        Err(payload) => std::panic::resume_unwind(payload),
    };
    update.expect("actual observer publication succeeds");
    match change {
        ObserverChange::Trace => assert!(
            dreamvm_bif_erlang::trace::selected_trace_pattern_generation(&vm) > trace_before,
            "actual trace publication advanced generation",
        ),
        ObserverChange::Reload => assert!(
            environment.code_load_epoch.load() > epoch_before,
            "actual module publication advanced the code epoch",
        ),
    }
    assert_eq!(result, Term::Atom(erly_symbols::Atom::known("ok")));
    assert_eq!(
        scheduler.vm_registries().runtime_metrics.reductions_total(),
        interpreter_reductions,
        "observer interruption preserves the original producer debit"
    );
    assert!(
        transaction_observation::snapshot()
            .get(&fingerprint)
            .is_some_and(|count| count.interrupts > 0),
        "the active transaction observed the generation change"
    );
    for sequence in [2, 1] {
        let message = scheduler
            .test_take_mailbox_message(&receiver)
            .expect("mailbox read")
            .expect("original receiver message");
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
        assert!(
            matches!(fields[2], Term::SmallInteger(n) if n == sequence)
                || matches!(fields[2], Term::Integer(n) if n == i32::from(sequence))
        );
    }
    assert!(
        scheduler
            .test_take_mailbox_message(&receiver)
            .expect("mailbox read")
            .is_none(),
        "observer interruption did not replay the send"
    );
}

#[test]
fn trace_generation_interrupts_real_send_without_replay() {
    observer_change_interrupts_real_send_without_replay(ObserverChange::Trace);
}

#[test]
fn code_reload_interrupts_real_send_without_replay() {
    observer_change_interrupts_real_send_without_replay(ObserverChange::Reload);
}

#[test]
fn frontier_panic_retires_resource_payload_after_dispatch() {
    use crate::execution_word_lowering::term_invocation::transaction_observation;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct ResourceDrop {
        drops: Arc<AtomicUsize>,
        process_context_present: Arc<AtomicBool>,
    }
    impl Drop for ResourceDrop {
        fn drop(&mut self) {
            self.process_context_present.store(
                dreamvm_resources::ResourceOwner::current().is_ok(),
                Ordering::SeqCst,
            );
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl dreamvm_term::ErasedResource for ResourceDrop {
        fn is_closed(&self) -> bool {
            false
        }
        fn force_close(&self) {}
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    let bifs = dreamvm::build_bif_table();
    let plan = production_plan(&bifs);
    let module = lowered_fixture_module("soak_mailbox", &bifs);
    let caller = lowered_fixture_module("fun_call_test", &bifs);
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
    let ordinal = source_plan.ordinal(send).expect("original send ordinal");
    let fingerprint = *source_plan.fingerprint();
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
    let receiver = scheduler.test_admit_resident(Default::default());
    assert!(scheduler.test_deliver_owned_message(
        &receiver,
        dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("prior_message")),
    ));
    let producer = scheduler
        .activate_portable_module(module)
        .expect("producer publication");
    let caller = scheduler
        .activate_portable_module(caller)
        .expect("real apply caller");
    let apply = scheduler
        .atom_table()
        .intern("apply_sequence")
        .expect("apply atom");
    let entry = scheduler
        .prepare_selected_direct_entry(
            apply,
            &[
                Term::Export(erly_etf::Export {
                    module: erly_symbols::Atom::known("soak_mailbox"),
                    function: erly_symbols::Atom::known("producer"),
                    arity: 3,
                }),
                Term::List {
                    elements: vec![
                        Term::Integer(7),
                        Term::Integer(1),
                        Term::Pid(receiver.to_erly()),
                    ],
                    tail: Box::new(Term::Nil),
                },
                Term::SmallInteger(1),
            ],
        )
        .expect("real apply entry");
    let pid = scheduler
        .try_spawn_activated_boot_driver(caller, entry)
        .expect("real producer caller");
    drop(producer);
    let drops = Arc::new(AtomicUsize::new(0));
    let process_context_present = Arc::new(AtomicBool::new(true));
    let resource = dreamvm_term::ResourceRef::from_erased(
        Arc::new(ResourceDrop {
            drops: Arc::clone(&drops),
            process_context_present: Arc::clone(&process_context_present),
        }),
        "transaction_panic_payload",
    );
    transaction_observation::clear();
    transaction_observation::panic_on_frontier(fingerprint, ordinal, Box::new(resource));
    for _ in 0..10000 {
        let _ = scheduler.run_one();
        if drops.load(Ordering::SeqCst) != 0 && !scheduler.test_contains_resident(&pid) {
            break;
        }
    }
    assert!(
        !transaction_observation::panic_frontier_is_armed(),
        "the actual generated send frontier consumed the panic hook"
    );
    assert_eq!(
        drops.load(Ordering::SeqCst),
        1,
        "original panic payload retires once"
    );
    assert!(
        !process_context_present.load(Ordering::SeqCst),
        "resource retirement follows cleared process context"
    );
    assert!(
        !scheduler.test_contains_resident(&pid),
        "the incident closes the exact actor"
    );
    let message = scheduler
        .test_take_mailbox_message(&receiver)
        .expect("mailbox read")
        .expect("message published before the fault");
    assert_eq!(
        dreamvm_etf::owned_to_etf(message).expect("message decode"),
        Term::Atom(erly_symbols::Atom::known("prior_message"))
    );
    assert!(
        scheduler
            .test_take_mailbox_message(&receiver)
            .expect("mailbox read")
            .is_none(),
        "the faulting send did not publish or replay"
    );
}

#[test]
fn pending_escape_survives_postsettlement_panic() {
    use crate::execution_word_lowering::term_invocation::transaction_observation;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct ResourceDrop {
        drops: Arc<AtomicUsize>,
        process_context_present: Arc<AtomicBool>,
    }
    impl Drop for ResourceDrop {
        fn drop(&mut self) {
            self.process_context_present.store(
                dreamvm_resources::ResourceOwner::current().is_ok(),
                Ordering::SeqCst,
            );
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }
    impl dreamvm_term::ErasedResource for ResourceDrop {
        fn is_closed(&self) -> bool {
            false
        }
        fn force_close(&self) {}
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    let bifs = dreamvm::build_bif_table();
    let plan = production_plan(&bifs);
    let module = lowered_fixture_module("soak_mailbox", &bifs);
    let caller = lowered_fixture_module("fun_call_test", &bifs);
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
    let ordinal = source_plan.ordinal(send).expect("original send ordinal");
    let fingerprint = *source_plan.fingerprint();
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
    let receiver = scheduler.test_admit_resident(Default::default());
    assert!(scheduler.test_deliver_owned_message(
        &receiver,
        dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("prior_message")),
    ));
    let producer = scheduler
        .activate_portable_module(module)
        .expect("producer publication");
    let caller = scheduler
        .activate_portable_module(caller)
        .expect("real apply caller");
    let apply = scheduler
        .atom_table()
        .intern("apply_sequence")
        .expect("apply atom");
    let entry = scheduler
        .prepare_selected_direct_entry(
            apply,
            &[
                Term::Export(erly_etf::Export {
                    module: erly_symbols::Atom::known("soak_mailbox"),
                    function: erly_symbols::Atom::known("producer"),
                    arity: 3,
                }),
                Term::List {
                    elements: vec![
                        Term::Integer(7),
                        Term::Integer(1),
                        Term::Pid(receiver.to_erly()),
                    ],
                    tail: Box::new(Term::Nil),
                },
                Term::SmallInteger(1),
            ],
        )
        .expect("real apply entry");
    let pid = scheduler
        .try_spawn_activated_boot_driver(caller, entry)
        .expect("real producer caller");
    drop(producer);
    let drops = Arc::new(AtomicUsize::new(0));
    let process_context_present = Arc::new(AtomicBool::new(true));
    let resource = dreamvm_term::ResourceRef::from_erased(
        Arc::new(ResourceDrop {
            drops: Arc::clone(&drops),
            process_context_present: Arc::clone(&process_context_present),
        }),
        "transaction_panic_payload",
    );
    transaction_observation::clear();
    transaction_observation::panic_after_pending_once(fingerprint, ordinal, Box::new(resource));
    let mut forced = false;
    for _ in 0..10000 {
        let (_, requested) =
            dreamvm_interp::with_forced_selected_send_request(send, || scheduler.run_one());
        forced |= requested;
        if drops.load(Ordering::SeqCst) != 0 && !scheduler.test_contains_resident(&pid) {
            break;
        }
    }
    assert!(
        !transaction_observation::pending_panic_is_armed(),
        "the actual pending send consumed the panic hook"
    );
    assert!(forced, "the original selected send request was seated");
    assert_eq!(
        transaction_observation::displaced_pending(),
        1,
        "the pending owner accompanies the panic"
    );
    assert_eq!(
        drops.load(Ordering::SeqCst),
        1,
        "original panic payload retires once"
    );
    assert!(
        !process_context_present.load(Ordering::SeqCst),
        "resource retirement follows cleared process context"
    );
    assert!(
        !scheduler.test_contains_resident(&pid),
        "the incident closes the exact actor"
    );
    let message = scheduler
        .test_take_mailbox_message(&receiver)
        .expect("mailbox read")
        .expect("message published before the fault");
    assert_eq!(
        dreamvm_etf::owned_to_etf(message).expect("message decode"),
        Term::Atom(erly_symbols::Atom::known("prior_message"))
    );
    assert!(
        scheduler
            .test_take_mailbox_message(&receiver)
            .expect("mailbox read")
            .is_none(),
        "the faulting send did not publish or replay"
    );
}
