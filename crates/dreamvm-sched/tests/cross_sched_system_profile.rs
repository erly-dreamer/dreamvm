//! Cross-scheduler delivery for `erlang:system_profile/2` events.
//!
//! A system profiler is node-wide, while each scheduler owns a separate
//! ResidentStore. The emitter therefore has to route profile messages to the
//! profiler's fixed owner. An owner-local send silently loses every event
//! produced by a sibling scheduler.
//!
//! This test uses two real `.beam` fixtures over a two-scheduler set with
//! explicit fixed owners: `node_eval_probe:stuck/0` parks the profiler on
//! scheduler 1, and `fairness_balanced:spin/1` runs on scheduler 2. It then
//! checks that both profile emitters reach the profiler:
//!
//! - `{profile, Worker, active | inactive, Where, Timestamp}`
//! - `{profile, scheduler, 2, active | inactive, Count, Timestamp}`

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor, Pid as DreamPid};
use erly_etf::Term as EtfTerm;

type LocalPidKey = (u32, u32);

fn local_pid_key(pid: &DreamPid, domain: &dreamvm_term::VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the placement directory only tracks pids owned by this VM")
}

const PROFILER_SCHED: usize = 0;
const WORKER_SCHED: usize = 1;

fn lower_fixture(name: &str, bifs: &BifTable) -> DreamModule {
    let beam = dreamvm_test_fixtures::fixture_bytes(name);
    let repr = dreamvm_loader::parse_beam(beam).expect("parse fixture beam");
    lower(&repr, bifs).expect("lower fixture beam")
}

#[derive(Default)]
struct PidVisitor(Vec<DreamPid>);
impl OwnedTermVisitor for PidVisitor {
    type Error = core::convert::Infallible;
    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        if let OwnedTermVisitEvent::Pid(pid) = event {
            self.0.push(pid);
        }
        Ok(())
    }
}
fn is_worker_profile(message: &OwnedTerm, worker: &DreamPid) -> bool {
    let mut visitor = PidVisitor::default();
    message
        .clone()
        .visit_consuming(&mut visitor)
        .unwrap_or_else(|_| panic!("profile identity projection"));
    let value = dreamvm_etf::owned_to_etf(message.clone()).unwrap();
    matches!(&value, EtfTerm::Tuple(elements) if elements.len()==5 && matches!(&elements[0],EtfTerm::Atom(a) if a.as_str()=="profile") && matches!(&elements[1], EtfTerm::Pid(_)))
        && visitor.0.first() == Some(worker)
}
fn is_sibling_scheduler_profile(message: &OwnedTerm) -> bool {
    let value = dreamvm_etf::owned_to_etf(message.clone()).unwrap();
    matches!(&value, EtfTerm::Tuple(e) if e.len()==6 && matches!(&e[0],EtfTerm::Atom(a) if a.as_str()=="profile") && matches!(&e[1],EtfTerm::Atom(a) if a.as_str()=="scheduler") && matches!(&e[2],EtfTerm::SmallInteger(2)|EtfTerm::Integer(2)))
}
fn owned_pid(sched: &mut Scheduler, identity: DreamPid) -> OwnedTerm {
    let coroutine = dreamvm_fiber::TestCoroutine::new(move |_yielder, ()| {
        dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(move |builder| {
            let value = builder.pid(identity)?;
            builder.select_result(value)
        }))
    });
    let pid = dreamvm_sched::fiber::spawn_fiber(
        sched,
        dreamvm_fiber::FiberFuture::new(coroutine, "route-pid-input".to_owned()),
    );
    for _ in 0..2_000 {
        match sched.run_one() {
            RunResult::Exited(exited, dreamvm_sched::SchedulerExitReason::Normal, value)
                if exited == pid =>
            {
                return value;
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("PID producer raised: {error:?}")
            }
            _ => {}
        }
    }
    panic!("PID producer exceeded 2000 slots")
}
fn route_call(
    sched: &mut Scheduler,
    mut peer: Option<&mut Scheduler>,
    name: &str,
    args: Vec<OwnedTerm>,
) -> OwnedTerm {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "runtime_authority_routes",
    ))
    .unwrap();
    let module = dreamvm_ir::lower(&repr, sched.arc_environment().bifs.bif_table.as_ref()).unwrap();
    let module = sched.activate_portable_module(Arc::new(module)).unwrap();
    let function = sched.atom_table().intern(name).unwrap();
    let pid =
        sched.spawn_activated_module(module, EntryPoint { function, args }, SpawnOpts::default());
    for _ in 0..2_000 {
        if let Some(peer) = peer.as_deref_mut() {
            let _ = peer.run_one();
        }
        match sched.run_one() {
            RunResult::Exited(exited, dreamvm_sched::SchedulerExitReason::Normal, value)
                if exited == pid =>
            {
                return value;
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("{name} raised: {error:?}")
            }
            _ => {}
        }
    }
    panic!("route producer {name} exceeded 2000 slots")
}
fn take_messages(sched: &mut Scheduler, pid: &DreamPid) -> Vec<OwnedTerm> {
    assert!(sched.test_with_resident_ops(|ops| ops.reset_receive_save(pid)));
    let mut messages = Vec::new();
    for _ in 0..50_000 {
        match sched.test_take_mailbox_message(pid) {
            Ok(Some(message)) => messages.push(message),
            Ok(None) => return messages,
            Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. },
            )) => {}
            Err(failure) => panic!("mailbox detach failed: {failure:?}"),
        }
    }
    panic!("mailbox detach exceeded 50000 steps")
}
fn load_erlang(sched: &mut Scheduler) {
    let repr =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang")).unwrap();
    let module = dreamvm_ir::lower(&repr, sched.arc_environment().bifs.bif_table.as_ref()).unwrap();
    sched.activate_portable_module(Arc::new(module)).unwrap();
}

#[test]
fn sibling_scheduler_profile_events_reach_the_registered_profiler() {
    let atoms = AtomTable::default();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let profiler_module = lower_fixture("node_eval_probe", &bifs);
    let worker_module = lower_fixture("fairness_balanced", &bifs);

    let placement: Arc<Mutex<HashMap<LocalPidKey, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);
    let primary = Scheduler::new(atoms, bifs).expect("qualified test VM clock");
    let identity_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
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
    let profiler_module = schedulers[PROFILER_SCHED]
        .activate_portable_module(Arc::new(profiler_module))
        .expect("activate profiler module");
    let profiler = schedulers[PROFILER_SCHED].spawn_activated_module(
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

    load_erlang(&mut schedulers[PROFILER_SCHED]);
    let target = owned_pid(&mut schedulers[PROFILER_SCHED], profiler.clone());
    drop(route_call(
        &mut schedulers[PROFILER_SCHED],
        None,
        "profile",
        vec![target],
    ));

    let spin = schedulers[WORKER_SCHED]
        .atom_table()
        .intern("spin")
        .expect("intern spin/1");
    let worker_module = schedulers[WORKER_SCHED]
        .activate_portable_module(Arc::new(worker_module))
        .expect("activate profiled worker module");
    let worker = schedulers[WORKER_SCHED].spawn_activated_module(
        worker_module,
        EntryPoint {
            function: spin,
            args: vec![OwnedTerm::portable_small(20_000).unwrap()],
        },
        SpawnOpts::default(),
    );
    placement.lock().expect("placement poisoned").insert(
        local_pid_key(&worker, schedulers[WORKER_SCHED].vm_identity_domain()),
        WORKER_SCHED,
    );

    assert_eq!(schedulers[PROFILER_SCHED].scheduler_id().get(), 1);
    assert_eq!(schedulers[WORKER_SCHED].scheduler_id().get(), 2);
    let profiler_environment = schedulers[PROFILER_SCHED].arc_environment();
    let worker_environment = schedulers[WORKER_SCHED].arc_environment();
    assert!(Arc::ptr_eq(
        &profiler_environment.vm_registries,
        &worker_environment.vm_registries,
    ));
    assert!(
        schedulers[WORKER_SCHED]
            .test_with_resident(&worker, |_| ())
            .is_some(),
        "the profiled worker must be resident on scheduler 2"
    );
    assert!(
        schedulers[PROFILER_SCHED]
            .test_with_resident(&worker, |_| ())
            .is_none(),
        "the profiled worker must not reside on scheduler 1"
    );
    {
        let config = worker_environment
            .vm_registries
            .system_profile
            .read()
            .unwrap();
        let config = config.as_ref().expect("the profiler remains registered");
        assert!(config.runnable_procs && config.scheduler);
    }

    let mut worker_exited = false;
    let mut messages = Vec::new();
    for _ in 0..100_000 {
        // Profile delivery is globally ordered; its owner must drain sibling events.
        let _ = schedulers[PROFILER_SCHED].run_one();
        match schedulers[WORKER_SCHED].run_one() {
            RunResult::Exited(pid, _, _) if pid == worker => worker_exited = true,
            RunResult::Exception(pid, error) if pid == worker => {
                panic!("profile worker raised: {error:?}")
            }
            _ => {}
        }
        if worker_exited {
            // Captures resolve the current profiler at dispatch, so keep the
            // configuration live until both sibling producers are observed.
            messages.extend(take_messages(&mut schedulers[PROFILER_SCHED], &profiler));
            if messages
                .iter()
                .any(|message| is_worker_profile(message, &worker))
                && messages.iter().any(is_sibling_scheduler_profile)
            {
                break;
            }
        }
    }
    assert!(worker_exited, "the real-BEAM profile worker must exit");

    {
        let (primary, siblings) = schedulers.split_at_mut(1);
        drop(route_call(
            &mut primary[PROFILER_SCHED],
            Some(&mut siblings[0]),
            "clear_profile",
            vec![],
        ));
    }

    // Drain scheduler 1's cross-scheduler inbox. `stuck/0` has no receive
    // clauses, so it parks again without consuming the profile messages.
    for _ in 0..16 {
        if matches!(schedulers[PROFILER_SCHED].run_one(), RunResult::Drained) {
            break;
        }
    }

    messages.extend(take_messages(&mut schedulers[PROFILER_SCHED], &profiler));
    let observed: Vec<_> = messages
        .iter()
        .map(|message| dreamvm_etf::owned_to_etf(message.clone()).expect("profile ETF projection"))
        .collect();
    assert!(
        messages
            .iter()
            .any(|message| is_worker_profile(message, &worker)),
        "runnable_procs events emitted on scheduler 2 must route to the profiler \
         on scheduler 1; got {observed:?}"
    );
    assert!(
        messages.iter().any(is_sibling_scheduler_profile),
        "scheduler events emitted on scheduler 2 must route to the profiler on \
         scheduler 1; got {observed:?}"
    );
}
