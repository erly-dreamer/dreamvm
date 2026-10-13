//! Exercise the prepared counter loop through an ordinary cold scheduler run.

#[cfg(all(
    target_arch = "x86_64",
    target_os = "linux",
    not(miri),
    feature = "prepared-effect-loop-jit"
))]
use std::sync::Arc;

#[cfg(all(
    target_arch = "x86_64",
    target_os = "linux",
    not(miri),
    feature = "prepared-effect-loop-jit"
))]
use dreamvm_bif_erlang::BifTable;
#[cfg(all(
    target_arch = "x86_64",
    target_os = "linux",
    not(miri),
    feature = "prepared-effect-loop-jit"
))]
use dreamvm_ir::BeamSourceIdentity;
#[cfg(all(
    target_arch = "x86_64",
    target_os = "linux",
    not(miri),
    feature = "prepared-effect-loop-jit"
))]
use dreamvm_sched::{RunResult, Scheduler, SchedulerExitReason};
#[cfg(all(
    target_arch = "x86_64",
    target_os = "linux",
    not(miri),
    feature = "prepared-effect-loop-jit"
))]
use erly_etf::Term;

#[cfg(all(
    target_arch = "x86_64",
    target_os = "linux",
    not(miri),
    feature = "prepared-effect-loop-jit"
))]
use super::{lowered_fixture_module, production_plan};

#[cfg(all(
    target_arch = "x86_64",
    target_os = "linux",
    not(miri),
    feature = "prepared-effect-loop-jit"
))]
#[test]
fn cold_counter_run_yields_after_effects_and_resumes_after_scope_retirement() {
    const CALLS: i32 = 20_000;

    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let plan = production_plan(&bifs);
    let module = lowered_fixture_module("subsys_counters", &bifs);
    let pinned_modules = ["otp/erlang", "otp/erts_internal", "otp/lists", "otp/maps"]
        .map(|name| (name, lowered_fixture_module(name, &bifs)));
    let source = match module.metadata.source_identity {
        BeamSourceIdentity::RawBeam(source) => source,
        _ => panic!("the committed counter fixture has a BEAM source identity"),
    };
    let loop_head = module
        .functions
        .iter()
        .find(|head| {
            head.arity == 2
                && module
                    .atom_image
                    .get(head.name)
                    .is_some_and(|name| name.as_str() == "add_loop")
        })
        .expect("the real counter loop head");
    let loop_entry = *module
        .label_offsets
        .get(&loop_head.entry)
        .expect("the real counter loop entry");

    let (construction, _provider) =
        crate::native_code_service::execution_word_invocation::build_selected((*plan).clone());
    let environment = Arc::new(dreamvm_resources::env_store::EnvStore::from_pairs(
        std::iter::empty::<(String, String)>(),
    ));
    let mut scheduler = Scheduler::with_environment_and_native_code_service(
        dreamvm_atom_table::AtomTable::default(),
        bifs,
        environment,
        construction,
    )
    .expect("the selected runtime owns its native code service");

    // Match the pinned runtime modules preloaded by the existing test harness.
    for (name, module) in pinned_modules {
        scheduler
            .activate_portable_module(module)
            .unwrap_or_else(|error| panic!("activate pinned {name} module: {error:?}"));
    }
    let activated = scheduler
        .activate_portable_module(module)
        .expect("publish the real counter fixture");
    let run = scheduler.atom_table().intern("run").expect("run atom");
    let entry = scheduler
        .prepare_selected_direct_entry(run, &[Term::Integer(1), Term::Integer(CALLS)])
        .expect("prepare the ordinary run/2 call");
    let pid = scheduler
        .try_spawn_activated_boot_driver(activated, entry)
        .expect("spawn the ordinary run/2 call");

    // No prepared artifact is requested here. The selected executor discovers
    // and requests it only when the ordinary bytecode call reaches add_loop.
    let _ = dreamvm_bif_erlang::test_take_selected_counters_observation();
    crate::native_code_service::execution_word_invocation::observation::begin_prepared(
        source, loop_entry, 2,
    );

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut result = None;
    let mut last_result = "no scheduler turn".to_owned();
    let mut drained_slots = 0;
    let mut pending_trap_waits = 0;
    let mut drive = scheduler.drive_context();
    while std::time::Instant::now() < deadline {
        let turn = drive.run_one();
        last_result = format!("{turn:?}");
        match turn {
            RunResult::Exited(owner, SchedulerExitReason::Normal, value) if owner == pid => {
                result = Some(dreamvm_etf::owned_to_etf(value).expect("counter result"));
                break;
            }
            RunResult::Exited(_, SchedulerExitReason::Normal, _) => {}
            RunResult::Exited(owner, reason, value) => panic!(
                "counter process exited abnormally: owner={owner:?}, reason={reason:?}, value={value:?}, prepared={:?}",
                crate::native_code_service::execution_word_invocation::observation::snapshot()
            ),
            RunResult::Exception(owner, error) => {
                let exception = match &error {
                    dreamvm_interp::InterpError::OwnedUncaughtException(exception) => format!(
                        "class={:?}, reason={:?}, stack={:?}",
                        exception.class(),
                        dreamvm_etf::owned_to_etf(exception.reason().clone()),
                        dreamvm_etf::owned_to_etf(exception.stacktrace().clone()),
                    ),
                    _ => format!("{error:?}"),
                };
                panic!(
                    "counter process raised: owner={owner:?}, exception={exception}, prepared={:?}",
                    crate::native_code_service::execution_word_invocation::observation::snapshot()
                )
            }
            RunResult::Drained => {
                drained_slots += 1;
                if drive.park_for_pending_trap(10) {
                    pending_trap_waits += 1;
                } else if !drive.has_runnable_work() {
                    drive.park_for_io_public(10);
                }
            }
            RunResult::ProcessCapacityWait(wait) => drive.park_for_process_capacity(wait),
            RunResult::ResidentActionWait(_)
            | RunResult::ProfileDeliveryWait
            | RunResult::TraceLifecycleWait => drive.park_for_io_public(10),
            RunResult::Yielded(_) | RunResult::Waiting(_) => {}
            RunResult::NodeTerminated(reason) => panic!(
                "node terminated during counter fixture: reason={reason:?}, prepared={:?}",
                crate::native_code_service::execution_word_invocation::observation::snapshot()
            ),
            RunResult::HaltRequested(code) => panic!(
                "scheduler halted during counter fixture: code={code}, prepared={:?}",
                crate::native_code_service::execution_word_invocation::observation::snapshot()
            ),
        }
    }
    let prepared = crate::native_code_service::execution_word_invocation::observation::snapshot();
    assert_eq!(
        result,
        Some(Term::Tuple(vec![
            Term::SmallInteger(1),
            Term::Integer(CALLS),
            Term::Integer(CALLS),
        ])),
        "run(1, 20000) returns the exact counter total; last RunResult={last_result}, drained_slots={drained_slots}, pending_trap_waits={pending_trap_waits}, traps_pending={}, runnable={}, prepared={prepared:?}",
        drive.has_pending_traps(),
        drive.has_runnable_work(),
    );

    assert!(
        prepared.prepared_entries > 1,
        "the resumed ordinary counter loop reenters generated code: {prepared:?}"
    );
    assert!(
        prepared.prepared_effects > 0,
        "the closed prepared entry applied actual counter effects: {prepared:?}"
    );
    assert!(
        prepared.prepared_budget_yields > 0,
        "the real scheduler budget ended a prepared invocation: {prepared:?}"
    );
    assert!(
        prepared
            .effects_at_first_prepared_budget_yield
            .is_some_and(|effects| effects > 0),
        "the first budget exit follows at least one completed prepared effect: {prepared:?}"
    );
    assert!(
        prepared.prepared_resumes > 0,
        "the real scheduler resumed a prepared yield: {prepared:?}"
    );
    assert!(
        prepared
            .scope_retirements_at_first_prepared_resume
            .is_some_and(|retirements| retirements > 0),
        "the prepared BIF scope retired before the first scheduler resume: {prepared:?}"
    );

    let (costs, bodies, _, _) = dreamvm_bif_erlang::test_take_selected_counters_observation();
    assert_eq!(
        costs[2], CALLS as u64,
        "ordinary BIF cost is charged once for every counters:add/3 source",
    );
    assert_eq!(
        bodies[2] + prepared.prepared_effects,
        CALLS as u64,
        "ordinary BIF bodies plus prepared completions equal the source effect count",
    );
}
