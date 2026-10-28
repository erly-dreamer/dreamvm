//! Real scheduler step-cap comparison with an extended logical allowance.

use super::*;
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
use erly_etf::Term;

fn run_countdown(native: bool) -> (dreamvm_ir::InstructionSource, i32, Term, u32) {
    use crate::execution_word_lowering::term_invocation::transaction_observation;
    let bifs = dreamvm::build_bif_table();
    let plan = production_plan(&bifs);
    let module = lowered_fixture_module("fairness_balanced", &bifs);
    let caller = lowered_fixture_module("fun_call_test", &bifs);
    let function = module
        .functions
        .iter()
        .find(|function| {
            function.arity == 1
                && module
                    .atom(function.name)
                    .is_some_and(|name| name.as_str() == "spin")
        })
        .expect("real countdown function");
    let source_plan = dreamvm_native_statepoint::prepare_transaction_plan(&module, function)
        .expect("countdown source plan");
    let fingerprint = *source_plan.fingerprint();
    let function_source = source_plan.execution().source;
    let head = source_plan.sites()[source_plan.entry() as usize]
        .source
        .offset
        .index();
    let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
        std::iter::empty::<(String, String)>(),
    ));
    let mut scheduler = if native {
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
        Scheduler::with_environment_and_native_code_service(
            dreamvm_atom_table::AtomTable::default(),
            bifs,
            environment,
            construction,
        )
        .expect("real native scheduler")
    } else {
        Scheduler::with_environment(dreamvm_atom_table::AtomTable::default(), bifs, environment)
            .expect("independent interpreter scheduler")
    };
    let target = scheduler
        .activate_portable_module(module)
        .expect("countdown publication");
    let caller = scheduler
        .activate_portable_module(caller)
        .expect("real caller publication");
    let apply = scheduler
        .atom_table()
        .intern("apply_sequence")
        .expect("apply atom");
    let entry = scheduler
        .prepare_selected_direct_entry(
            apply,
            &[
                Term::Export(erly_etf::Export {
                    module: erly_symbols::Atom::known("fairness_balanced"),
                    function: erly_symbols::Atom::known("spin"),
                    arity: 1,
                }),
                Term::List {
                    elements: vec![Term::Integer(100_000)],
                    tail: Box::new(Term::Nil),
                },
                Term::SmallInteger(1),
            ],
        )
        .expect("real apply entry");
    let pid = scheduler
        .try_spawn_activated_boot_driver(caller, entry)
        .expect("real actor");
    drop(target);
    assert!(scheduler.test_begin_beam_turn_with_allowance(&pid, 1_000_000));
    transaction_observation::clear();
    dreamvm_interp::dispatch_observation::reset();
    let mut stop = None;
    let mut peak = 0;
    for _ in 0..10000 {
        let result = scheduler.run_one();
        if native {
            peak = peak.max(
                transaction_observation::snapshot()
                    .get(&fingerprint)
                    .map_or(0, |count| count.max_steps),
            );
        }
        match result {
            RunResult::Yielded(owner)
                if owner == pid
                    && stop.is_none()
                    && dreamvm_interp::dispatch_observation::snapshot().step_cap_stops > 0 =>
            {
                let observed = scheduler
                    .test_beam_source_and_allowance(&pid)
                    .expect("stopped actor source");
                if observed.0.function == function_source && observed.1 > 0 {
                    stop = Some(observed);
                }
            }
            RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                let (source, remaining) =
                    stop.expect("countdown reaches a positive-budget slot stop");
                return (
                    source,
                    remaining,
                    dreamvm_etf::owned_to_etf(value).expect("result"),
                    peak,
                );
            }
            RunResult::Exception(owner, error) if owner == pid => {
                panic!("countdown failed: {error:?}")
            }
            RunResult::Drained => std::thread::yield_now(),
            _ => {}
        }
    }
    panic!("real countdown did not complete");
}

#[test]
fn native_step_cap_matches_real_interpreter_source_and_debit() {
    let (original_source, original_remaining, original_result, _) = run_countdown(false);
    let (native_source, native_remaining, native_result, peak_steps) = run_countdown(true);
    assert_eq!(
        peak_steps, 499_999,
        "the generated transaction stopped before the original 500,000th source"
    );
    assert_eq!(
        native_source, original_source,
        "the same original source remains unpaid"
    );
    assert_eq!(
        native_remaining, original_remaining,
        "the same original reductions remain"
    );
    assert_eq!(
        native_result, original_result,
        "the original countdown result is preserved"
    );
    assert_eq!(
        native_result,
        Term::List {
            elements: vec![Term::Atom(erly_symbols::Atom::known("done"))],
            tail: Box::new(Term::Nil),
        }
    );
}
