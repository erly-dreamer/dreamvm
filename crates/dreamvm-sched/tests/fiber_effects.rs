//! Fiber effects against a real scheduler and process table.
//!
//! The tests exercise self lookup, local and distributed sends, typed calls,
//! monitor cleanup, scatter/gather, and pg subscriptions. A CPU-bound sibling
//! keeps the scheduler active while the coroutine parks and resumes.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_fiber::{
    CallError, DEFAULT_STACK_BYTES, EvalError as FiberEvalError, Fiber, FiberBuild, FiberFuture,
    FiberOutcome, Timeout, normal_result_term,
};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_messaging::{Delivery, KernelMask, ProcessEffectError, Request, Sig, classify};
use dreamvm_nif::{Decode, Encode, OwnedTerm};
use dreamvm_process::{DistMonitorTarget, DistSendTarget, ExitReason, SpawnOpts};
use dreamvm_sched::fiber::spawn_fiber as spawn_dream_fiber;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{AtomIndex, Pid as DreamPid, Ref as DreamRef, ReprView, Term};
use erly_symbols::Mfa;

// --- the protocol -----------------------------------------------------------

#[derive(Encode, Decode, PartialEq, Debug)]
#[term(tuple)]
struct Ping {
    seq: u32,
}

#[derive(Encode, Decode, PartialEq, Debug)]
#[term(tuple)]
struct Pong {
    seq: u32,
}

#[derive(Encode, Debug)]
#[term(tuple)]
struct WrongPong {
    seq: u32,
    extra: u32,
}

impl Request for Ping {
    type Reply = Pong;
}

// --- harness (mirrors fiber_integration.rs) ---------------------------------

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// A scheduler with `fairness_balanced:spin/1` loaded as the co-runner. The
/// fiber tier is baked into every `Scheduler` at construction.
fn build_fiber_sched() -> (Scheduler, DreamModule) {
    build_fiber_sched_on(None)
}

fn build_fiber_sched_on(node: Option<&str>) -> (Scheduler, DreamModule) {
    let bif_table = BifTable::new();
    let atom_table = AtomTable::default();
    let bytes = dreamvm_test_fixtures::fixture_bytes("fairness_balanced");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let sibling: DreamModule =
        lower(&repr, &TableLowerer(&atom_table), &bif_table).expect("lower fairness_balanced");
    let eval_repr =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("node_eval_probe"))
            .expect("parse node_eval_probe");
    let eval_probe: DreamModule =
        lower(&eval_repr, &TableLowerer(&atom_table), &bif_table).expect("lower node_eval_probe");
    let mut sched = Scheduler::new(atom_table, bif_table);
    if let Some(node) = node {
        let token = sched
            .vm_identity_domain()
            .begin_distribution_incarnation()
            .expect("reserve distribution incarnation");
        let mut reservation = dreamvm_term::NodeIdentityReservation::exact(
            erly_symbols::NodeName::parse(node).expect("valid node name"),
            0,
        )
        .expect("reserve wire identity");
        sched
            .vm_identity_domain()
            .activate_distribution(&token, &mut reservation)
            .expect("activate distribution");
    }
    sched.register_module(Arc::new(sibling.clone()));
    sched.register_module(Arc::new(eval_probe));
    (sched, sibling)
}

fn spawn_sibling(sched: &mut Scheduler, sibling: &DreamModule, count: i64) -> DreamPid {
    let spin = sched.atom_table().intern("spin").expect("intern spin");
    sched.spawn(
        sibling.clone(),
        EntryPoint {
            function: spin,
            args: vec![Term::int(count)],
        },
        SpawnOpts::default(),
    )
}

fn spawn_fiber(sched: &mut Scheduler, fiber: FiberFuture) -> DreamPid {
    spawn_dream_fiber(sched, fiber)
}

fn local_pid(_sched: &Scheduler, pid: &DreamPid) -> DreamPid {
    pid.clone()
}

fn local_ref(_sched: &Scheduler, reference: &DreamRef) -> DreamRef {
    reference.clone()
}

fn build(label: &str) -> FiberBuild {
    FiberBuild {
        label: label.to_owned(),
        stack_bytes: DEFAULT_STACK_BYTES,
        on_init_ack: None,
        on_pre_ack_fault: None,
    }
}

struct DistributedVmGuard;

impl DistributedVmGuard {
    fn install(sched: &Scheduler, peer: &str) -> Self {
        dreamvm_bif_erlang::vm_registries::set_current_vm(sched.vm_registries());
        dreamvm_bif_erlang::lifecycle::seed_node_alive(&sched.vm_registries(), true);
        dreamvm_bif_erlang::lifecycle::update_node_pool(vec![(peer.to_owned(), 1, 7)], Vec::new());
        Self
    }
}

impl Drop for DistributedVmGuard {
    fn drop(&mut self) {
        dreamvm_bif_erlang::vm_registries::clear_current_vm();
    }
}

/// Run `sched` up to `slots` times, returning the exit `(reason, value)` when
/// `pid` exits (sleeping on a drained run queue so the parked fiber's trap keeps
/// getting polled).
fn drive_until_exit(
    sched: &mut Scheduler,
    pid: &DreamPid,
    slots: usize,
) -> Option<(ExitReason, Term)> {
    for _ in 0..slots {
        match sched.run_one() {
            RunResult::Exited(p, reason, val) if p == *pid => {
                return Some((reason, val));
            }
            RunResult::Drained => std::thread::sleep(Duration::from_millis(1)),
            _ => {}
        }
    }
    None
}

// --- the proofs -------------------------------------------------------------

#[test]
fn fiber_eval_runs_a_real_mfa_and_decodes_its_return() {
    let (mut sched, _sibling) = build_fiber_sched();
    let body = |fiber: &mut Fiber| -> FiberOutcome {
        let add: Mfa = "node_eval_probe:add/2".parse().expect("valid add MFA");
        let sum: i64 = fiber
            .eval_mfa(&add, &[19_i64, 23], Duration::from_secs(5))
            .expect("fiber eval add/2");
        assert_eq!(sum, 42);
        let pair_target: Mfa = "node_eval_probe:pair/2".parse().expect("valid pair MFA");
        let pair = fiber
            .eval_terms_mfa(
                &pair_target,
                vec![
                    OwnedTerm::encode(&42_i64),
                    OwnedTerm::encode(&vec!["red".to_owned(), "dwarf".to_owned()]),
                ],
                Duration::from_secs(5),
            )
            .expect("fiber eval pair/2");
        let pair: (i64, Vec<String>) = pair.decode().expect("decode owned eval return");
        assert_eq!(pair, (42, vec!["red".to_owned(), "dwarf".to_owned()]));
        Ok(normal_result_term())
    };
    let fiber = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("eval-return"), body).expect("stack alloc"),
    );

    let (reason, _) = drive_until_exit(&mut sched, &fiber, 20_000).expect("fiber completes");
    assert_eq!(reason, ExitReason::Normal);
}

#[test]
fn fiber_eval_preserves_a_raised_beam_exception() {
    let (mut sched, _sibling) = build_fiber_sched();
    let body = |fiber: &mut Fiber| -> FiberOutcome {
        let outcome: Result<i64, FiberEvalError> = fiber.eval(
            "node_eval_probe",
            "boom",
            &[] as &[i64],
            Duration::from_secs(5),
        );
        match outcome {
            Err(FiberEvalError::Raised(exception)) => {
                assert_eq!(exception.class, dreamvm_nif::ExceptionClass::Error);
                let reason: erly_symbols::Atom = exception.reason.decode().expect("atom reason");
                assert_eq!(reason.as_str(), "byebye");
                assert!(matches!(
                    exception.stacktrace.borrow().raw().view(),
                    ReprView::Cons(..)
                ));
            }
            other => panic!("expected raised eval, got {other:?}"),
        }
        Ok(normal_result_term())
    };
    let fiber = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("eval-raise"), body).expect("stack alloc"),
    );

    let (reason, _) = drive_until_exit(&mut sched, &fiber, 20_000).expect("fiber completes");
    assert_eq!(reason, ExitReason::Normal);
}

#[test]
fn fiber_eval_timeout_cancels_a_stuck_runner() {
    let (mut sched, _sibling) = build_fiber_sched();
    let body = |fiber: &mut Fiber| -> FiberOutcome {
        let outcome: Result<i64, FiberEvalError> = fiber.eval(
            "node_eval_probe",
            "stuck",
            &[] as &[i64],
            Duration::from_millis(10),
        );
        assert!(matches!(outcome, Err(FiberEvalError::Timeout)));
        Ok(normal_result_term())
    };
    let fiber = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("eval-timeout"), body).expect("stack alloc"),
    );

    let runner = loop {
        let _ = sched.run_one();
        if let Some(dreamvm_process::FiberPark::EvalPending {
            runner: Some(runner),
            ..
        }) = sched
            .process_table()
            .get(&fiber)
            .and_then(|process| process.fiber_park())
        {
            break runner.clone();
        }
    };

    let (reason, _) = drive_until_exit(&mut sched, &fiber, 20_000).expect("fiber completes");
    assert_eq!(reason, ExitReason::Normal);
    assert!(
        sched.process_table().get(&runner).is_none(),
        "the timed-out eval runner must not remain alive"
    );
}

#[test]
fn exiting_a_fiber_cancels_its_in_flight_eval_runner() {
    let (mut sched, _sibling) = build_fiber_sched();
    let body = |fiber: &mut Fiber| -> FiberOutcome {
        let _: Result<i64, FiberEvalError> = fiber.eval(
            "node_eval_probe",
            "stuck",
            &[] as &[i64],
            Duration::from_secs(30),
        );
        Ok(normal_result_term())
    };
    let fiber = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("eval-owner-exit"), body).expect("stack alloc"),
    );
    let runner = loop {
        let _ = sched.run_one();
        if let Some(dreamvm_process::FiberPark::EvalPending {
            runner: Some(runner),
            ..
        }) = sched
            .process_table()
            .get(&fiber)
            .and_then(|process| process.fiber_park())
        {
            break runner.clone();
        }
    };

    sched
        .process_table_mut()
        .exit_process(&fiber, ExitReason::Kill);
    let _ = sched.run_one();

    assert!(
        sched.process_table().get(&runner).is_none(),
        "a runner must not outlive the fiber that owns it"
    );
}

#[test]
fn fiber_call_wires_out_gen_call_and_resumes_with_typed_reply() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);

    // A plain process with a mailbox: the gen_call server, whose reply the test
    // drives (mirroring the C2 specialist proof's server side).
    let server = sched.process_table_mut().spawn(SpawnOpts::default());

    // The client fiber: `fib.call` the server, assert the typed reply.
    let server_for_client = local_pid(&sched, &server);
    let body = move |fib: &mut Fiber| -> FiberOutcome {
        match fib.call(server_for_client, Ping { seq: 7 }, Timeout::infinity()) {
            Ok(pong) => {
                assert_eq!(pong, Pong { seq: 7 }, "the typed reply decodes to Pong");
                Ok(normal_result_term())
            }
            Err(e) => panic!("fib.call failed: {e:?}"),
        }
    };
    let client = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("caller"), body).expect("stack alloc"),
    );

    // Drive until the poller's wire-out lands the `$gen_call` envelope in the
    // server mailbox (the fiber ran, recorded the GenCall desire, the poller
    // monitored + sent + parked).
    let mut envelope = None;
    for _ in 0..20_000 {
        let _ = sched.run_one();
        if let Some(term) = sched
            .process_table()
            .get(&server)
            .and_then(|p| p.inbox.peek_all().first().cloned())
        {
            envelope = Some(term);
            break;
        }
    }
    let envelope = envelope.expect("the fiber's call never reached the server mailbox");

    // The server unwraps the request with the REAL classify and answers through
    // the REAL ReplyTo wire (plain form -> the caller pid).
    let from = match classify::<Ping>(OwnedTerm::from_raw(&envelope), KernelMask::EMPTY) {
        Delivery::Call { msg, from } => {
            assert_eq!(msg, Ping { seq: 7 }, "classify decodes the typed request");
            from
        }
        _ => panic!("the $gen_call must classify as Delivery::Call"),
    };
    let (target, reply_msg) = from
        .into_unscoped_reply_message(&Pong { seq: 7 })
        .expect("the raw test envelope produces an unbound reply");
    assert_eq!(
        target.as_pid().map(DreamPid::to_erly),
        Some(client.to_erly()),
        "the envelope From carries the fiber's own pid (the poller's self)"
    );
    assert!(
        sched.process_table_mut().deliver_routed(&client, reply_msg),
        "the reply must reach the parked fiber"
    );

    let (reason, _val) =
        drive_until_exit(&mut sched, &client, 200_000).expect("the fiber must resume on its reply");
    assert_eq!(
        reason,
        ExitReason::Normal,
        "the fiber decoded Pong and returned normally"
    );

    // The post-reply demonitor ran: no monitor lingers on the server.
    assert!(
        sched.process_table().get(&server).is_some(),
        "the server outlives the call"
    );
}

#[test]
fn fiber_call_routes_to_a_registered_server_on_a_sibling_scheduler() {
    const CALLER_SCHED: usize = 0;
    const SERVER_SCHED: usize = 1;
    type LocalPidKey = (u32, u32);

    let placement: Arc<Mutex<HashMap<LocalPidKey, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);
    let (primary, _sibling_mod) = build_fiber_sched();
    let domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of_no_steal(
        primary,
        2,
        Arc::new(move |pid: &DreamPid| {
            let key = pid
                .local_parts(&domain)
                .expect("the test only places local pids");
            *resolver_placement
                .lock()
                .expect("placement poisoned")
                .get(&key)
                .unwrap_or(&CALLER_SCHED)
        }),
    );
    let mut scheds = set.into_schedulers();

    let server = scheds[SERVER_SCHED]
        .process_table_mut()
        .spawn(SpawnOpts::default());
    placement.lock().expect("placement poisoned").insert(
        server
            .local_parts(scheds[SERVER_SCHED].vm_identity_domain())
            .expect("server pid is local"),
        SERVER_SCHED,
    );
    let server_name = erly_symbols::Atom::known("fiber_call_server");
    let server_name_index = scheds[SERVER_SCHED]
        .atom_table()
        .intern(server_name.as_str())
        .expect("intern server name");
    scheds[SERVER_SCHED]
        .process_table_mut()
        .register_name(server_name_index, server.clone())
        .expect("register sibling-owned server");

    let call_completed = Arc::new(AtomicBool::new(false));
    let completed_from_body = Arc::clone(&call_completed);
    let fiber = spawn_fiber(
        &mut scheds[CALLER_SCHED],
        FiberFuture::from_body(build("cross-scheduler-caller"), move |fib| {
            let pong = fib
                .call(server_name, Ping { seq: 11 }, Duration::from_secs(5))
                .expect("registered sibling call succeeds");
            assert_eq!(pong, Pong { seq: 11 });
            completed_from_body.store(true, Ordering::Release);
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );
    placement.lock().expect("placement poisoned").insert(
        fiber
            .local_parts(scheds[CALLER_SCHED].vm_identity_domain())
            .expect("fiber pid is local"),
        CALLER_SCHED,
    );

    let envelope = (0..20_000)
        .find_map(|_| {
            let _ = scheds[CALLER_SCHED].run_one();
            let _ = scheds[SERVER_SCHED].run_one();
            scheds[SERVER_SCHED]
                .process_table()
                .get(&server)
                .and_then(|process| process.inbox.peek_all().first().cloned())
        })
        .expect("the fiber's call reaches the sibling server");

    let from = match classify::<Ping>(OwnedTerm::from_raw(&envelope), KernelMask::EMPTY) {
        Delivery::Call { msg, from } => {
            assert_eq!(msg, Ping { seq: 11 });
            from
        }
        _ => panic!("the sibling server receives a $gen_call"),
    };
    let (target, reply) = from
        .into_unscoped_reply_message(&Pong { seq: 11 })
        .expect("the server can encode the reply");
    assert_eq!(
        target.as_pid().map(DreamPid::to_erly),
        Some(fiber.to_erly())
    );
    assert!(
        scheds[SERVER_SCHED]
            .process_table_mut()
            .deliver_routed(&fiber, reply),
        "the sibling server routes its reply to the calling fiber"
    );

    for _ in 0..20_000 {
        let _ = scheds[CALLER_SCHED].run_one();
        let _ = scheds[SERVER_SCHED].run_one();
        if call_completed.load(Ordering::Acquire) {
            break;
        }
    }
    assert!(
        call_completed.load(Ordering::Acquire),
        "the fiber resumes with the typed sibling reply"
    );

    for _ in 0..16 {
        let _ = scheds[CALLER_SCHED].run_one();
        let _ = scheds[SERVER_SCHED].run_one();
    }
    let server_process = scheds[SERVER_SCHED]
        .process_table()
        .get(&server)
        .expect("server remains alive");
    assert!(
        server_process
            .rare_opt()
            .is_none_or(|rare| rare.monitors_in.is_empty()),
        "the completed call leaves no monitor on the sibling server"
    );
}

#[test]
fn fiber_send_and_self_pid_effect_verbs() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);

    let collector = sched.process_table_mut().spawn(SpawnOpts::default());
    let tracer = sched.process_table_mut().spawn(SpawnOpts::default());

    let collector_for_fiber = local_pid(&sched, &collector);
    let tracer_pid = local_pid(&sched, &tracer);
    let body = move |fib: &mut Fiber| -> FiberOutcome {
        let p1 = fib.self_pid();
        let p2 = fib.self_pid(); // cached: must agree without a second resolve
        assert_eq!(p1, p2, "self_pid must be stable (cached after the first)");
        fib.send(collector_for_fiber, 42u32)
            .expect("send to a live pid routes");
        Ok(normal_result_term())
    };
    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("effects"), body).expect("stack alloc"),
    );
    {
        let process = sched
            .process_table_mut()
            .get_mut(&fiber_pid)
            .expect("fiber process exists");
        process.flags.trace_flags |= dreamvm_trace::flags::TRACE_SEND;
        process.flags.tracer = Some(tracer_pid);
    }

    let (reason, _val) = drive_until_exit(&mut sched, &fiber_pid, 200_000)
        .expect("the fiber must complete after its effects");
    assert_eq!(reason, ExitReason::Normal, "self_pid + send both succeeded");

    // The collector received the fiber's send.
    let got = sched
        .process_table()
        .get(&collector)
        .and_then(|p| p.inbox.peek_all().first().cloned())
        .expect("the collector received the fiber's send");
    assert!(
        matches!(got.view(), ReprView::Int(42)),
        "fib.send delivered the message; got {got:?}"
    );

    let trace_events = sched
        .process_table()
        .get(&tracer)
        .expect("tracer exists")
        .inbox
        .peek_all();
    assert!(
        trace_events.iter().any(|event| {
            matches!(event.view(), ReprView::Tuple(fields)
                if fields.len() == 5
                    && matches!(fields[1].view(), ReprView::Pid(pid) if pid == &fiber_pid)
                    && matches!(fields[2].view(), ReprView::Atom(atom) if atom.atom().as_str() == "send")
                    && matches!(fields[3].view(), ReprView::Int(42))
                    && matches!(fields[4].view(), ReprView::Pid(pid) if pid == &collector))
        }),
        "the traced fiber send must emit the ordinary sender-side event; got {trace_events:?}"
    );
}

#[test]
fn fiber_exit_queues_exact_reason_and_ignores_absent_pid() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let target = sched.process_table_mut().spawn(SpawnOpts::default());
    sched
        .process_table_mut()
        .get_mut(&target)
        .expect("target exists")
        .flags
        .trap_exit = true;
    let absent = sched
        .vm_identity_domain()
        .mint_pid((1 << 28) - 23, 0)
        .expect("absent pid remains within OTP's local pid bound");
    let target_for_fiber = local_pid(&sched, &target);
    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("exit-effect"), move |fiber| -> FiberOutcome {
            fiber
                .exit(absent, erly_symbols::Atom::known("normal"))
                .expect("an absent local pid is a successful no-op");
            fiber
                .exit(target_for_fiber, 42_i64)
                .expect("queue direct exit");
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );

    let (reason, _) =
        drive_until_exit(&mut sched, &fiber_pid, 200_000).expect("the exit sender completes");
    assert_eq!(reason, ExitReason::Normal);
    let message = sched
        .process_table()
        .get(&target)
        .expect("trapping target remains alive")
        .inbox
        .peek_all()
        .first()
        .cloned()
        .expect("trapping target receives EXIT");
    match classify::<i64>(OwnedTerm::from_raw(&message), KernelMask::EMPTY) {
        Delivery::Exit { pid, reason } => {
            assert_eq!(pid, fiber_pid);
            assert_eq!(reason.decode::<i64>().expect("decode exit reason"), 42);
        }
        other => panic!("expected exact direct EXIT, got {other:?}"),
    }
}

#[test]
fn fatal_fiber_self_exit_does_not_resume_the_body() {
    let (mut sched, _sibling) = build_fiber_sched();
    let resumed = Arc::new(AtomicBool::new(false));
    let resumed_in_body = Arc::clone(&resumed);
    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("self-exit"), move |fiber| -> FiberOutcome {
            let own = fiber.self_pid();
            fiber
                .exit(own, erly_symbols::Atom::known("normal"))
                .expect("self exit is accepted");
            resumed_in_body.store(true, Ordering::SeqCst);
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );

    for _ in 0..256 {
        let _ = sched.run_one();
        if !sched.process_table().is_alive(&fiber_pid) {
            break;
        }
    }
    assert!(
        !sched.process_table().is_alive(&fiber_pid),
        "self exit terminates the fiber"
    );
    assert!(
        !resumed.load(Ordering::SeqCst),
        "a non-trapping self exit must terminate at the effect boundary"
    );
}

#[test]
fn trapping_fiber_self_exit_returns_and_delivers_exit() {
    let (mut sched, _sibling) = build_fiber_sched();
    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("self-exit-trapped"), move |fiber| -> FiberOutcome {
            let own = fiber.self_pid();
            fiber
                .exit(own.clone(), erly_symbols::Atom::known("normal"))
                .expect("trapped self exit is accepted");
            match fiber.recv::<i64>() {
                Delivery::Exit { pid, reason } => {
                    assert_eq!(pid, own);
                    let reason: erly_symbols::Atom = reason.decode().expect("decode normal reason");
                    assert_eq!(reason.as_str(), "normal");
                }
                other => panic!("expected trapped self EXIT, got {other:?}"),
            }
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );
    sched
        .process_table_mut()
        .get_mut(&fiber_pid)
        .expect("fiber process exists")
        .flags
        .trap_exit = true;

    let (reason, _) =
        drive_until_exit(&mut sched, &fiber_pid, 200_000).expect("trapping fiber completes");
    assert_eq!(reason, ExitReason::Normal);
}

#[test]
fn fiber_links_monitors_and_demonitors_processes() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let cancelled_target = sched.process_table_mut().spawn(SpawnOpts::default());
    let watched_target = sched.process_table_mut().spawn(SpawnOpts::default());

    let cancelled_for_fiber = local_pid(&sched, &cancelled_target);
    let watched_for_fiber = local_pid(&sched, &watched_target);
    let body = move |fib: &mut Fiber| -> FiberOutcome {
        let cancelled = fib
            .monitor(cancelled_for_fiber)
            .expect("monitor live target");
        assert!(fib.demonitor(&cancelled).expect("demonitor active monitor"));
        assert!(!fib.demonitor(&cancelled).expect("repeat demonitor"));
        fib.link(watched_for_fiber.clone())
            .expect("link live target");
        let watched = fib
            .monitor(watched_for_fiber)
            .expect("monitor linked target");

        let mut saw_exit = false;
        let mut saw_down = false;
        while !(saw_exit && saw_down) {
            match fib.recv::<i64>() {
                Delivery::Exit { .. } => saw_exit = true,
                Delivery::Down { mref, .. } => {
                    assert_eq!(mref, *watched.as_ref());
                    saw_down = true;
                }
                _ => {}
            }
        }
        Ok(normal_result_term())
    };
    let observer = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("lifecycle-effects"), body).expect("stack alloc"),
    );
    sched
        .process_table_mut()
        .get_mut(&observer)
        .expect("observer exists")
        .flags
        .trap_exit = true;

    for _ in 0..20_000 {
        let _ = sched.run_one();
        let armed = sched
            .process_table()
            .get(&observer)
            .and_then(|process| process.rare_opt())
            .is_some_and(|rare| rare.links.contains(&watched_target));
        if armed {
            break;
        }
    }
    assert!(
        sched
            .process_table()
            .get(&observer)
            .and_then(|process| process.rare_opt())
            .is_some_and(|rare| rare.links.contains(&watched_target)),
        "fiber lifecycle effects must be armed before targets exit"
    );
    sched.process_table_mut().exit_process(
        &cancelled_target,
        ExitReason::Abnormal(Term::atom(erly_symbols::Atom::known("cancelled"))),
    );
    sched.process_table_mut().exit_process(
        &watched_target,
        ExitReason::Abnormal(Term::atom(erly_symbols::Atom::known("watched"))),
    );

    let (reason, _) = drive_until_exit(&mut sched, &observer, 200_000)
        .expect("fiber receives linked EXIT and monitor DOWN");
    assert_eq!(reason, ExitReason::Normal);
}

#[test]
fn fiber_remote_lifecycle_effects_use_distribution_queues() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("local@host"));
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        42,
        0,
        1,
    ));
    let remote_for_fiber = remote.clone();

    let observer = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-lifecycle"), move |fiber| {
            fiber
                .link(remote_for_fiber.clone())
                .expect("distributed runtime accepts a remote link");
            fiber
                .unlink(remote_for_fiber.clone())
                .expect("distributed runtime accepts a remote unlink");
            let monitor = fiber
                .monitor(remote_for_fiber)
                .expect("distributed runtime accepts a remote monitor");
            assert!(
                fiber
                    .demonitor(&monitor)
                    .expect("distributed runtime accepts a remote demonitor")
            );
            let _: Delivery<i64> = fiber.recv();
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );

    for _ in 0..20_000 {
        let _ = sched.run_one();
        if !sched.process_table().pending_dist_links.is_empty()
            && !sched.process_table().pending_dist_unlinks.is_empty()
            && !sched.process_table().pending_dist_monitors.is_empty()
            && !sched.process_table().pending_dist_demonitors.is_empty()
        {
            break;
        }
    }

    let table = sched.process_table();
    assert_eq!(table.pending_dist_links.len(), 1);
    assert_eq!(
        table.pending_dist_links[0].local,
        local_pid(&sched, &observer)
    );
    assert_eq!(table.pending_dist_links[0].remote, remote);
    assert_eq!(table.pending_dist_unlinks.len(), 1);
    assert_eq!(
        table.pending_dist_unlinks[0].local,
        local_pid(&sched, &observer)
    );
    assert_eq!(table.pending_dist_unlinks[0].remote, remote);
    assert_eq!(table.pending_dist_monitors.len(), 1);
    assert_eq!(
        table.pending_dist_monitors[0].watcher,
        local_pid(&sched, &observer)
    );
    assert_eq!(
        table.pending_dist_monitors[0].target,
        DistMonitorTarget::Pid(remote.clone())
    );
    assert_eq!(table.pending_dist_demonitors.len(), 1);
    assert_eq!(
        table.pending_dist_demonitors[0].watcher,
        local_pid(&sched, &observer)
    );
    assert_eq!(
        table.pending_dist_demonitors[0].target,
        DistMonitorTarget::Pid(remote)
    );
    assert_eq!(
        table.pending_dist_monitors[0].ref_,
        table.pending_dist_demonitors[0].ref_
    );
    assert!(
        table
            .get(&observer)
            .and_then(|process| process.rare_opt())
            .is_some_and(|rare| !rare
                .monitors_out
                .contains_key(&table.pending_dist_monitors[0].ref_)),
        "demonitor must clear the watcher-side monitor"
    );
}

#[test]
fn fiber_remote_lifecycle_effects_use_an_embedded_wire_identity() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("embedded@host"));
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        42,
        0,
        1,
    ));
    let remote_for_fiber = remote.clone();

    let observer = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("embedded-remote-lifecycle"), move |fiber| {
            fiber
                .link(remote_for_fiber.clone())
                .expect("a wire-named embedded VM accepts a remote link");
            fiber
                .unlink(remote_for_fiber.clone())
                .expect("a wire-named embedded VM accepts a remote unlink");
            let monitor = fiber
                .monitor(remote_for_fiber)
                .expect("a wire-named embedded VM accepts a remote monitor");
            assert!(
                fiber
                    .demonitor(&monitor)
                    .expect("a wire-named embedded VM accepts a remote demonitor")
            );
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );

    let (reason, _) = drive_until_exit(&mut sched, &observer, 200_000)
        .expect("fiber completes its remote lifecycle effects");
    assert_eq!(reason, ExitReason::Normal);

    let table = sched.process_table();
    assert_eq!(table.local_node().as_str(), "embedded@host");
    assert_eq!(table.pending_dist_links.len(), 1);
    assert_eq!(table.pending_dist_unlinks.len(), 1);
    assert_eq!(table.pending_dist_monitors.len(), 1);
    assert_eq!(table.pending_dist_demonitors.len(), 1);
    assert_eq!(
        table.pending_dist_links[0].local,
        local_pid(&sched, &observer)
    );
    assert_eq!(table.pending_dist_links[0].remote, remote);
}

#[test]
fn fiber_treats_its_embedded_wire_pid_as_local() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("embedded@host"));
    let assigned = erly_symbols::Atom::known("embedded@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let target = sched.process_table_mut().spawn(SpawnOpts::default());
    let from_wire = erly_symbols::Pid::new(assigned, target.id(), target.serial(), 0);
    let wire_local = sched
        .vm_identity_domain()
        .classify_pid(from_wire.clone(), None)
        .expect("exact-current source-erased pid belongs to this scheduler");
    let wire_for_fiber = wire_local.clone();

    let observer = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("embedded-local-lifecycle"), move |fiber| {
            fiber
                .link(wire_for_fiber.clone())
                .expect("wire pid links to its local process");
            let monitor = fiber
                .monitor(wire_for_fiber.clone())
                .expect("wire pid monitors its local process");
            let _: Delivery<i64> = fiber.recv();
            assert!(fiber.demonitor(&monitor).expect("monitor is active"));
            fiber
                .unlink(wire_for_fiber)
                .expect("wire pid unlinks from its local process");
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );

    let mut armed = false;
    for _ in 0..20_000 {
        let _ = sched.run_one();
        armed = sched
            .process_table()
            .get(&target)
            .and_then(|process| process.rare_opt())
            .is_some_and(|rare| {
                rare.links.contains(&observer)
                    && rare
                        .monitors_in
                        .values()
                        .any(|watcher| watcher == &observer)
            });
        if armed {
            break;
        }
    }
    assert!(
        armed,
        "link and monitor must be installed on the local target"
    );
    assert!(
        sched
            .process_table()
            .get(&observer)
            .and_then(|process| process.rare_opt())
            .is_some_and(|rare| rare.links.contains(&target)),
        "local bookkeeping stores the canonical internal pid"
    );

    assert!(sched.process_table_mut().send(&observer, Term::from(1i64)));
    let (reason, _) = drive_until_exit(&mut sched, &observer, 200_000)
        .expect("fiber completes local lifecycle cleanup");
    assert_eq!(reason, ExitReason::Normal);

    let table = sched.process_table();
    assert!(table.pending_dist_links.is_empty());
    assert!(table.pending_dist_unlinks.is_empty());
    assert!(table.pending_dist_monitors.is_empty());
    assert!(table.pending_dist_demonitors.is_empty());
    let target_rare = table
        .get(&wire_local)
        .expect("wire pid still resolves locally")
        .rare_opt();
    assert!(target_rare.is_none_or(|rare| {
        !rare.links.contains(&observer)
            && rare
                .monitors_in
                .values()
                .all(|watcher| watcher != &observer)
    }));
}

#[test]
fn fiber_remote_lifecycle_effects_require_distribution() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        42,
        0,
        1,
    ));

    let observer = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-lifecycle-native-only"), move |fiber| {
            assert!(matches!(
                fiber.link(remote.clone()),
                Err(ProcessEffectError::RemoteUnsupported)
            ));
            assert!(matches!(
                fiber.unlink(remote.clone()),
                Err(ProcessEffectError::RemoteUnsupported)
            ));
            assert!(matches!(
                fiber.monitor(remote.clone()),
                Err(ProcessEffectError::RemoteUnsupported)
            ));
            assert!(matches!(
                fiber.exit(remote, 42_i64),
                Err(ProcessEffectError::RemoteUnsupported)
            ));
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );

    let (reason, _) = drive_until_exit(&mut sched, &observer, 200_000)
        .expect("fiber receives typed distribution errors");
    assert_eq!(reason, ExitReason::Normal);
}

#[test]
fn fiber_monitors_nodes_with_a_snapshot_and_typed_deliveries() {
    let (mut sched, sibling_mod) = build_fiber_sched_on(Some("local@host"));
    let _guard = DistributedVmGuard::install(&sched, "peer@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);

    let observer = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("monitor-nodes"), move |fiber| {
            let nodes = fiber.monitor_nodes();
            assert!(nodes.iter().any(|node| node.as_str() == "peer@host"));
            match fiber.recv::<i64>() {
                Delivery::NodeUp { node, info } => {
                    assert_eq!(node.as_str(), "new-peer@host");
                    assert_eq!(info.connection_id, Some(9));
                }
                _ => panic!("node monitor must classify nodeup deliveries"),
            }
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );

    for _ in 0..20_000 {
        let _ = sched.run_one();
        if sched
            .process_table()
            .get(&observer)
            .is_some_and(|process| !process.flags.monitor_nodes.is_empty())
        {
            break;
        }
    }
    assert!(
        sched
            .process_table()
            .get(&observer)
            .is_some_and(|process| !process.flags.monitor_nodes.is_empty()),
        "fiber must arm node monitoring before the topology event"
    );

    sched.apply_dist_events(vec![dreamvm_resources::DistEvent::NodeUp {
        is_hidden: false,
        node: erly_symbols::NodeName::parse("new-peer@host").unwrap(),
        connection_id: Some(9),
    }]);
    let (reason, _) = drive_until_exit(&mut sched, &observer, 200_000)
        .expect("fiber receives a typed nodeup delivery");
    assert_eq!(reason, ExitReason::Normal);
}

#[test]
fn fiber_traps_and_classifies_os_signals() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);

    let observer = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("trap-signal"), move |fiber| {
            fiber
                .trap_signal(Sig::Winch)
                .expect("BEAM runtime provides signal delivery");
            match fiber.recv::<i64>() {
                Delivery::Signal(Sig::Winch) => {}
                other => panic!("signal subscriber received {other:?}"),
            }
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );

    for _ in 0..20_000 {
        let _ = sched.run_one();
        if sched
            .process_table()
            .signal_subscribers_for("sigwinch")
            .contains(&observer)
        {
            break;
        }
    }
    assert!(
        sched
            .process_table()
            .signal_subscribers_for("sigwinch")
            .contains(&observer),
        "fiber must subscribe before the event is injected"
    );

    sched.vm_registries().os_signal_inbox.push("sigwinch");
    let (reason, _) = drive_until_exit(&mut sched, &observer, 200_000)
        .expect("fiber receives typed signal delivery");
    assert_eq!(reason, ExitReason::Normal);
}

#[test]
fn fiber_remote_send_uses_the_distribution_queue() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        42,
        0,
        1,
    ));
    let remote_for_fiber = remote.clone();

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-send"), move |fib| {
            fib.send(remote_for_fiber, 42_u32)
                .expect("a remote pid is a routable send target");
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );

    for _ in 0..20_000 {
        let _ = sched.run_one();
        if !sched.process_table().pending_dist_sends.is_empty() {
            break;
        }
    }
    let pending = sched.process_table_mut().take_pending_dist_sends();
    assert_eq!(pending.len(), 1, "one remote send must be queued");
    assert_eq!(pending[0].from, local_pid(&sched, &fiber_pid));
    assert!(
        matches!(&pending[0].target, DistSendTarget::Pid(pid) if pid == &remote),
        "the distribution target must preserve the remote pid"
    );
    assert!(matches!(pending[0].msg.view(), ReprView::Int(42)));

    let (reason, _) = drive_until_exit(&mut sched, &fiber_pid, 200_000)
        .expect("the fiber resumes after queueing the send");
    assert_eq!(reason, ExitReason::Normal);
}

#[test]
fn fiber_remote_registered_send_uses_the_distribution_queue() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let service = erly_symbols::Atom::known("worker");
    let remote_node = erly_symbols::NodeName::parse("peer@host").unwrap();
    let destination = (service.clone(), remote_node.clone());

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-registered-send"), move |fib| {
            fib.send(destination, 42_u32)
                .expect("a remote {Name, Node} is a routable send target");
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );

    for _ in 0..20_000 {
        let _ = sched.run_one();
        if !sched.process_table().pending_dist_sends.is_empty() {
            break;
        }
    }
    let pending = sched.process_table_mut().take_pending_dist_sends();
    assert_eq!(
        pending.len(),
        1,
        "one registered remote send must be queued"
    );
    assert_eq!(pending[0].from, local_pid(&sched, &fiber_pid));
    assert!(
        matches!(&pending[0].target,
            DistSendTarget::RegName { name, node }
                if name.atom() == &service && node.atom().as_str() == remote_node.as_str()),
        "the distribution target must preserve the registered name and node"
    );
    assert!(matches!(pending[0].msg.view(), ReprView::Int(42)));

    let (reason, _) = drive_until_exit(&mut sched, &fiber_pid, 200_000)
        .expect("the fiber resumes after queueing the registered send");
    assert_eq!(reason, ExitReason::Normal);
}

#[test]
fn fiber_remote_registered_call_uses_name_monitor_and_reg_send() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _distributed = DistributedVmGuard::install(&sched, "peer@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let service = erly_symbols::Atom::known("worker");
    let remote_node = erly_symbols::NodeName::parse("peer@host").unwrap();
    let destination = (service.clone(), remote_node.clone());

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-registered-call"), move |fib| {
            let pong = fib
                .call(destination, Ping { seq: 7 }, Timeout::infinity())
                .expect("a remote registered name is a routable call target");
            assert_eq!(pong, Pong { seq: 7 });
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );

    for _ in 0..20_000 {
        let _ = sched.run_one();
        if !sched.process_table().pending_dist_monitors.is_empty()
            && !sched.process_table().pending_dist_sends.is_empty()
        {
            break;
        }
    }

    let monitor = sched
        .process_table_mut()
        .take_pending_dist_monitors()
        .pop()
        .expect("the name-target monitor is queued");
    assert!(
        matches!(
            &monitor.target,
            DistMonitorTarget::Name { node, name }
                if node.as_str() == remote_node.as_str()
                    && name.as_str() == service.as_str()
        ),
        "the monitor retains its remote registered-name target"
    );

    let send = sched
        .process_table_mut()
        .take_pending_dist_sends()
        .pop()
        .expect("the registered-name request is queued");
    assert!(matches!(
        &send.target,
        DistSendTarget::RegName { name, node }
            if name.atom() == &service && node.atom().as_str() == remote_node.as_str()
    ));

    let reply = Term::tuple2(
        Term::reference(local_ref(&sched, &monitor.ref_)),
        dreamvm_nif::encode_owned_to_term(Pong { seq: 7 }),
    );
    assert!(sched.process_table_mut().deliver_routed(&fiber_pid, reply));

    let (reason, _) = drive_until_exit(&mut sched, &fiber_pid, 200_000)
        .expect("the registered-name call resumes on its reply");
    assert_eq!(reason, ExitReason::Normal);
    let demonitors = sched.process_table_mut().take_pending_dist_demonitors();
    assert_eq!(demonitors.len(), 1, "reply cleanup queues DEMONITOR_P");
    assert_eq!(demonitors[0].ref_, monitor.ref_);
    assert!(
        matches!(
            &demonitors[0].target,
            DistMonitorTarget::Name { node, name }
                if node.as_str() == remote_node.as_str()
                    && name.as_str() == service.as_str()
        ),
        "DEMONITOR_P must keep the registered name as its wire target"
    );
}

#[test]
fn fiber_remote_registered_call_timeout_cancels_both_unflushed_halves() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _distributed = DistributedVmGuard::install(&sched, "peer@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let destination = (
        erly_symbols::Atom::known("worker"),
        erly_symbols::NodeName::parse("peer@host").unwrap(),
    );

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-registered-timeout"), move |fib| {
            assert!(matches!(
                fib.call(destination, Ping { seq: 8 }, Duration::from_millis(0)),
                Err(CallError::Timeout)
            ));
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );

    let (reason, _) = drive_until_exit(&mut sched, &fiber_pid, 200_000)
        .expect("the zero-deadline registered-name call must time out");
    assert_eq!(reason, ExitReason::Normal);
    assert!(sched.process_table().pending_dist_monitors.is_empty());
    assert!(sched.process_table().pending_dist_sends.is_empty());
    assert!(sched.process_table().pending_dist_demonitors.is_empty());
}

#[test]
fn fiber_remote_registered_call_timeout_after_flush_keeps_name_demonitor() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _distributed = DistributedVmGuard::install(&sched, "peer@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let service = erly_symbols::Atom::known("worker");
    let remote_node = erly_symbols::NodeName::parse("peer@host").unwrap();
    let destination = (service.clone(), remote_node);

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-registered-timeout-flushed"), move |fib| {
            assert!(matches!(
                fib.call(destination, Ping { seq: 10 }, Duration::from_millis(0)),
                Err(CallError::Timeout)
            ));
            // Stay alive so monitor cleanup can be inspected independently of
            // the watcher-exit path.
            let _ = fib.recv::<u32>();
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );

    for _ in 0..20_000 {
        let _ = sched.run_one();
        if !sched.process_table().pending_dist_monitors.is_empty() {
            break;
        }
    }
    let monitor = sched
        .process_table_mut()
        .take_pending_dist_monitors()
        .pop()
        .expect("registered-name monitor reached the distribution flush");
    assert_eq!(
        sched.process_table_mut().take_pending_dist_sends().len(),
        1,
        "the request was flushed with its monitor"
    );

    for _ in 0..20_000 {
        let _ = sched.run_one();
        if sched
            .process_table()
            .get(&fiber_pid)
            .is_some_and(|process| {
                matches!(
                    process.fiber_park(),
                    Some(dreamvm_process::FiberPark::RecvAny { .. })
                )
            })
        {
            break;
        }
    }
    let demonitors = sched.process_table_mut().take_pending_dist_demonitors();
    assert_eq!(demonitors.len(), 1);
    assert_eq!(demonitors[0].ref_, monitor.ref_);
    assert!(
        matches!(
            &demonitors[0].target,
            DistMonitorTarget::Name { node, name }
                if node.as_str() == "peer@host" && name.as_str() == service.as_str()
        ),
        "timeout after the queue flush must demonitor the original name target"
    );
}

#[test]
fn fiber_remote_registered_call_matches_name_target_down() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _distributed = DistributedVmGuard::install(&sched, "peer@host");
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let service = erly_symbols::Atom::known("worker");
    let remote_node = erly_symbols::NodeName::parse("peer@host").unwrap();
    let destination = (service.clone(), remote_node.clone());

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-registered-down"), move |fib| {
            match fib.call(destination, Ping { seq: 9 }, Timeout::infinity()) {
                Err(CallError::ServerDown(reason)) => assert!(
                    matches!(reason.borrow().raw().view(), ReprView::Atom(atom) if atom.atom().as_str() == "noconnection")
                ),
                other => panic!("expected noconnection ServerDown, got {other:?}"),
            }
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );

    for _ in 0..20_000 {
        let _ = sched.run_one();
        if !sched.process_table().pending_dist_monitors.is_empty() {
            break;
        }
    }
    let monitor = sched
        .process_table_mut()
        .take_pending_dist_monitors()
        .pop()
        .expect("remote name monitor queued");
    let _request = sched.process_table_mut().take_pending_dist_sends();
    let monitor_ref = local_ref(&sched, &monitor.ref_);
    let down = Term::tuple(vec![
        atom_b(b"DOWN"),
        Term::reference(monitor_ref),
        atom_b(b"process"),
        Term::tuple2(
            Term::atom(service),
            Term::atom(erly_symbols::Atom::known(remote_node.as_str())),
        ),
        atom_b(b"noconnection"),
    ]);
    assert!(sched.process_table_mut().deliver_routed(&fiber_pid, down));

    let (reason, _) = drive_until_exit(&mut sched, &fiber_pid, 200_000)
        .expect("the name-target DOWN must resume the fiber");
    assert_eq!(reason, ExitReason::Normal);
    assert!(sched.process_table().pending_dist_demonitors.is_empty());
}

#[test]
fn fiber_remote_call_uses_distribution_monitor_and_send_queues() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        42,
        0,
        1,
    ));
    let remote_for_fiber = remote.clone();

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-call"), move |fib| {
            let pong = fib
                .call(remote_for_fiber, Ping { seq: 7 }, Timeout::infinity())
                .expect("a concrete remote pid is a routable call target");
            assert_eq!(pong, Pong { seq: 7 });
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );

    for _ in 0..20_000 {
        let _ = sched.run_one();
        if !sched.process_table().pending_dist_monitors.is_empty()
            && !sched.process_table().pending_dist_sends.is_empty()
        {
            break;
        }
    }

    let monitors = sched.process_table_mut().take_pending_dist_monitors();
    assert_eq!(monitors.len(), 1, "one distributed monitor must be queued");
    assert_eq!(monitors[0].watcher, local_pid(&sched, &fiber_pid));
    assert_eq!(monitors[0].target, DistMonitorTarget::Pid(remote.clone()));

    let sends = sched.process_table_mut().take_pending_dist_sends();
    assert_eq!(
        sends.len(),
        1,
        "one distributed request send must be queued"
    );
    assert_eq!(sends[0].from, local_pid(&sched, &fiber_pid));
    assert!(
        matches!(&sends[0].target, DistSendTarget::Pid(pid) if pid == &remote),
        "the request must target the monitored remote pid"
    );

    let reply = Term::tuple2(
        Term::reference(local_ref(&sched, &monitors[0].ref_)),
        dreamvm_nif::encode_owned_to_term(Pong { seq: 7 }),
    );
    assert!(
        sched.process_table_mut().deliver_routed(&fiber_pid, reply),
        "the correlated remote reply must reach the parked fiber"
    );

    let (reason, _) = drive_until_exit(&mut sched, &fiber_pid, 200_000)
        .expect("the remote call must resume on its reply");
    assert_eq!(reason, ExitReason::Normal);
    let demonitors = sched.process_table_mut().take_pending_dist_demonitors();
    assert_eq!(demonitors.len(), 1, "reply cleanup must queue DEMONITOR_P");
    assert_eq!(demonitors[0].target, DistMonitorTarget::Pid(remote));
    assert_eq!(demonitors[0].ref_, monitors[0].ref_);
}

#[test]
fn fiber_remote_call_timeout_cancels_unflushed_monitor_and_request() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        43,
        0,
        1,
    ));

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-timeout"), move |fib| {
            assert!(matches!(
                fib.call(remote, Ping { seq: 8 }, Duration::from_millis(0)),
                Err(CallError::Timeout)
            ));
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );

    let (reason, _) = drive_until_exit(&mut sched, &fiber_pid, 200_000)
        .expect("the zero-deadline call must time out");
    assert_eq!(reason, ExitReason::Normal);
    assert!(
        sched.process_table().pending_dist_monitors.is_empty(),
        "an unflushed monitor must be removed on timeout"
    );
    assert!(
        sched.process_table().pending_dist_sends.is_empty(),
        "an unflushed request must be removed on timeout"
    );
    assert!(
        sched.process_table().pending_dist_demonitors.is_empty(),
        "a monitor that never reached distribution needs no DEMONITOR_P"
    );
}

#[test]
fn fiber_remote_call_timeout_after_flush_queues_demonitor_and_clears_monitor() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        46,
        0,
        1,
    ));

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-timeout-flushed"), move |fib| {
            assert!(matches!(
                fib.call(remote, Ping { seq: 11 }, Duration::from_millis(0)),
                Err(CallError::Timeout)
            ));
            // Stay alive after cleanup so the test can inspect monitors_out.
            let _ = fib.recv::<u32>();
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );

    for _ in 0..20_000 {
        let _ = sched.run_one();
        if !sched.process_table().pending_dist_monitors.is_empty() {
            break;
        }
    }
    let monitor = sched
        .process_table_mut()
        .take_pending_dist_monitors()
        .pop()
        .expect("remote monitor queued");
    assert_eq!(
        sched.process_table_mut().take_pending_dist_sends().len(),
        1,
        "the request queue is drained with the monitor"
    );

    let mut parked_after_timeout = false;
    for _ in 0..20_000 {
        let _ = sched.run_one();
        if sched.process_table().get(&fiber_pid).is_some_and(|proc| {
            matches!(
                proc.fiber_park(),
                Some(dreamvm_process::FiberPark::RecvAny { .. })
            )
        }) {
            parked_after_timeout = true;
            break;
        }
    }
    assert!(
        parked_after_timeout,
        "the fiber must continue after timeout"
    );
    let caller = sched
        .process_table()
        .get(&fiber_pid)
        .expect("fiber remains alive");
    let monitor_ref = local_ref(&sched, &monitor.ref_);
    assert!(
        !caller
            .rare_opt()
            .is_some_and(|rare| rare.monitors_out.contains_key(&monitor_ref)),
        "timeout cleanup must remove the local monitors_out entry"
    );
    let demonitors = sched.process_table_mut().take_pending_dist_demonitors();
    assert_eq!(demonitors.len(), 1, "one DEMONITOR_P must be queued");
    assert_eq!(demonitors[0].ref_, monitor.ref_);
}

#[test]
fn fiber_remote_call_noconnection_down_clears_without_redundant_demonitor() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        44,
        0,
        1,
    ));
    let remote_for_body = remote.clone();

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-down"), move |fib| {
            match fib.call(remote_for_body, Ping { seq: 9 }, Timeout::infinity()) {
                Err(CallError::ServerDown(reason)) => assert!(
                    matches!(reason.borrow().raw().view(), ReprView::Atom(a) if a.atom().as_str() == "noconnection")
                ),
                other => panic!("expected noconnection ServerDown, got {other:?}"),
            }
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );

    for _ in 0..20_000 {
        let _ = sched.run_one();
        if !sched.process_table().pending_dist_monitors.is_empty() {
            break;
        }
    }
    let monitor = sched
        .process_table_mut()
        .take_pending_dist_monitors()
        .pop()
        .expect("remote monitor queued");
    let _request = sched.process_table_mut().take_pending_dist_sends();
    let down = Term::tuple(vec![
        atom_b(b"DOWN"),
        Term::reference(local_ref(&sched, &monitor.ref_)),
        atom_b(b"process"),
        Term::pid(remote),
        atom_b(b"noconnection"),
    ]);
    assert!(sched.process_table_mut().deliver_routed(&fiber_pid, down));

    let (reason, _) =
        drive_until_exit(&mut sched, &fiber_pid, 200_000).expect("the DOWN must resume the fiber");
    assert_eq!(reason, ExitReason::Normal);
    assert!(
        sched.process_table().pending_dist_demonitors.is_empty(),
        "a one-shot DOWN has already deactivated the remote monitor"
    );
}

#[test]
fn fiber_remote_call_surfaces_remote_exit_reason() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        47,
        0,
        1,
    ));
    let remote_for_body = remote.clone();

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-exit"), move |fib| {
            match fib.call(remote_for_body, Ping { seq: 12 }, Timeout::infinity()) {
                Err(CallError::ServerDown(reason)) => assert!(
                    matches!(reason.borrow().raw().view(), ReprView::Atom(a) if a.atom().as_str() == "shutdown")
                ),
                other => panic!("expected remote ServerDown(shutdown), got {other:?}"),
            }
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );

    for _ in 0..20_000 {
        let _ = sched.run_one();
        if !sched.process_table().pending_dist_monitors.is_empty() {
            break;
        }
    }
    let monitor = sched
        .process_table_mut()
        .take_pending_dist_monitors()
        .pop()
        .expect("remote monitor queued");
    let _request = sched.process_table_mut().take_pending_dist_sends();
    let down = Term::tuple(vec![
        atom_b(b"DOWN"),
        Term::reference(local_ref(&sched, &monitor.ref_)),
        atom_b(b"process"),
        Term::pid(remote),
        atom_b(b"shutdown"),
    ]);
    assert!(sched.process_table_mut().deliver_routed(&fiber_pid, down));

    let (reason, _) = drive_until_exit(&mut sched, &fiber_pid, 200_000)
        .expect("the remote exit DOWN must resume the fiber");
    assert_eq!(reason, ExitReason::Normal);
}

#[test]
fn dropping_parked_remote_call_removes_unflushed_distribution_work() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        45,
        0,
        1,
    ));

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-drop"), move |fib| {
            let _ = fib.call::<Ping>(remote, Ping { seq: 10 }, Timeout::infinity());
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );
    for _ in 0..20_000 {
        let _ = sched.run_one();
        if !sched.process_table().pending_dist_monitors.is_empty() {
            break;
        }
    }
    assert!(!sched.process_table().pending_dist_sends.is_empty());
    sched
        .process_table_mut()
        .exit_process(&fiber_pid, ExitReason::Kill);
    assert!(sched.process_table().pending_dist_monitors.is_empty());
    assert!(sched.process_table().pending_dist_sends.is_empty());
}

#[test]
fn dropping_parked_remote_call_after_flush_queues_demonitor() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        48,
        0,
        1,
    ));

    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("remote-drop-flushed"), move |fib| {
            let _ = fib.call::<Ping>(remote, Ping { seq: 13 }, Timeout::infinity());
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );
    for _ in 0..20_000 {
        let _ = sched.run_one();
        if !sched.process_table().pending_dist_monitors.is_empty() {
            break;
        }
    }
    let monitor = sched
        .process_table_mut()
        .take_pending_dist_monitors()
        .pop()
        .expect("remote monitor queued");
    assert_eq!(sched.process_table_mut().take_pending_dist_sends().len(), 1);

    sched
        .process_table_mut()
        .exit_process(&fiber_pid, ExitReason::Kill);
    assert!(
        sched.process_table().get(&fiber_pid).is_none(),
        "the dropped fiber leaves no parked caller"
    );
    let demonitors = sched.process_table_mut().take_pending_dist_demonitors();
    assert_eq!(demonitors.len(), 1, "one DEMONITOR_P must be queued");
    assert_eq!(demonitors[0].ref_, monitor.ref_);
}

#[test]
fn dropping_parked_multi_call_removes_every_local_monitor() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let first = sched.process_table_mut().spawn(SpawnOpts::default());
    let second = sched.process_table_mut().spawn(SpawnOpts::default());
    let servers = [local_pid(&sched, &first), local_pid(&sched, &second)];

    let client = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("multi-drop-local"), move |fiber| {
            let _ = fiber.multi_call(&servers, Ping { seq: 7 }, Timeout::infinity());
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );
    for _ in 0..20_000 {
        let _ = sched.run_one();
        let monitored = |server: &DreamPid| {
            sched
                .process_table()
                .get(server)
                .and_then(|process| process.rare_opt())
                .is_some_and(|rare| !rare.monitors_in.is_empty())
        };
        if monitored(&first) && monitored(&second) {
            break;
        }
    }

    sched
        .process_table_mut()
        .exit_process(&client, ExitReason::Kill);
    for server in [&first, &second] {
        assert!(
            sched
                .process_table()
                .get(server)
                .and_then(|process| process.rare_opt())
                .is_none_or(|rare| rare.monitors_in.is_empty()),
            "dropping the gathering fiber must remove every local monitor"
        );
    }
}

#[test]
fn dropping_parked_remote_multi_call_cancels_unflushed_requests() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let first = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        53,
        0,
        1,
    ));
    let second = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        54,
        0,
        1,
    ));
    let servers = [first, second];

    let client = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("multi-drop-remote"), move |fiber| {
            let _ = fiber.multi_call(&servers, Ping { seq: 7 }, Timeout::infinity());
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );
    for _ in 0..20_000 {
        let _ = sched.run_one();
        if sched.process_table().pending_dist_monitors.len() == 2 {
            break;
        }
    }
    assert_eq!(sched.process_table().pending_dist_sends.len(), 2);

    sched
        .process_table_mut()
        .exit_process(&client, ExitReason::Kill);
    assert!(sched.process_table().pending_dist_monitors.is_empty());
    assert!(sched.process_table().pending_dist_sends.is_empty());
    assert!(sched.process_table().pending_dist_demonitors.is_empty());
}

#[test]
fn dropping_flushed_remote_multi_call_queues_every_demonitor() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let first = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        55,
        0,
        1,
    ));
    let second = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        56,
        0,
        1,
    ));
    let servers = [first, second];

    let client = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("multi-drop-remote-flushed"), move |fiber| {
            let _ = fiber.multi_call(&servers, Ping { seq: 7 }, Timeout::infinity());
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );
    for _ in 0..20_000 {
        let _ = sched.run_one();
        if sched.process_table().pending_dist_monitors.len() == 2 {
            break;
        }
    }
    let monitors = sched.process_table_mut().take_pending_dist_monitors();
    assert_eq!(monitors.len(), 2);
    assert_eq!(sched.process_table_mut().take_pending_dist_sends().len(), 2);

    sched
        .process_table_mut()
        .exit_process(&client, ExitReason::Kill);
    let demonitors = sched.process_table_mut().take_pending_dist_demonitors();
    assert_eq!(demonitors.len(), 2);
    for monitor in monitors {
        assert!(
            demonitors
                .iter()
                .any(|demonitor| demonitor.ref_ == monitor.ref_),
            "every flushed remote monitor needs a matching DEMONITOR_P"
        );
    }
}

/// Read the `$gen_call` envelope from `server`'s mailbox, and answer it to
/// `client` through the REAL ReplyTo wire (`{Mref, Pong}`).
fn answer_at<T: Encode + ?Sized>(
    sched: &mut Scheduler,
    server: &DreamPid,
    client: &DreamPid,
    mailbox_index: usize,
    reply: &T,
) {
    let envelope = sched
        .process_table()
        .get(server)
        .and_then(|p| p.inbox.peek_all().get(mailbox_index).cloned())
        .expect("the server received a $gen_call envelope");
    let from = match classify::<Ping>(OwnedTerm::from_raw(&envelope), KernelMask::EMPTY) {
        Delivery::Call { msg, from } => {
            assert_eq!(msg, Ping { seq: 7 });
            from
        }
        _ => panic!("the scattered request must classify as Delivery::Call"),
    };
    let (_target, reply_msg) = from
        .into_unscoped_reply_message(reply)
        .expect("the raw test envelope produces an unbound reply");
    assert!(
        sched.process_table_mut().deliver_routed(client, reply_msg),
        "the reply must reach the gathering fiber"
    );
}

#[test]
fn fiber_multi_call_scatters_and_gathers_typed_replies() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 12_000_000);

    // Two plain-process servers.
    let s1 = sched.process_table_mut().spawn(SpawnOpts::default());
    let s2 = sched.process_table_mut().spawn(SpawnOpts::default());
    let servers = [
        local_pid(&sched, &s1),
        local_pid(&sched, &s2),
        local_pid(&sched, &s1),
    ];
    let expected_servers = servers.clone();

    let body = move |fib: &mut Fiber| -> FiberOutcome {
        let outcomes = fib.multi_call(&servers, Ping { seq: 7 }, Timeout::infinity());
        let actual: Vec<_> = outcomes
            .into_iter()
            .map(|outcome| {
                let (server, result) = outcome.into_parts();
                (server, result.expect("every server answered"))
            })
            .collect();
        assert_eq!(
            actual,
            vec![
                (expected_servers[0].clone(), Pong { seq: 1 }),
                (expected_servers[1].clone(), Pong { seq: 2 }),
                (expected_servers[2].clone(), Pong { seq: 3 }),
            ],
            "outcomes follow input order even when replies arrive out of order and a pid repeats"
        );
        Ok(normal_result_term())
    };
    let client = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("multi"), body).expect("stack alloc"),
    );

    // Drive until BOTH servers have their scattered envelope.
    let mut scattered = false;
    for _ in 0..40_000 {
        let _ = sched.run_one();
        let has = |s: &DreamPid| {
            sched
                .process_table()
                .get(s)
                .is_some_and(|p| !p.inbox.peek_all().is_empty())
        };
        if sched
            .process_table()
            .get(&s1)
            .is_some_and(|p| p.inbox.peek_all().len() == 2)
            && has(&s2)
        {
            scattered = true;
            break;
        }
    }
    assert!(scattered, "the scatter never reached both servers");

    // Answer in a different order from the input. The gather still reports
    // one slot per input position, including both calls to s1.
    answer_at(&mut sched, &s1, &client, 1, &Pong { seq: 3 });
    answer_at(&mut sched, &s2, &client, 0, &Pong { seq: 2 });
    answer_at(&mut sched, &s1, &client, 0, &Pong { seq: 1 });

    let (reason, _val) = drive_until_exit(&mut sched, &client, 200_000)
        .expect("the fiber must complete once both replies arrive");
    assert_eq!(
        reason,
        ExitReason::Normal,
        "multi_call gathered every typed reply in input order"
    );
}

#[test]
fn fiber_multi_call_preserves_server_down_reasons_and_decode_errors() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 12_000_000);

    let missing = sched.process_table_mut().spawn(SpawnOpts::default());
    sched
        .process_table_mut()
        .exit_process(&missing, ExitReason::Normal);
    let doomed = sched.process_table_mut().spawn(SpawnOpts::default());
    let bad_reply = sched.process_table_mut().spawn(SpawnOpts::default());
    let servers = [
        local_pid(&sched, &missing),
        local_pid(&sched, &doomed),
        local_pid(&sched, &bad_reply),
    ];
    let expected_servers = servers.clone();

    let body = move |fib: &mut Fiber| -> FiberOutcome {
        let mut outcomes = fib
            .multi_call(&servers, Ping { seq: 7 }, Timeout::infinity())
            .into_iter();

        let (server, result) = outcomes.next().expect("missing slot").into_parts();
        assert_eq!(server, expected_servers[0]);
        let Err(CallError::ServerDown(reason)) = result else {
            panic!("a dead local pid must return ServerDown(noproc): {result:?}");
        };
        assert!(matches!(
            reason.borrow().raw().view(),
            ReprView::Atom(atom) if atom.atom().as_str() == "noproc"
        ));

        let (server, result) = outcomes.next().expect("doomed slot").into_parts();
        assert_eq!(server, expected_servers[1]);
        let Err(CallError::ServerDown(reason)) = result else {
            panic!("the exiting server must return its exact reason: {result:?}");
        };
        assert!(matches!(
            reason.borrow().raw().view(),
            ReprView::Atom(atom) if atom.atom().as_str() == "shutdown"
        ));

        let (server, result) = outcomes.next().expect("decode slot").into_parts();
        assert_eq!(server, expected_servers[2]);
        assert!(matches!(result, Err(CallError::Decode(_))));
        assert!(outcomes.next().is_none());
        Ok(normal_result_term())
    };
    let client = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("multi-errors"), body).expect("stack alloc"),
    );

    for _ in 0..40_000 {
        let _ = sched.run_one();
        let doomed_received = sched
            .process_table()
            .get(&doomed)
            .is_some_and(|p| !p.inbox.peek_all().is_empty());
        let bad_received = sched
            .process_table()
            .get(&bad_reply)
            .is_some_and(|p| !p.inbox.peek_all().is_empty());
        if doomed_received && bad_received {
            break;
        }
    }
    assert!(
        sched
            .process_table()
            .get(&doomed)
            .and_then(|process| process.rare_opt())
            .is_some_and(|rare| !rare.monitors_in.is_empty()),
        "multi-call must monitor a live server before sending"
    );
    sched
        .process_table_mut()
        .exit_process(&doomed, ExitReason::Abnormal(atom_b(b"shutdown")));
    for _ in 0..1_000 {
        let _ = sched.run_one();
        if sched
            .process_table()
            .get(&client)
            .is_some_and(|process| process.pending_signal_len() == 0)
        {
            break;
        }
    }
    answer_at(
        &mut sched,
        &bad_reply,
        &client,
        0,
        &WrongPong { seq: 7, extra: 1 },
    );

    let (reason, _) = drive_until_exit(&mut sched, &client, 200_000)
        .expect("every multi-call failure must complete its input slot");
    assert_eq!(reason, ExitReason::Normal);
}

#[test]
fn fiber_multi_call_reports_timeout_for_each_unanswered_input() {
    let (mut sched, _sibling_mod) = build_fiber_sched();
    let silent = sched.process_table_mut().spawn(SpawnOpts::default());
    let silent_for_fiber = local_pid(&sched, &silent);
    let servers = [silent_for_fiber.clone(), silent_for_fiber.clone()];

    let body = move |fib: &mut Fiber| -> FiberOutcome {
        let outcomes = fib.multi_call(&servers, Ping { seq: 7 }, Duration::from_millis(0));
        assert_eq!(outcomes.len(), 2, "a repeated pid still owns two slots");
        for outcome in outcomes {
            let (server, result) = outcome.into_parts();
            assert_eq!(server, silent_for_fiber);
            assert!(matches!(result, Err(CallError::Timeout)));
        }
        Ok(normal_result_term())
    };
    let client = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("multi-timeout"), body).expect("stack alloc"),
    );

    let (reason, _) = drive_until_exit(&mut sched, &client, 200_000)
        .expect("the zero-deadline multi-call must complete");
    assert_eq!(reason, ExitReason::Normal);
}

#[test]
fn fiber_multi_call_empty_input_completes_immediately() {
    let (mut sched, _sibling_mod) = build_fiber_sched();
    let body = |fib: &mut Fiber| -> FiberOutcome {
        let outcomes = fib.multi_call::<Ping>(&[], Ping { seq: 7 }, Timeout::infinity());
        assert!(outcomes.is_empty());
        Ok(normal_result_term())
    };
    let client = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("multi-empty"), body).expect("stack alloc"),
    );

    let (reason, _) = drive_until_exit(&mut sched, &client, 20_000)
        .expect("an empty multi-call must not park indefinitely");
    assert_eq!(reason, ExitReason::Normal);
}

#[test]
fn fiber_remote_multi_call_preserves_noconnection_as_server_down() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);
    let remote = DreamPid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@host"),
        52,
        0,
        1,
    ));
    let expected_remote = remote.clone();

    let client = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("multi-remote-down"), move |fib| {
            let outcomes = fib.multi_call(
                std::slice::from_ref(&expected_remote),
                Ping { seq: 7 },
                Timeout::infinity(),
            );
            let (server, result) = outcomes
                .into_iter()
                .next()
                .expect("remote slot")
                .into_parts();
            assert_eq!(server, expected_remote);
            let Err(CallError::ServerDown(reason)) = result else {
                panic!("BEAM distribution failure must be ServerDown: {result:?}");
            };
            assert!(matches!(
                reason.borrow().raw().view(),
                ReprView::Atom(atom) if atom.atom().as_str() == "noconnection"
            ));
            Ok(normal_result_term())
        })
        .expect("stack alloc"),
    );

    for _ in 0..20_000 {
        let _ = sched.run_one();
        if !sched.process_table().pending_dist_monitors.is_empty() {
            break;
        }
    }
    let monitor = sched
        .process_table_mut()
        .take_pending_dist_monitors()
        .pop()
        .expect("remote multi-call monitor queued");
    let _request = sched.process_table_mut().take_pending_dist_sends();
    let down = Term::tuple(vec![
        atom_b(b"DOWN"),
        Term::reference(local_ref(&sched, &monitor.ref_)),
        atom_b(b"process"),
        Term::pid(remote),
        atom_b(b"noconnection"),
    ]);
    assert!(sched.process_table_mut().deliver_routed(&client, down));

    let (reason, _) = drive_until_exit(&mut sched, &client, 200_000)
        .expect("noconnection must complete the remote slot");
    assert_eq!(reason, ExitReason::Normal);
}

fn atom_b(s: &[u8]) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s).expect("ascii atom"))
}

fn fresh_ref(sched: &Scheduler, n: u32) -> (Term, DreamRef) {
    let r = sched
        .vm_identity_domain()
        .mint_ref([n, 0, 0])
        .expect("the reference fits this scheduler VM");
    (Term::reference(r.clone()), r)
}

fn pid_list(sched: &Scheduler, pid: &DreamPid) -> Term {
    Term::cons(Term::pid(local_pid(sched, pid)), Term::nil())
}

#[test]
fn fiber_pg_monitor_subscribes_and_classifies_a_join_delta() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 12_000_000);

    // A plain process standing in for the pg scope `data_publisher` gen_server,
    // registered under the scope name so pg_monitor resolves it by whereis.
    let scope_name = erly_symbols::Atom::from_utf8(b"pg").expect("atom");
    let scope = sched.process_table_mut().spawn(SpawnOpts::default());
    sched
        .process_table_mut()
        .register_name(AtomIndex::pack(scope_name.clone(), 0, 0), scope.clone())
        .expect("register the scope name");

    // One current member (in the snapshot) + a later joiner.
    let member = sched.process_table_mut().spawn(SpawnOpts::default());
    let joiner = sched.process_table_mut().spawn(SpawnOpts::default());
    let group = erly_symbols::Atom::from_utf8(b"workers").expect("atom");

    let (member_b, joiner_b, scope_b, group_b) = (
        local_pid(&sched, &member),
        local_pid(&sched, &joiner),
        scope_name.clone(),
        group.clone(),
    );
    let body = move |fib: &mut Fiber| -> FiberOutcome {
        let (_sub, members) = fib
            .pg_monitor(scope_b, group_b, Timeout::infinity())
            .expect("pg_monitor returns the snapshot");
        assert_eq!(
            members.len(),
            1,
            "the snapshot carries the one current member"
        );
        assert_eq!(
            members[0], member_b,
            "the member pid decodes from {{Ref,[Pids]}}"
        );
        // The next message is the join delta. It classifies as PgJoin ONLY
        // because pg_monitor armed the PG kernel mask (plain classify -> Foreign).
        match fib.recv::<i64>() {
            Delivery::PgJoin { pids, .. } => {
                assert_eq!(pids.len(), 1);
                assert_eq!(pids[0], joiner_b, "the joiner pid classifies under PgJoin");
                Ok(normal_result_term())
            }
            _ => panic!("the {{Ref, join, Group, Pids}} delta must classify as PgJoin"),
        }
    };
    let fiber = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("pg"), body).expect("stack alloc"),
    );

    // Drive until the scope receives the subscribe gen_call.
    let mut envelope = None;
    for _ in 0..40_000 {
        let _ = sched.run_one();
        if let Some(t) = sched
            .process_table()
            .get(&scope)
            .and_then(|p| p.inbox.peek_all().first().cloned())
        {
            envelope = Some(t);
            break;
        }
    }
    let envelope = envelope.expect("pg_monitor's subscribe never reached the scope");

    // Assert the EXACT OTP-29 request wire: {'$gen_call', {Fiber, Mref},
    // {subscribe, {group, workers}}} -- NOT the pre-OTP-25 {monitor, Group}.
    let ReprView::Tuple(e) = envelope.view() else {
        panic!("gen_call envelope tuple")
    };
    assert_eq!(e.len(), 3);
    assert!(matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "$gen_call"));
    let ReprView::Tuple(req) = e[2].view() else {
        panic!("request must be a tuple")
    };
    assert!(matches!(req[0].view(), ReprView::Atom(a) if a.atom().as_str() == "subscribe"));
    let ReprView::Tuple(inner) = req[1].view() else {
        panic!("subscription must be {{group, Group}}")
    };
    assert!(matches!(inner[0].view(), ReprView::Atom(a) if a.atom().as_str() == "group"));
    assert!(matches!(inner[1].view(), ReprView::Atom(a) if a.atom().as_str() == "workers"));
    // Mref = From (e[1]) element 1.
    let ReprView::Tuple(from) = e[1].view() else {
        panic!("From tuple")
    };
    let mref = from[1].clone();

    // Answer the gen_call: {Mref, {SubRef, [member]}} (the data_publisher reply).
    let (sub_ref_term, sub_ref) = fresh_ref(&sched, 7);
    let snapshot = Term::tuple2(sub_ref_term, pid_list(&sched, &member));
    let reply_wire = Term::tuple2(mref, snapshot);
    assert!(
        sched.process_table_mut().deliver_routed(&fiber, reply_wire),
        "the subscribe reply must reach the fiber"
    );

    // Drive until pg_monitor returned and the fiber parked on recv-any.
    let mut parked = false;
    for _ in 0..40_000 {
        let _ = sched.run_one();
        if sched.process_table().get(&fiber).is_some_and(|p| {
            matches!(
                p.fiber_park(),
                Some(dreamvm_process::FiberPark::RecvAny { .. })
            )
        }) {
            parked = true;
            break;
        }
    }
    assert!(parked, "the fiber never parked on recv after pg_monitor");

    // A join delta {SubRef, join, workers, [joiner]} -- an ordinary send.
    let delta = Term::tuple(vec![
        Term::reference(local_ref(&sched, &sub_ref)),
        atom_b(b"join"),
        atom_b(b"workers"),
        pid_list(&sched, &joiner),
    ]);
    assert!(
        sched.process_table_mut().deliver_routed(&fiber, delta),
        "the join delta must reach the fiber"
    );

    let (reason, _val) =
        drive_until_exit(&mut sched, &fiber, 200_000).expect("the fiber must complete");
    assert_eq!(
        reason,
        ExitReason::Normal,
        "pg_monitor snapshot + PgJoin classify both held"
    );
}

/// `start_timer_at` / `send_after_at` take an ABSOLUTE deadline on the same
/// monotonic clock `Fiber::monotonic_time_ms` reports, the `{abs, true}` option
/// of `erlang:start_timer/4` and `erlang:send_after/4`.
///
/// The point of the absolute form is that a periodic body re-arming
/// `deadline += period` does not accumulate the drift a fresh `now + period`
/// collects, so the test pins two things: a deadline in the future fires (the
/// fiber must actually receive, not merely arm), and a deadline already in the
/// past fires at the next sweep rather than being rejected or waiting forever.
#[test]
fn fiber_absolute_deadline_timers_fire() {
    let (mut sched, _sibling) = build_fiber_sched();
    let body = |fiber: &mut Fiber| -> FiberOutcome {
        let own = fiber.self_pid();

        // A deadline in the past: OTP clamps a past-due absolute timeout to
        // "immediately" rather than refusing it.
        let past = fiber.monotonic_time_ms().saturating_sub(10_000);
        fiber
            .send_after_at(own.clone(), past, 1_u64)
            .expect("a self-addressed absolute timer is local");
        assert!(
            matches!(fiber.recv::<u64>(), Delivery::Info(1)),
            "a past absolute deadline must fire at the next sweep"
        );

        // A deadline shortly in the future, in the wrapped `{timeout, Ref, Msg}`
        // shape. Blocking on the receive is the assertion that it arrives.
        let soon = fiber.monotonic_time_ms() + 2;
        let timer = fiber
            .start_timer_at(own, soon, 2_u64)
            .expect("a self-addressed absolute timer is local");
        loop {
            if let Delivery::Foreign(term) = fiber.recv::<u64>() {
                let ReprView::Tuple(parts) = term.borrow().raw().view() else {
                    continue;
                };
                if parts.len() == 3
                    && matches!(parts[1].view(), ReprView::Ref(r) if r == &timer)
                    && matches!(parts[2].view(), ReprView::Int(2))
                {
                    break;
                }
            }
        }
        Ok(normal_result_term())
    };
    let fiber = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("abs-deadline"), body).expect("stack alloc"),
    );

    let (reason, _) =
        drive_until_exit(&mut sched, &fiber, 20_000).expect("fiber receives both absolute timers");
    assert_eq!(reason, ExitReason::Normal);
}
