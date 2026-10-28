//! Real call-entry refusals retain the original paid fallback.

use super::*;
use dreamvm_sched::Scheduler;
use erly_etf::Term;

#[derive(Clone, Copy)]
enum Refusal {
    ReadyEntry,
    Workspace,
}

#[allow(
    clippy::result_large_err,
    reason = "the real scheduler error retains its original owner"
)]
fn real_fib_refusal(refusal: Refusal) {
    use crate::execution_word_lowering::term_invocation::transaction_observation;

    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let plan = production_plan(&bifs);
    let module = lowered_fixture_module("fib", &bifs);
    let function = module
        .functions
        .iter()
        .find(|function| {
            function.arity == 1
                && module
                    .atom(function.name)
                    .is_some_and(|name| name.as_str() == "fib")
        })
        .expect("real fib function");
    let transaction_plan = dreamvm_native_statepoint::prepare_transaction_plan(&module, function)
        .expect("real fib transaction plan");
    let source = transaction_plan.sites()[transaction_plan.entry() as usize].source;
    let entry_ip = source.offset.index();
    let raw_source = match module.metadata.source_identity {
        BeamSourceIdentity::RawBeam(source) => source,
        _ => panic!("real fixture source"),
    };
    let (construction, provider) = execution_word_invocation::build_selected((*plan).clone());
    let service = provider.upgrade().expect("original native service");
    let declaration = declaration(plan.limits());
    let waiter =
        pending(service.request_transaction_head(&module, entry_ip, 1, &bifs, declaration));
    assert_eq!(await_terminal(&waiter), NativeTextTerminal::Owned);
    drop(waiter);
    let waiter = pending(service.request_module(&module, &bifs, declaration));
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
    let activated = scheduler
        .activate_portable_module(module)
        .expect("publish fib");
    let fib = scheduler.atom_table().intern("fib").expect("fib atom");
    let entry = scheduler
        .prepare_selected_direct_entry(fib, &[Term::Integer(8)])
        .expect("real fib entry");
    let pid = scheduler
        .try_spawn_activated_boot_driver(activated, entry)
        .expect("real resident caller");
    execution_word_invocation::observation::begin(raw_source, 256);
    let ((result, refused), receipt) =
        dreamvm_interp::with_native_transaction_fallback_observation(source, || match refusal {
            Refusal::ReadyEntry => {
                transaction_observation::refuse_entry_once();
                let result = scheduler.run_entry(&pid);
                let refused = !transaction_observation::take_entry_refusal();
                (result, refused)
            }
            Refusal::Workspace => {
                dreamvm_sched::with_native_transaction_workspace_refusal(source, || {
                    scheduler.run_entry(&pid)
                })
            }
        });
    assert!(refused, "the selected transaction admission refused");
    let (before_steps, after_steps, before_reductions, after_reductions) =
        receipt.expect("the exact committed call fell back");
    assert!(
        before_steps > 0,
        "the call postlude already counted its source"
    );
    assert_eq!(before_steps, after_steps, "fallback retains slot steps");
    assert_eq!(
        before_reductions, after_reductions,
        "fallback retains the paid debit"
    );
    assert!(
        execution_word_invocation::observation::snapshot().calls > 0,
        "the original native product executes after refusal"
    );
    let value = dreamvm_etf::owned_to_etf(result.expect("original call returns"))
        .expect("fib result decodes");
    assert!(
        matches!(value, Term::SmallInteger(21) | Term::Integer(21)),
        "original fib result: {value:?}"
    );
}

#[test]
fn ready_transaction_refusal_preserves_real_call_fallback() {
    real_fib_refusal(Refusal::ReadyEntry);
}

#[test]
fn workspace_refusal_preserves_real_call_fallback() {
    real_fib_refusal(Refusal::Workspace);
}
