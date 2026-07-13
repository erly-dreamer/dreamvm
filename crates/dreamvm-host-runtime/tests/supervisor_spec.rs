//! v0.8 C1b proof: the `SupervisorSpec` authoring sugar builds an OTP-faithful
//! supervision tree, lowers it onto the C1 `spawn_supervisor` machinery, and
//! behaves exactly like a hand-wired tree -- a MIXED tree (a native gen_server
//! child beside a NESTED Rust-defined supervisor) starts and restarts per
//! strategy, every knob maps to its OTP value, and bad combinations are
//! rejected at BUILD time with the OTP reasons.
//!
//! The runtime behaviour tests reuse the C1 gate machinery (a real
//! `dreamvm_sched::Scheduler` + a real tokio runtime, nothing mocked); the
//! spec-mapping and validation tests are pure builder assertions.

use std::time::Duration;

#[cfg(feature = "beam")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "beam")]
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{
    AutoShutdown, Child, ChildType, Modules, RestartStrategy, RestartType, Shutdown, SpecError,
    SupervisorSpec,
};
use dreamvm_process::{ExitReason, RegName};
use dreamvm_sched::Scheduler;
use dreamvm_term::AtomIndex;
use erly_etf::Term as EtfTerm;
use erly_genserver_core::{CallReply, CastReply, GenServer, InfoReply};
use erly_node_substrate::GenCallEnvelope;
use erly_symbols::{Atom, Pid as ErlPid};
use tokio::runtime::Runtime;

#[cfg(feature = "beam")]
const NODE: &str = "dream@127.0.0.1";

fn scheduler() -> Scheduler {
    #[cfg(feature = "beam")]
    let scheduler = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    #[cfg(not(feature = "beam"))]
    let scheduler = Scheduler::new();
    scheduler
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

/// A trivial supervised gen_server child; it just needs a live pid + name.
struct Worker;

impl GenServer for Worker {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, _envelope: GenCallEnvelope) -> CallReply<Self::State> {
        CallReply::Reply {
            reply_term: EtfTerm::Atom(atom("alive")),
            state,
        }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

fn whereis(sched: &Scheduler, name: &str) -> Option<ErlPid> {
    match sched
        .process_table()
        .whereis_name(&AtomIndex::pack(atom(name), 0, 0))
    {
        Some(RegName::Pid(p)) => Some(p),
        _ => None,
    }
}

fn poll_until_pid(
    sched: &mut Scheduler,
    name: &str,
    accept: impl Fn(&ErlPid) -> bool,
    tries: usize,
    what: &str,
) -> ErlPid {
    for _ in 0..tries {
        let _ = sched.run_one();
        if let Some(pid) = whereis(sched, name)
            && accept(&pid)
        {
            return pid;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("{what}: `{name}` never satisfied the predicate within {tries} slots");
}

/// Drain the scheduler a while so the drive task's async monitor installs land
/// before we crash a child.
fn settle(sched: &mut Scheduler) {
    for _ in 0..40 {
        let _ = sched.run_one();
        std::thread::sleep(Duration::from_millis(3));
    }
}

// --- Behaviour: a mixed tree starts and restarts per strategy ---------------

#[test]
fn mixed_tree_starts_native_and_nested_children_and_restarts_both() {
    let rt = runtime();
    let mut sched = scheduler();

    // A one_for_one top supervisor with two children:
    //   - a native gen_server child `top_worker`;
    //   - a NESTED supervisor `subtree` that itself supervises a gen_server
    //     `sub_worker`.
    // Authored entirely through the sugar; lowered onto spawn_supervisor.
    let subtree = SupervisorSpec::new(RestartStrategy::OneForOne)
        .named(atom("subtree"))
        .child(Child::gen_server::<Worker>(
            atom("sub_worker"),
            EtfTerm::Nil,
        ));

    let spec = SupervisorSpec::new(RestartStrategy::OneForOne)
        .named(atom("top_sup"))
        .intensity(5, 60)
        .child(Child::gen_server::<Worker>(
            atom("top_worker"),
            EtfTerm::Nil,
        ))
        .child(Child::supervisor(atom("subtree"), subtree));

    let sup_pid = spec
        .start(&mut sched, rt.handle())
        .expect("valid tree starts");
    assert_eq!(
        whereis(&sched, "top_sup"),
        Some(sup_pid),
        "the top supervisor registers under its name"
    );

    // The native child and the nested supervisor's own child both come up.
    let top1 = poll_until_pid(
        &mut sched,
        "top_worker",
        |_| true,
        600,
        "native child start",
    );
    let sub1 = poll_until_pid(
        &mut sched,
        "sub_worker",
        |_| true,
        600,
        "nested child start",
    );
    assert!(
        whereis(&sched, "subtree").is_some(),
        "the nested supervisor registers under its name"
    );

    settle(&mut sched);

    // Crash the native child: the TOP supervisor restarts it (one_for_one).
    sched
        .process_table_mut()
        .exit_process(&top1, ExitReason::Kill);
    let top2 = poll_until_pid(
        &mut sched,
        "top_worker",
        |p| p != &top1,
        600,
        "native child restart",
    );
    assert_ne!(top1, top2, "the native child restarts to a fresh pid");

    settle(&mut sched);

    // Crash the nested child: the NESTED supervisor (not the top) restarts it,
    // proving the nested tree is a real, driven supervisor.
    sched
        .process_table_mut()
        .exit_process(&sub1, ExitReason::Kill);
    let sub2 = poll_until_pid(
        &mut sched,
        "sub_worker",
        |p| p != &sub1,
        600,
        "nested child restart",
    );
    assert_ne!(sub1, sub2, "the nested child restarts to a fresh pid");
    assert!(
        sched.process_table().is_alive(&sub2),
        "the restarted nested child is a live process"
    );

    drop(rt);
}

// --- Spec mapping: every knob maps to its OTP value -------------------------

#[test]
fn child_and_tree_knobs_map_to_otp_values() {
    // Defaults: OTP ?default_child_spec + ?default_flags.
    // A gen_server child defaults to a worker with 5000ms shutdown.
    let default_worker = Child::gen_server::<Worker>(atom("w"), EtfTerm::Nil);
    let s = default_worker.spec();
    assert_eq!(s.id, atom("w"));
    assert_eq!(s.restart_type, RestartType::Permanent);
    assert_eq!(s.shutdown, Shutdown::Timeout(5000));
    assert_eq!(s.child_type, ChildType::Worker);
    assert_eq!(s.modules, Modules::Dynamic);
    assert!(!s.significant);

    // A nested supervisor child defaults to a supervisor with infinity shutdown.
    let default_sup = Child::supervisor(atom("s"), SupervisorSpec::new(RestartStrategy::OneForOne));
    let s = default_sup.spec();
    assert_eq!(s.child_type, ChildType::Supervisor);
    assert_eq!(s.shutdown, Shutdown::Infinity);

    // Overrides flow through to the lowered ChildSpec.
    let tuned = Child::gen_server::<Worker>(atom("w"), EtfTerm::Nil)
        .id(atom("custom_id"))
        .restart(RestartType::Transient)
        .shutdown(Shutdown::BrutalKill)
        .modules(Modules::List(vec![atom("m")]))
        .significant(true);
    let s = tuned.spec();
    assert_eq!(s.id, atom("custom_id"));
    assert_eq!(s.restart_type, RestartType::Transient);
    assert_eq!(s.shutdown, Shutdown::BrutalKill);
    assert_eq!(s.modules, Modules::List(vec![atom("m")]));
    assert!(s.significant);

    // Every restart type / shutdown discipline round-trips.
    for rt_knob in [
        RestartType::Permanent,
        RestartType::Transient,
        RestartType::Temporary,
    ] {
        let c = Child::gen_server::<Worker>(atom("w"), EtfTerm::Nil).restart(rt_knob);
        assert_eq!(c.spec().restart_type, rt_knob);
    }
    for sd in [
        Shutdown::BrutalKill,
        Shutdown::Timeout(1234),
        Shutdown::Infinity,
    ] {
        let c = Child::gen_server::<Worker>(atom("w"), EtfTerm::Nil).shutdown(sd);
        assert_eq!(c.spec().shutdown, sd);
    }

    // Tree-level defaults: one_for_one is what we asked for; intensity 1-in-5;
    // auto_shutdown never (OTP ?default_flags).
    let default_tree = SupervisorSpec::new(RestartStrategy::OneForOne);
    assert_eq!(default_tree.strategy(), RestartStrategy::OneForOne);
    assert_eq!(default_tree.intensity_bounds(), (1, 5));
    assert_eq!(default_tree.auto_shutdown_policy(), AutoShutdown::Never);
    assert!(default_tree.name().is_none());

    // Tree-level overrides.
    let tuned_tree = SupervisorSpec::new(RestartStrategy::RestForOne)
        .named(atom("sup"))
        .intensity(7, 11)
        .auto_shutdown(AutoShutdown::AllSignificant);
    assert_eq!(tuned_tree.strategy(), RestartStrategy::RestForOne);
    assert_eq!(tuned_tree.intensity_bounds(), (7, 11));
    assert_eq!(
        tuned_tree.auto_shutdown_policy(),
        AutoShutdown::AllSignificant
    );
    assert_eq!(tuned_tree.name(), Some(&atom("sup")));
}

// --- Validation: bad combinations rejected at BUILD time --------------------

#[test]
fn significant_child_requires_auto_shutdown() {
    // OTP supervisor.erl:2207-2208: a significant child under auto_shutdown
    // `never` is rejected.
    let err = SupervisorSpec::new(RestartStrategy::OneForOne)
        .child(
            Child::gen_server::<Worker>(atom("w"), EtfTerm::Nil)
                .restart(RestartType::Transient)
                .significant(true),
        )
        .validate()
        .expect_err("significant + never must be rejected");
    assert_eq!(
        err,
        SpecError::SignificantRequiresAutoShutdown { id: atom("w") }
    );
}

#[test]
fn significant_child_cannot_be_permanent() {
    // OTP supervisor.erl:2209-2210: a significant child that is permanent is
    // rejected (checked only once auto_shutdown != never, matching OTP order).
    let err = SupervisorSpec::new(RestartStrategy::OneForOne)
        .auto_shutdown(AutoShutdown::AnySignificant)
        .child(
            Child::gen_server::<Worker>(atom("w"), EtfTerm::Nil)
                .restart(RestartType::Permanent)
                .significant(true),
        )
        .validate()
        .expect_err("significant + permanent must be rejected");
    assert_eq!(
        err,
        SpecError::SignificantChildCannotBePermanent { id: atom("w") }
    );
}

#[test]
fn significant_transient_child_with_auto_shutdown_is_accepted() {
    // The valid significant shape: transient + auto_shutdown != never.
    SupervisorSpec::new(RestartStrategy::OneForOne)
        .auto_shutdown(AutoShutdown::AnySignificant)
        .child(
            Child::gen_server::<Worker>(atom("w"), EtfTerm::Nil)
                .restart(RestartType::Transient)
                .significant(true),
        )
        .validate()
        .expect("a transient significant child under any_significant is valid");
}

#[test]
fn duplicate_child_ids_are_rejected() {
    let err = SupervisorSpec::new(RestartStrategy::OneForOne)
        .child(Child::gen_server::<Worker>(atom("dup"), EtfTerm::Nil))
        .child(Child::gen_server::<Worker>(atom("dup"), EtfTerm::Nil))
        .validate()
        .expect_err("duplicate ids must be rejected");
    assert_eq!(err, SpecError::DuplicateChildId { id: atom("dup") });
}

#[test]
fn simple_one_for_one_is_not_yet_supported() {
    let err = SupervisorSpec::new(RestartStrategy::SimpleOneForOne)
        .validate()
        .expect_err("simple_one_for_one must be rejected");
    assert_eq!(err, SpecError::SimpleOneForOneNotYetSupported);
}

#[test]
#[cfg(feature = "beam")]
fn beam_children_are_rejected_pending_c3() {
    let err = SupervisorSpec::new(RestartStrategy::OneForOne)
        .child(Child::beam(
            atom("legacy"),
            atom("gen_server"),
            atom("start_link"),
            vec![EtfTerm::Nil],
        ))
        .validate()
        .expect_err("a BEAM {M,F,A} child must be rejected pending C3");
    assert_eq!(
        err,
        SpecError::BeamChildNotYetSupported { id: atom("legacy") }
    );
}

#[test]
fn nested_bad_combination_fails_the_whole_tree() {
    // A bad grandchild fails the parent's validate (recursion).
    let bad_sub = SupervisorSpec::new(RestartStrategy::OneForOne).child(
        Child::gen_server::<Worker>(atom("g"), EtfTerm::Nil)
            .restart(RestartType::Transient)
            .significant(true),
    );
    let err = SupervisorSpec::new(RestartStrategy::OneForOne)
        .child(Child::supervisor(atom("sub"), bad_sub))
        .validate()
        .expect_err("a bad nested child must fail the whole tree");
    assert_eq!(
        err,
        SpecError::SignificantRequiresAutoShutdown { id: atom("g") }
    );
}

#[test]
fn start_rejects_an_invalid_tree_without_spawning() {
    // start() runs validate() first: an invalid tree returns the SpecError
    // rather than spawning a half-built supervisor.
    let rt = runtime();
    let mut sched = scheduler();
    let err = SupervisorSpec::new(RestartStrategy::SimpleOneForOne)
        .start(&mut sched, rt.handle())
        .expect_err("start must reject an invalid tree");
    assert_eq!(err, SpecError::SimpleOneForOneNotYetSupported);
    assert!(
        whereis(&sched, "top_sup").is_none(),
        "nothing was spawned for the rejected tree"
    );
    drop(rt);
}
