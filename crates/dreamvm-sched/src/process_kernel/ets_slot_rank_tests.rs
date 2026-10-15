//! Actual selected slot producer slices; no lower cursor or Task is fabricated.
use super::*;
use erly_etf::Term;
use std::cell::RefCell;
use std::collections::HashSet;

struct Observation {
    caller: DreamPid,
    charged_incomplete: usize,
    charged_steps: usize,
    completed: usize,
}

std::thread_local! {
    static OBSERVATION: RefCell<Option<Observation>> = const { RefCell::new(None) };
}

pub(super) fn observe(
    pid: &DreamPid,
    before: i32,
    after: i32,
    result: &Result<bool, dreamvm_interp::ResidentEtsFailure>,
) {
    OBSERVATION.with(|state| {
        let mut state = state.borrow_mut();
        let Some(observed) = state.as_mut().filter(|observed| observed.caller == *pid) else {
            return;
        };
        let Ok(complete) = result else { return };
        let debit = before - after;
        assert!(
            matches!(debit, 0 | 1),
            "actual selected slot advances at most one charged node per call"
        );
        if debit == 1 {
            observed.charged_steps += 1;
            if !*complete {
                observed.charged_incomplete += 1;
            }
        }
        observed.completed += usize::from(*complete);
    });
}

struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        OBSERVATION.with(|state| *state.borrow_mut() = None);
    }
}

fn atom(name: &str) -> Term {
    Term::Atom(erly_symbols::Atom::known(name))
}
fn integer(value: i32) -> Term {
    Term::Integer(value)
}

fn spawn(
    scheduler: &mut crate::Scheduler,
    module: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
    function: &str,
    args: &[Term],
) -> DreamPid {
    let function = scheduler.atom_table().intern(function).unwrap();
    let entry = scheduler
        .prepare_selected_direct_entry(function, args)
        .unwrap();
    let pid = scheduler
        .try_spawn_activated_module(Arc::clone(module), entry, SpawnOpts::default())
        .unwrap();
    assert!(scheduler.kernel.contains_resident(&pid));
    pid
}

fn send(scheduler: &mut crate::Scheduler, pid: &DreamPid, name: &str) {
    let recipe = dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
        &atom(name),
        scheduler.vm_identity_domain(),
        dreamvm_etf::SelectedEtfTermBuildLimits::new(16, 1024),
    )
    .unwrap();
    let envelope = dreamvm_resources::OwnedMessageEnvelope::from_etf_recipe(
        recipe,
        dreamvm_resources::StagedToken::Reset,
        false,
        dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("ets_slot_test")),
    );
    assert!(
        scheduler
            .kernel
            .publish_selected_message_envelope(pid, envelope, true)
            .unwrap()
            .is_some()
    );
}

#[test]
fn actual_final_slot_retains_charged_incomplete_steps_until_full_result() {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
    let mut module = None;
    for bytes in [
        include_bytes!("../../../dreamvm-test-fixtures/fixtures/otp/erlang.beam").as_slice(),
        include_bytes!("../../../dreamvm-test-fixtures/fixtures/otp/erts_internal.beam").as_slice(),
        include_bytes!("../../../dreamvm-test-fixtures/fixtures/otp/lists.beam").as_slice(),
        include_bytes!("../../../dreamvm-test-fixtures/fixtures/otp/ets.beam").as_slice(),
        include_bytes!("../../../dreamvm-test-fixtures/fixtures/ets_slot_rank_perf.beam")
            .as_slice(),
    ] {
        let repr = dreamvm_loader::parse_beam(bytes).unwrap();
        let lowered = dreamvm_ir::lower(&repr, scheduler.env.bifs.bif_table.as_ref()).unwrap();
        module = Some(
            scheduler
                .activate_portable_module(Arc::new(lowered))
                .unwrap(),
        );
    }
    let module = module.unwrap();
    let ready = spawn(&mut scheduler, &module, "await_one", &[]);
    let owner = spawn(
        &mut scheduler,
        &module,
        "owner",
        &[
            Term::Pid(ready.to_erly()),
            integer(1024),
            atom("ordered_set"),
        ],
    );
    let ready_value = dreamvm_etf::owned_to_etf(scheduler.run_entry(&ready).unwrap()).unwrap();
    assert_eq!(
        ready_value,
        Term::Tuple(vec![
            atom("owner_ready"),
            Term::Pid(owner.to_erly()),
            integer(1024)
        ])
    );
    assert_eq!(scheduler.env.resident_ets_registry.table_count(), 1);
    let result = spawn(&mut scheduler, &module, "await_one", &[]);
    // Exactly one actual final slot call: this PID performs no other ETS lookup.
    let caller = spawn(
        &mut scheduler,
        &module,
        "queries",
        &[
            Term::Pid(result.to_erly()),
            atom("final"),
            integer(1024),
            integer(1),
            integer(0),
        ],
    );
    OBSERVATION.with(|state| {
        assert!(state.borrow().is_none());
        *state.borrow_mut() = Some(Observation {
            caller: caller.clone(),
            charged_incomplete: 0,
            charged_steps: 0,
            completed: 0,
        });
    });
    let _reset = Reset;
    send(&mut scheduler, &caller, "go");
    let completed = dreamvm_etf::owned_to_etf(scheduler.run_entry(&result).unwrap()).unwrap();
    assert_eq!(
        completed,
        Term::Tuple(vec![
            atom("slot_work_done"),
            Term::Pid(caller.to_erly()),
            Term::SmallInteger(1),
            Term::SmallInteger(0),
            Term::Nil
        ])
    );
    OBSERVATION.with(|state| {
        let state = state.borrow();
        let state = state.as_ref().unwrap();
        assert!(
            state.charged_incomplete >= 2,
            "real request survives multiple charged incomplete advances"
        );
        assert_eq!(state.charged_steps, state.charged_incomplete);
        assert_eq!(state.completed, 1, "original request completes once");
    });
    // Ok(false) includes both Pending and an emitted Object; this law deliberately
    // claims charged incomplete producer slices, not the exact lower variant.
    send(&mut scheduler, &caller, "finish");
    send(&mut scheduler, &owner, "stop");
    let mut exits = HashSet::new();
    let deadline = Instant::now() + Duration::from_secs(60);
    while exits.len() != 2 || scheduler.kernel.has_beam_tasks() {
        assert!(Instant::now() < deadline, "original normal retirement");
        match scheduler.run_one() {
            crate::RunResult::Exited(pid, crate::SchedulerExitReason::Normal, value) => {
                assert!(pid == caller || pid == owner);
                assert!(exits.insert(pid));
                assert_eq!(dreamvm_etf::owned_to_etf(value).unwrap(), atom("ok"));
            }
            crate::RunResult::Exception(pid, failure) => {
                panic!("real fixture {pid:?}: {failure:?}")
            }
            crate::RunResult::Exited(_, reason, _) => panic!("abnormal original exit: {reason:?}"),
            crate::RunResult::NodeTerminated(_) | crate::RunResult::HaltRequested(_) => {
                panic!("fixture terminated VM")
            }
            crate::RunResult::Drained => scheduler.park_for_io_public(1),
            _ => {}
        }
    }
    let originals = [ready, result, caller, owner]
        .into_iter()
        .collect::<HashSet<_>>();
    let live = scheduler.kernel.state().live_set_handle();
    assert!(
        originals
            .iter()
            .all(|pid| !live.contains(pid) && !scheduler.kernel.contains_resident(pid))
    );
    scheduler
        .kernel
        .residents
        .visit_residents(|process| assert!(!originals.contains(&process.pid)));
    assert_eq!(scheduler.env.resident_ets_registry.table_count(), 0);
}
