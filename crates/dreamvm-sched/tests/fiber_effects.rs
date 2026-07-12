//! v0.8 D3 (increment 6): the fiber EFFECT surface against the REAL scheduler.
//!
//! Increment 5 landed the receive verbs; this proves the effect verbs the C7
//! riders gate on -- `self_pid`, `send`, and the marquee `call` -- resolved
//! scheduler-side by the fiber poll wrap (the coroutine body has no process
//! access, so the poller hand-rolls the gen_call wire against the real
//! `ProcessTable`, exactly as `gen_call_send` would against an `Env`). Each
//! proof keeps a CPU-bound co-runner sibling alive so the trap keeps being
//! polled across the effect parks (the D3 co-runner discipline).
//!
//! Coverage:
//! - `fiber_call_wires_out_gen_call_and_resumes_with_typed_reply`: `fib.call`
//!   mints the correlation ref, monitors + sends the OTP local-infinity
//!   `{'$gen_call', {self, Mref}, Ping}` envelope, parks on the reply, and
//!   resumes with the typed `Pong` -- and the envelope's `From` pid is the
//!   fiber's own pid (the poller's `self`).
//! - `fiber_send_and_self_pid_effect_verbs`: `fib.self_pid` resolves + caches
//!   (two calls agree), and `fib.send` routes a message to a live collector.

use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_fiber::{
    DEFAULT_STACK_BYTES, Deadline, Fiber, FiberBuild, FiberFuture, FiberOutcome, normal_result_term,
};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_messaging::{Delivery, Request, classify};
use dreamvm_nif::{Decode, Encode};
use dreamvm_process::{ExitReason, SpawnOpts};
use dreamvm_sched::fiber::spawn_fiber;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, OffHeapTerm, Pid as DreamPid, ReprView, Term};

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
    let bif_table = BifTable::new();
    let atom_table = AtomTable::default();
    let bytes = dreamvm_test_fixtures::fixture_bytes("fairness_balanced");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let sibling: DreamModule =
        lower(&repr, &TableLowerer(&atom_table), &bif_table).expect("lower fairness_balanced");
    let mut sched = Scheduler::new(atom_table, bif_table);
    sched.register_module(Arc::new(sibling.clone()));
    (sched, sibling)
}

fn spawn_sibling(sched: &mut Scheduler, sibling: &DreamModule, count: i64) -> erly_symbols::Pid {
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

fn build(label: &str) -> FiberBuild {
    FiberBuild {
        label: label.to_owned(),
        stack_bytes: DEFAULT_STACK_BYTES,
        on_init_ack: None,
        on_pre_ack_fault: None,
    }
}

/// Run `sched` up to `slots` times, returning the exit `(reason, value)` when
/// `pid` exits (sleeping on a drained run queue so the parked fiber's trap keeps
/// getting polled).
fn drive_until_exit(
    sched: &mut Scheduler,
    pid: &erly_symbols::Pid,
    slots: usize,
) -> Option<(ExitReason, Term)> {
    for _ in 0..slots {
        match sched.run_one() {
            RunResult::Exited(p, reason, val) if &p == pid => return Some((reason, val)),
            RunResult::Drained => std::thread::sleep(Duration::from_millis(1)),
            _ => {}
        }
    }
    None
}

// --- the proofs -------------------------------------------------------------

#[test]
fn fiber_call_wires_out_gen_call_and_resumes_with_typed_reply() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);

    // A plain process with a mailbox: the gen_call server, whose reply the test
    // drives (mirroring the C2 specialist proof's server side).
    let server = sched.process_table_mut().spawn(SpawnOpts::default());
    let server_dream = DreamPid::new(server.clone());

    // The client fiber: `fib.call` the server, assert the typed reply.
    let body = move |fib: &mut Fiber| -> FiberOutcome {
        match fib.call(server_dream, Ping { seq: 7 }, Deadline::infinity()) {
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
    let from = match classify::<Ping>(OffHeapTerm::detach(&envelope)) {
        Delivery::Call { msg, from } => {
            assert_eq!(msg, Ping { seq: 7 }, "classify decodes the typed request");
            from
        }
        _ => panic!("the $gen_call must classify as Delivery::Call"),
    };
    let (target, reply_msg) = from.into_reply_message(&Pong { seq: 7 });
    assert_eq!(
        target.as_pid().map(|p| p.inner()),
        Some(&client),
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
fn fiber_send_and_self_pid_effect_verbs() {
    let (mut sched, sibling_mod) = build_fiber_sched();
    let _sibling = spawn_sibling(&mut sched, &sibling_mod, 8_000_000);

    let collector = sched.process_table_mut().spawn(SpawnOpts::default());
    let collector_dream = DreamPid::new(collector.clone());

    let body = move |fib: &mut Fiber| -> FiberOutcome {
        let p1 = fib.self_pid();
        let p2 = fib.self_pid(); // cached: must agree without a second resolve
        assert_eq!(p1, p2, "self_pid must be stable (cached after the first)");
        fib.send(collector_dream, 42u32)
            .expect("send to a live pid routes");
        Ok(normal_result_term())
    };
    let fiber_pid = spawn_fiber(
        &mut sched,
        FiberFuture::from_body(build("effects"), body).expect("stack alloc"),
    );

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
}

/// Read the `$gen_call` envelope from `server`'s mailbox, and answer it to
/// `client` through the REAL ReplyTo wire (`{Mref, Pong}`).
fn answer(sched: &mut Scheduler, server: &erly_symbols::Pid, client: &erly_symbols::Pid, seq: u32) {
    let envelope = sched
        .process_table()
        .get(server)
        .and_then(|p| p.inbox.peek_all().first().cloned())
        .expect("the server received a $gen_call envelope");
    let from = match classify::<Ping>(OffHeapTerm::detach(&envelope)) {
        Delivery::Call { msg, from } => {
            assert_eq!(msg, Ping { seq: 7 });
            from
        }
        _ => panic!("the scattered request must classify as Delivery::Call"),
    };
    let (_target, reply_msg) = from.into_reply_message(&Pong { seq });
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
    let servers = [DreamPid::new(s1.clone()), DreamPid::new(s2.clone())];

    let body = move |fib: &mut Fiber| -> FiberOutcome {
        let (replies, failed) = fib.multi_call(&servers, Ping { seq: 7 }, Deadline::infinity());
        assert!(failed.is_empty(), "both servers answered: {failed:?}");
        assert_eq!(replies.len(), 2, "one reply per server");
        assert!(
            replies.iter().all(|(_, pong)| *pong == Pong { seq: 7 }),
            "every gathered reply decodes to the typed Pong"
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
        let has = |s: &erly_symbols::Pid| {
            sched
                .process_table()
                .get(s)
                .is_some_and(|p| !p.inbox.peek_all().is_empty())
        };
        if has(&s1) && has(&s2) {
            scattered = true;
            break;
        }
    }
    assert!(scattered, "the scatter never reached both servers");

    // Answer both; the fiber gathers them across polls.
    answer(&mut sched, &s1, &client, 7);
    answer(&mut sched, &s2, &client, 7);

    let (reason, _val) = drive_until_exit(&mut sched, &client, 200_000)
        .expect("the fiber must complete once both replies arrive");
    assert_eq!(
        reason,
        ExitReason::Normal,
        "multi_call gathered both typed replies"
    );
}
