//! Cross-scheduler delivery for `erlang:system_profile/2` events.
//!
//! A system profiler is node-wide, while each scheduler owns a separate
//! `ProcessTable`. The emitter therefore has to route profile messages to the
//! profiler's current owner. A local-table send silently loses every event
//! produced by a sibling scheduler.
//!
//! This test uses two real `.beam` fixtures over a two-scheduler set with
//! stealing disabled: `node_eval_probe:stuck/0` parks the profiler on scheduler
//! 1, and `fairness_balanced:spin/1` runs on scheduler 2. It then checks that
//! both profile emitters reach the profiler:
//!
//! - `{profile, Worker, active | inactive, Where, Timestamp}`
//! - `{profile, scheduler, 2, active | inactive, Count, Timestamp}`

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{Pid as DreamPid, ReprView, Term};

type LocalPidKey = (u32, u32);

fn local_pid_key(pid: &DreamPid, domain: &dreamvm_term::VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the placement directory only tracks pids owned by this VM")
}
use erly_symbols::Atom;

const PROFILER_SCHED: usize = 0;
const WORKER_SCHED: usize = 1;

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn atom(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("static profile atom"))
}

fn lower_fixture(name: &str, atoms: &AtomTable, bifs: &BifTable) -> DreamModule {
    let beam = dreamvm_test_fixtures::fixture_bytes(name);
    let repr = dreamvm_loader::parse_beam(beam).expect("parse fixture beam");
    lower(&repr, &TableLowerer(atoms), bifs).expect("lower fixture beam")
}

fn profile_options() -> Term {
    Term::cons(
        atom("runnable_procs"),
        Term::cons(atom("scheduler"), Term::nil()),
    )
}

fn is_worker_profile(message: &Term, worker: &DreamPid) -> bool {
    let ReprView::Tuple(elements) = message.view() else {
        return false;
    };
    elements.len() == 5
        && matches!(elements[0].view(), ReprView::Atom(a) if a.atom().as_str() == "profile")
        && matches!(elements[1].view(), ReprView::Pid(p) if p == worker)
}

fn is_sibling_scheduler_profile(message: &Term) -> bool {
    let ReprView::Tuple(elements) = message.view() else {
        return false;
    };
    elements.len() == 6
        && matches!(elements[0].view(), ReprView::Atom(a) if a.atom().as_str() == "profile")
        && matches!(elements[1].view(), ReprView::Atom(a) if a.atom().as_str() == "scheduler")
        && matches!(elements[2].view(), ReprView::Int(2))
}

#[test]
fn sibling_scheduler_profile_events_reach_the_registered_profiler() {
    let atoms = AtomTable::default();
    let bifs = BifTable::new();
    let profiler_module = lower_fixture("node_eval_probe", &atoms, &bifs);
    let worker_module = lower_fixture("fairness_balanced", &atoms, &bifs);

    let placement: Arc<Mutex<HashMap<LocalPidKey, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);
    let primary = Scheduler::new(atoms, bifs);
    let identity_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of_no_steal(
        primary,
        2,
        Arc::new(move |pid: &DreamPid| {
            *resolver_placement
                .lock()
                .expect("placement poisoned")
                .get(&local_pid_key(pid, &identity_domain))
                .unwrap_or(&PROFILER_SCHED)
        }),
    );
    let mut schedulers = set.into_schedulers();

    let stuck = schedulers[PROFILER_SCHED]
        .atom_table()
        .intern("stuck")
        .expect("intern stuck/0");
    let profiler = schedulers[PROFILER_SCHED].spawn(
        profiler_module,
        EntryPoint {
            function: stuck,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    placement.lock().expect("placement poisoned").insert(
        local_pid_key(&profiler, schedulers[PROFILER_SCHED].vm_identity_domain()),
        PROFILER_SCHED,
    );
    for _ in 0..16 {
        if matches!(schedulers[PROFILER_SCHED].run_one(), RunResult::Drained) {
            break;
        }
    }

    dreamvm_bif_erlang::vm_registries::set_current_vm(schedulers[PROFILER_SCHED].vm_registries());
    {
        let mut resident_ops = dreamvm_process::ResidentOps::bind(
            schedulers[PROFILER_SCHED].process_table_mut(),
            None,
        );
        dreamvm_bif_erlang::trace::bif_system_profile_2_inner(
            &profiler,
            Term::pid(profiler.clone()),
            profile_options(),
            &mut resident_ops,
        )
        .expect("register the system profiler");
    }
    dreamvm_bif_erlang::vm_registries::clear_current_vm();

    let spin = schedulers[WORKER_SCHED]
        .atom_table()
        .intern("spin")
        .expect("intern spin/1");
    let worker = schedulers[WORKER_SCHED].spawn(
        worker_module,
        EntryPoint {
            function: spin,
            args: vec![Term::int(20_000)],
        },
        SpawnOpts::default(),
    );
    placement.lock().expect("placement poisoned").insert(
        local_pid_key(&worker, schedulers[WORKER_SCHED].vm_identity_domain()),
        WORKER_SCHED,
    );

    let mut worker_exited = false;
    for _ in 0..100_000 {
        match schedulers[WORKER_SCHED].run_one() {
            RunResult::Exited(pid, _, _) if pid == worker => worker_exited = true,
            RunResult::Exception(pid, error) if pid == worker => {
                panic!("profile worker raised: {error:?}")
            }
            RunResult::Drained if worker_exited => break,
            _ => {}
        }
    }
    assert!(worker_exited, "the real-BEAM profile worker must exit");

    dreamvm_bif_erlang::vm_registries::set_current_vm(schedulers[PROFILER_SCHED].vm_registries());
    {
        let mut resident_ops = dreamvm_process::ResidentOps::bind(
            schedulers[PROFILER_SCHED].process_table_mut(),
            None,
        );
        dreamvm_bif_erlang::trace::bif_system_profile_2_inner(
            &profiler,
            atom("undefined"),
            Term::nil(),
            &mut resident_ops,
        )
        .expect("clear the system profiler");
    }
    dreamvm_bif_erlang::vm_registries::clear_current_vm();

    // Drain scheduler 1's cross-scheduler inbox. `stuck/0` has no receive
    // clauses, so it parks again without consuming the profile messages.
    for _ in 0..16 {
        if matches!(schedulers[PROFILER_SCHED].run_one(), RunResult::Drained) {
            break;
        }
    }

    let messages = schedulers[PROFILER_SCHED]
        .process_table()
        .get(&profiler)
        .expect("profiler remains parked")
        .inbox
        .peek_all();
    assert!(
        messages
            .iter()
            .any(|message| is_worker_profile(message, &worker)),
        "runnable_procs events emitted on scheduler 2 must route to the profiler \
         on scheduler 1; got {messages:?}"
    );
    assert!(
        messages.iter().any(is_sibling_scheduler_profile),
        "scheduler events emitted on scheduler 2 must route to the profiler on \
         scheduler 1; got {messages:?}"
    );
}
