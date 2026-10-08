//! Raw Rust gen_server integration on a running DREAM scheduler.
//!
//! The tests exercise registration, callback dispatch, calls, casts,
//! receive-timeouts, continuations, linked exits, termination, and failure
//! cleanup. Callers send the standard gen_call and gen_cast wire terms and read
//! replies from ordinary process mailboxes.

#![cfg(feature = "beam")]

mod common;

use dreamvm_host_runtime::raw_gen_server::Context as Ctx;

use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::raw_gen_server::{
    Call, CallReply, CastReply, Context, ContinueReply, GenServer, InfoReply, Timeout,
};
use dreamvm_host_runtime::spawn_gen_server;
use dreamvm_process::{ProcessStatus, RegName, SpawnOpts};
use dreamvm_sched::Scheduler;
use dreamvm_term::{AtomIndex, Pid};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, Ref as ErlRef};
use tokio::runtime::Runtime;

const NODE: &str = "dream@127.0.0.1";
const CONTENDED_CALLBACK_TIMEOUT: Duration = Duration::from_secs(60);

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn atom_term(s: &str) -> EtfTerm {
    EtfTerm::Atom(atom(s))
}

/// A multi-thread runtime so the drive task makes progress while the test thread
/// polls `run_one`.
fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

static TERMINATE_REASON_TX: std::sync::Mutex<Option<std::sync::mpsc::Sender<EtfTerm>>> =
    std::sync::Mutex::new(None);
static PORT_COLLISION_INITS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

// ===========================================================================
// The test services (real `erly-genserver-core` GenServer impls).
// ===========================================================================

/// A counter answering `{add, N}` / `get` calls and `reset` / `{set, N}` casts.
struct Counter;

impl GenServer for Counter {
    type State = i64;

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(0)
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        match &call.request {
            EtfTerm::Atom(a) if a.as_str() == "get" => {
                call.reply(EtfTerm::Integer(state as i32), state)
            }
            EtfTerm::Tuple(els)
                if els.len() == 2 && matches!(&els[0], EtfTerm::Atom(a) if a.as_str() == "add") =>
            {
                let n = int_of(&els[1]);
                let next = state + n;
                call.reply(EtfTerm::Integer(next as i32), next)
            }
            _ => call.reply(EtfTerm::Atom(atom("bad_request")), state),
        }
    }

    fn handle_cast(state: Self::State, msg: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        let next = match &msg {
            EtfTerm::Atom(a) if a.as_str() == "reset" => 0,
            EtfTerm::Tuple(els)
                if els.len() == 2 && matches!(&els[0], EtfTerm::Atom(a) if a.as_str() == "set") =>
            {
                int_of(&els[1])
            }
            _ => state,
        };
        CastReply::Continue { state: next }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

struct PortCollisionMustNotInit;

impl GenServer for PortCollisionMustNotInit {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        PORT_COLLISION_INITS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        panic!("a port-held name collision must precede user initialization")
    }

    fn handle_call(state: Self::State, _call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        unreachable!("a rejected root host cannot receive a call with state {state:?}")
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        unreachable!("a rejected root host cannot receive a cast with state {state:?}")
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        unreachable!("a rejected root host cannot receive info with state {state:?}")
    }
}

/// A server that warms up in `handle_continue`: `init` returns fast at 0 and
/// asks to continue; the continue sets the state to 100 before the first call.
struct WarmUp;

impl GenServer for WarmUp {
    type State = i64;

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(0)
    }

    fn init_continue(_state: &Self::State) -> Option<EtfTerm> {
        Some(EtfTerm::Atom(atom("warmup")))
    }

    fn handle_continue(
        state: Self::State,
        msg: EtfTerm,
        _: &mut Ctx<'_>,
    ) -> ContinueReply<Self::State> {
        match &msg {
            EtfTerm::Atom(a) if a.as_str() == "warmup" => {
                ContinueReply::NoReply { state: state + 100 }
            }
            _ => ContinueReply::NoReply { state },
        }
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        call.reply(EtfTerm::Integer(state as i32), state)
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

/// A server whose `start` cast arms a short receive-timeout; the `timeout` info
/// message (fired by the A6 wheel through the push-only substrate timer op) bumps
/// a tick counter. `get` reports it.
struct Ticker;

impl GenServer for Ticker {
    type State = i64;

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(0)
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        call.reply(EtfTerm::Integer(state as i32), state)
    }

    fn handle_cast(state: Self::State, msg: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        match &msg {
            // Arm a 20ms receive-timeout: `{noreply, State, 20}`.
            EtfTerm::Atom(a) if a.as_str() == "start" => CastReply::ContinueTimeout {
                state,
                after_ms: 20,
            },
            _ => CastReply::Continue { state },
        }
    }

    fn handle_info(state: Self::State, msg: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        // The receive-timeout fire is delivered as the bare atom `timeout`.
        match &msg {
            EtfTerm::Atom(a) if a.as_str() == "timeout" => InfoReply::Continue { state: state + 1 },
            _ => InfoReply::Continue { state },
        }
    }
}

/// Queues ordinary messages and explicit timers from one callback. Recording
/// each delivery as a digit makes effect ordering visible to the final call.
struct CallbackEffects;

impl GenServer for CallbackEffects {
    type State = i64;

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(0)
    }

    fn handle_call(
        state: Self::State,
        call: Call,
        _context: &mut Context<'_>,
    ) -> CallReply<Self::State> {
        call.reply(EtfTerm::Integer(state as i32), state)
    }

    fn handle_cast(
        state: Self::State,
        message: EtfTerm,
        context: &mut Context<'_>,
    ) -> CastReply<Self::State> {
        if message == EtfTerm::Atom(atom("arm")) {
            let self_dest = EtfTerm::Pid(context.self_pid().clone());
            context
                .send_self(EtfTerm::Atom(atom("sent")))
                .expect("service VM accepts its own send");
            let cancelled = context
                .start_timer(self_dest.clone(), 0, EtfTerm::Atom(atom("cancelled")))
                .expect("service VM accepts its own timer");
            context
                .cancel_timer(&cancelled)
                .expect("cancellation follows the arm on the same lane");
            context
                .send_after(self_dest, 0, EtfTerm::Atom(atom("bare")))
                .expect("service VM accepts the bare timer");
        }
        CastReply::Continue { state }
    }

    fn handle_info(
        state: Self::State,
        message: EtfTerm,
        _context: &mut Context<'_>,
    ) -> InfoReply<Self::State> {
        let digit = match &message {
            EtfTerm::Atom(name) if name.as_str() == "sent" => 1,
            EtfTerm::Atom(name) if name.as_str() == "bare" => 2,
            EtfTerm::Tuple(elements)
                if elements.len() == 3
                    && matches!(&elements[0], EtfTerm::Atom(name) if name.as_str() == "timeout") =>
            {
                9
            }
            _ => 0,
        };
        InfoReply::Continue {
            state: state * 10 + digit,
        }
    }
}

/// A non-trapping server that reports the reason passed to `terminate`.
struct ExitReasonProbe;

impl GenServer for ExitReasonProbe {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn trap_exit() -> bool {
        false
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        call.reply(EtfTerm::Nil, state)
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }

    fn terminate(reason: EtfTerm, _state: Self::State, _: &mut Ctx<'_>) {
        if let Some(tx) = TERMINATE_REASON_TX.lock().expect("probe lock").take() {
            let _ = tx.send(reason);
        }
    }
}

/// A server that deliberately opts into EXIT messages and counts the ones it
/// receives through `handle_info`.
struct TrappingExitProbe;

impl GenServer for TrappingExitProbe {
    type State = i64;

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(0)
    }

    fn trap_exit() -> bool {
        true
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        call.reply(EtfTerm::Integer(state as i32), state)
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, msg: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        let saw_exit = matches!(
            msg,
            EtfTerm::Tuple(ref els)
                if els.len() == 3
                    && matches!(&els[0], EtfTerm::Atom(a) if a.as_str() == "EXIT")
        );
        InfoReply::Continue {
            state: state + i64::from(saw_exit),
        }
    }
}

fn int_of(t: &EtfTerm) -> i64 {
    match t {
        EtfTerm::SmallInteger(n) => *n as i64,
        EtfTerm::Integer(n) => *n as i64,
        _ => 0,
    }
}

// ===========================================================================
// harness
// ===========================================================================

/// Resolve a registered name to its pid.
fn whereis(sched: &Scheduler, name: &str) -> Pid {
    match sched
        .process_services()
        .whereis_name(&AtomIndex::pack(atom(name), 0, 0))
    {
        Some(RegName::Pid(p)) => p,
        other => panic!("{name} must resolve to a pid, got {other:?}"),
    }
}

/// A fresh caller parked `Waiting` so a reply wakes it.
fn spawn_caller(sched: &mut Scheduler) -> Pid {
    let caller = sched.test_admit_resident(SpawnOpts::default());
    sched
        .test_with_resident_mut_rescheduled(&caller, |process| {
            process.status = ProcessStatus::Waiting;
        })
        .expect("caller remains resident");
    caller
}

/// Enqueue `{'$gen_call', {Caller, Mref}, Request}` into the server's mailbox --
/// the exact wire term `gen_server:call` emits for a local caller.
fn send_gen_call(
    sched: &mut Scheduler,
    server: &Pid,
    caller: &Pid,
    mref: &ErlRef,
    request: EtfTerm,
) {
    let call = EtfTerm::Tuple(vec![
        atom_term("$gen_call"),
        EtfTerm::Tuple(vec![
            EtfTerm::Pid(caller.to_erly()),
            EtfTerm::Reference(mref.clone()),
        ]),
        request,
    ]);
    send_host_message(sched, server, call);
}

/// Enqueue `{'$gen_cast', Msg}` into the server's mailbox (fire-and-forget).
fn send_gen_cast(sched: &mut Scheduler, server: &Pid, msg: EtfTerm) {
    let call = EtfTerm::Tuple(vec![atom_term("$gen_cast"), msg]);
    send_host_message(sched, server, call);
}

// The installed server provides the host attachment; protocol From remains
// the observer caller whose mailbox receives the exact tagged reply.
fn send_host_message(sched: &mut Scheduler, server: &Pid, message: EtfTerm) {
    let source = dreamvm_node_substrate::SelectedHostSendSource::from_etf(
        &message,
        sched.vm_identity_domain(),
    )
    .expect("classify gen_server request in this VM");
    sched
        .host_op_sender()
        .send_selected_host_source(
            server.clone(),
            dreamvm_node_substrate::SendDest::LocalPid(server.clone()),
            source,
        )
        .expect("gen_server request must enqueue into its mailbox");
}

fn send_exit_reason(sched: &mut Scheduler, source_pid: &Pid, target: &Pid, reason: &str) {
    let source = dreamvm_node_substrate::SelectedHostSendSource::from_etf(
        &atom_term(reason),
        sched.vm_identity_domain(),
    )
    .expect("classify exit reason in this VM");
    sched
        .host_op_sender()
        .send_selected_exit_source(source_pid.clone(), target.clone(), source, None)
        .expect("exit reason enters the selected resident signal lane");
}

/// Poll `run_one` until the caller's mailbox holds the `{Mref, Reply}` reply,
/// returning the `Reply` element. `run_one` drives the installed host, drains the
/// reply `HostOp`, and expires timers each slot.
fn poll_for_reply(sched: &mut Scheduler, caller: &Pid, mref: &ErlRef, tries: usize) -> EtfTerm {
    for _ in 0..tries {
        let _ = sched.run_one();
        match sched.test_take_mailbox_message(caller) {
            Ok(Some(message)) => {
                let EtfTerm::Tuple(ref pair) =
                    dreamvm_etf::owned_to_etf(message).expect("project gen_call reply")
                else {
                    panic!("reply must be a tagged pair");
                };
                assert_eq!(pair.len(), 2, "reply must be a tagged pair");
                assert!(
                    matches!(&pair[0], EtfTerm::Reference(reference) if reference == mref),
                    "reply must retain its exact call reference"
                );
                return pair[1].clone();
            }
            Ok(None)
            | Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. },
            )) => {}
            Err(error) => panic!("caller mailbox remains available: {error:?}"),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("reply never reached the caller within {tries} slots");
}

/// A `gen_server:call(server, request)` round trip: returns the integer reply.
fn call_int(sched: &mut Scheduler, server: &Pid, request: EtfTerm, seq: u32) -> i64 {
    let caller = spawn_caller(sched);
    let mref = ErlRef::new(atom(NODE), 0, &[seq, 0, 0]).expect("ref");
    send_gen_call(sched, server, &caller, &mref, request);
    let reply = poll_for_reply(sched, &caller, &mref, 400);
    match reply {
        EtfTerm::SmallInteger(n) => i64::from(n),
        EtfTerm::Integer(n) => i64::from(n),
        other => panic!("expected an integer reply, got {other:?}"),
    }
}

// ===========================================================================
// The proofs.
// ===========================================================================

#[test]
fn gen_server_propagates_link_exits_by_default_and_can_opt_in_to_trapping() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));

    let default_pid =
        spawn_gen_server::<Counter>(&mut sched, atom("default_exit"), EtfTerm::Nil, rt.handle())
            .expect("spawn default-policy server");
    let default_peer = sched.test_admit_resident(SpawnOpts::default());
    assert!(
        sched.test_with_resident_ops(|residents| residents.link(&default_pid, &default_peer)),
        "default-policy server and peer must link"
    );
    send_exit_reason(&mut sched, &default_pid, &default_peer, "peer_failed");

    // Signal delivery marks a hosted server Exiting synchronously, but its
    // Tokio-owned terminate callback queues the final removal. Yield between
    // scheduler slots so this wait covers both halves of that lifecycle.
    let deadline = Instant::now() + Duration::from_secs(1);
    while sched.test_contains_resident(&default_pid) {
        assert!(
            Instant::now() < deadline,
            "OTP gen_servers do not trap exits by default, so an abnormal linked exit must stop the native server; status: {:?}",
            sched.test_with_resident(&default_pid, |process| process.status.clone())
        );
        let _ = sched.run_one();
        std::thread::sleep(Duration::from_millis(1));
    }

    let trapping_pid = spawn_gen_server::<TrappingExitProbe>(
        &mut sched,
        atom("trapping_exit"),
        EtfTerm::Nil,
        rt.handle(),
    )
    .expect("spawn trapping server");
    let trapping_peer = sched.test_admit_resident(SpawnOpts::default());
    assert!(
        sched.test_with_resident_ops(|residents| residents.link(&trapping_pid, &trapping_peer)),
        "trapping server and peer must link"
    );
    send_exit_reason(&mut sched, &trapping_pid, &trapping_peer, "peer_failed");

    let deadline = Instant::now() + Duration::from_secs(1);
    // The original exit targets the linked peer. Its terminal progression
    // publishes the server's EXIT; an empty server signal queue before that
    // progression does not establish that handle_info has run.
    while sched.test_contains_resident(&trapping_peer) {
        assert!(
            Instant::now() < deadline,
            "linked peer did not complete its original exit"
        );
        let _ = sched.run_one();
        std::thread::sleep(Duration::from_millis(1));
    }
    while sched
        .test_with_resident(&trapping_pid, |process| process.has_pending_signals())
        .expect("trapping process survives its linked exit")
    {
        assert!(
            Instant::now() < deadline,
            "trapping process did not handle its linked exit signal"
        );
        let _ = sched.run_one();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(
        call_int(&mut sched, &trapping_pid, atom_term("get"), 50),
        1,
        "an explicit trap_exit opt-in must convert the linked exit into an EXIT message for handle_info"
    );
    assert!(
        sched.test_contains_resident(&trapping_pid),
        "the explicit trapping server must survive the linked exit"
    );
}

#[test]
fn non_trapping_server_terminate_receives_the_exact_vm_exit_reason() {
    let (reason_tx, reason_rx) = std::sync::mpsc::channel();
    *TERMINATE_REASON_TX.lock().expect("probe lock") = Some(reason_tx);

    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let pid = spawn_gen_server::<ExitReasonProbe>(
        &mut sched,
        atom("exit_reason_probe"),
        EtfTerm::Nil,
        rt.handle(),
    )
    .expect("spawn exit-reason probe");
    send_exit_reason(&mut sched, &pid, &pid, "vm_fault");

    for _ in 0..200 {
        let _ = sched.run_one();
        if !sched.test_contains_resident(&pid) {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        !sched.test_contains_resident(&pid),
        "the non-trapping server must die from the EXIT signal; status: {:?}",
        sched.test_with_resident(&pid, |process| process.status.clone())
    );

    // Releasing the scheduler closes any remaining host sender. The callback
    // must already have received the VM's terminal event, not infer `shutdown`
    // from this ordinary channel closure.
    drop(sched);
    drop(pid);
    assert_eq!(
        reason_rx
            .recv_timeout(CONTENDED_CALLBACK_TIMEOUT)
            .expect("terminate called"),
        EtfTerm::Atom(atom("vm_fault"))
    );

    let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel();
    *TERMINATE_REASON_TX.lock().expect("probe lock") = Some(shutdown_tx);
    let mut shutdown_sched =
        common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    spawn_gen_server::<ExitReasonProbe>(
        &mut shutdown_sched,
        atom("shutdown_probe"),
        EtfTerm::Nil,
        rt.handle(),
    )
    .expect("spawn shutdown probe");
    drop(shutdown_sched);
    assert_eq!(
        shutdown_rx
            .recv_timeout(CONTENDED_CALLBACK_TIMEOUT)
            .expect("shutdown terminate called"),
        EtfTerm::Atom(atom("shutdown")),
        "ordinary scheduler teardown must retain the channel-close shutdown fallback"
    );
    drop(rt);
}

#[test]
fn call_and_cast_reach_a_supervised_rust_gen_server() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));

    let pid = spawn_gen_server::<Counter>(&mut sched, atom("counter"), EtfTerm::Nil, rt.handle())
        .expect("spawn counter");
    assert_eq!(
        pid,
        whereis(&sched, "counter"),
        "the service is registered before start returns"
    );

    // call: {add, 5} -> 5, {add, 7} -> 12, get -> 12.
    assert_eq!(
        call_int(
            &mut sched,
            &pid,
            EtfTerm::Tuple(vec![atom_term("add"), EtfTerm::SmallInteger(5)]),
            1,
        ),
        5
    );
    assert_eq!(
        call_int(
            &mut sched,
            &pid,
            EtfTerm::Tuple(vec![atom_term("add"), EtfTerm::SmallInteger(7)]),
            2,
        ),
        12
    );
    assert_eq!(call_int(&mut sched, &pid, atom_term("get"), 3), 12);

    // cast: {set, 100} then reset -> 0, observed by a follow-up call.
    send_gen_cast(
        &mut sched,
        &pid,
        EtfTerm::Tuple(vec![atom_term("set"), EtfTerm::SmallInteger(100)]),
    );
    // Drive a few slots so the cast is processed before the observing call.
    for _ in 0..20 {
        let _ = sched.run_one();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        call_int(&mut sched, &pid, atom_term("get"), 4),
        100,
        "a cast must mutate the server state observed by a later call"
    );

    send_gen_cast(&mut sched, &pid, atom_term("reset"));
    for _ in 0..20 {
        let _ = sched.run_one();
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        call_int(&mut sched, &pid, atom_term("get"), 5),
        0,
        "reset cast must zero the state"
    );

    drop(rt);
}

#[test]
fn init_continue_warms_up_before_the_first_call() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));

    let pid = spawn_gen_server::<WarmUp>(&mut sched, atom("warm"), EtfTerm::Nil, rt.handle())
        .expect("spawn warm");

    // init returned fast at 0 and asked to continue; the continue set the state
    // to 100 BEFORE this first call is handled -- the init-returns-fast contract.
    assert_eq!(
        call_int(&mut sched, &pid, atom_term("get"), 1),
        100,
        "handle_continue must have warmed the state to 100 before the first call"
    );

    drop(rt);
}

#[test]
fn receive_timeout_fires_through_the_substrate_timer_op() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));

    let pid = spawn_gen_server::<Ticker>(&mut sched, atom("ticker"), EtfTerm::Nil, rt.handle())
        .expect("spawn ticker");

    assert_eq!(call_int(&mut sched, &pid, atom_term("get"), 1), 0);

    // Cast `start`: the server returns `{noreply, State, 20}`, arming a 20ms
    // receive-timeout through DreamSubstrateTx::start_timer -> the A6 wheel. The
    // fire delivers the atom `timeout` to handle_info, bumping the tick.
    //
    // The receive-timeout is cancelled by ANY other message (OTP `decode_msg`),
    // so after casting `start` the test must stay QUIET -- drive `run_one` (which
    // expires the wheel + forwards the fire) WITHOUT sending any gen_call, then
    // observe once. A gen_call sent during the wait would cancel the timeout.
    send_gen_cast(&mut sched, &pid, atom_term("start"));
    for _ in 0..60 {
        let _ = sched.run_one();
        std::thread::sleep(Duration::from_millis(3));
    }

    let ticks = call_int(&mut sched, &pid, atom_term("get"), 2);
    assert!(
        ticks >= 1,
        "the receive-timeout must fire once during the quiet period and deliver \
         `timeout` to handle_info (got {ticks})"
    );

    drop(rt);
}

#[test]
fn callback_effects_keep_vm_order_without_blocking_for_timer_acknowledgements() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let pid = spawn_gen_server::<CallbackEffects>(
        &mut sched,
        atom("callback_effects"),
        EtfTerm::Nil,
        rt.handle(),
    )
    .expect("spawn callback effect probe");

    send_gen_cast(&mut sched, &pid, atom_term("arm"));
    for _ in 0..60 {
        let _ = sched.run_one();
        std::thread::sleep(Duration::from_millis(2));
    }

    assert_eq!(
        call_int(&mut sched, &pid, atom_term("get"), 61),
        12,
        "the immediate self-send must arrive before the later timer, while the arm followed by cancellation must not fire"
    );
}

#[test]
fn init_failure_tears_down_and_frees_the_name() {
    // A server whose init always fails: spawn_gen_server must return InitFailed,
    // unregister the name, and free the slot (OTP gen_server:init_it/6).
    struct Boom;
    impl GenServer for Boom {
        type State = ();
        fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
            Err(EtfTerm::Atom(atom("nope")))
        }
        fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
            call.reply(EtfTerm::Nil, state)
        }
        fn handle_cast(state: Self::State, _m: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
            CastReply::Continue { state }
        }
        fn handle_info(state: Self::State, _m: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
            InfoReply::Continue { state }
        }
    }

    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let err = spawn_gen_server::<Boom>(&mut sched, atom("boom"), EtfTerm::Nil, rt.handle());
    assert!(
        matches!(
            err,
            Err(erly_genserver_core::GenServerError::InitFailed { .. })
        ),
        "init failure must return InitFailed"
    );
    assert!(
        sched
            .process_services()
            .whereis_name(&AtomIndex::pack(atom("boom"), 0, 0))
            .is_none(),
        "a failed init must unregister the name (no leaked binding)"
    );
    drop(rt);
}

#[test]
fn trap_exit_panic_does_not_allocate_a_process_slot() {
    struct TrapExitPanics;
    impl GenServer for TrapExitPanics {
        type State = ();

        fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
            Ok(())
        }

        fn trap_exit() -> bool {
            panic!("trap_exit failed")
        }

        fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
            call.reply(EtfTerm::Nil, state)
        }

        fn handle_cast(state: Self::State, _m: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
            CastReply::Continue { state }
        }

        fn handle_info(state: Self::State, _m: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
            InfoReply::Continue { state }
        }
    }

    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let slots_before = sched.test_resident_count();

    let result = spawn_gen_server::<TrapExitPanics>(
        &mut sched,
        atom("trap_exit_panics"),
        EtfTerm::Nil,
        rt.handle(),
    );

    assert!(
        matches!(
            &result,
            Err(erly_genserver_core::GenServerError::InitFailed { .. })
        ),
        "a trap_exit panic must become an init failure, got {result:?}"
    );
    assert_eq!(
        sched.test_resident_count(),
        slots_before,
        "trap_exit runs before process allocation, so its panic cannot leak a slot"
    );
    assert!(
        sched
            .process_services()
            .whereis_name(&AtomIndex::pack(atom("trap_exit_panics"), 0, 0))
            .is_none(),
        "a trap_exit panic must not register the requested name"
    );

    drop(rt);
}

#[test]
fn init_timeout_panic_cleans_up_and_the_name_can_be_reused() {
    struct InitTimeoutPanics;
    impl GenServer for InitTimeoutPanics {
        type State = ();

        fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
            Ok(())
        }

        fn init_timeout(_state: &Self::State) -> Timeout {
            panic!("init_timeout failed")
        }

        fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
            call.reply(EtfTerm::Nil, state)
        }

        fn handle_cast(state: Self::State, _m: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
            CastReply::Continue { state }
        }

        fn handle_info(state: Self::State, _m: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
            InfoReply::Continue { state }
        }
    }

    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let slots_before = sched.test_resident_count();

    let result = spawn_gen_server::<InitTimeoutPanics>(
        &mut sched,
        atom("startup_retry"),
        EtfTerm::Nil,
        rt.handle(),
    );

    assert!(
        matches!(
            &result,
            Err(erly_genserver_core::GenServerError::InitFailed { .. })
        ),
        "an init_timeout panic must become an init failure, got {result:?}"
    );
    assert_eq!(
        sched.test_resident_count(),
        slots_before,
        "an init_timeout panic after registration must free the process slot"
    );
    assert!(
        sched
            .process_services()
            .whereis_name(&AtomIndex::pack(atom("startup_retry"), 0, 0))
            .is_none(),
        "an init_timeout panic must unregister the name"
    );

    let retry =
        spawn_gen_server::<Counter>(&mut sched, atom("startup_retry"), EtfTerm::Nil, rt.handle())
            .expect("the cleaned-up name can be reused");
    assert_eq!(retry, whereis(&sched, "startup_retry"));
    assert_eq!(
        sched.test_resident_count(),
        slots_before + 1,
        "only the successful retry should occupy a process slot"
    );

    drop(rt);
}

#[test]
fn init_continue_panic_cleans_up_and_the_name_can_be_reused() {
    struct InitContinuePanics;
    impl GenServer for InitContinuePanics {
        type State = ();

        fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
            Ok(())
        }

        fn init_continue(_state: &Self::State) -> Option<EtfTerm> {
            panic!("init_continue failed")
        }

        fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
            call.reply(EtfTerm::Nil, state)
        }

        fn handle_cast(state: Self::State, _m: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
            CastReply::Continue { state }
        }

        fn handle_info(state: Self::State, _m: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
            InfoReply::Continue { state }
        }
    }

    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let slots_before = sched.test_resident_count();

    let result = spawn_gen_server::<InitContinuePanics>(
        &mut sched,
        atom("continue_retry"),
        EtfTerm::Nil,
        rt.handle(),
    );

    assert!(
        matches!(
            &result,
            Err(erly_genserver_core::GenServerError::InitFailed { .. })
        ),
        "an init_continue panic must become an init failure, got {result:?}"
    );
    assert_eq!(
        sched.test_resident_count(),
        slots_before,
        "an init_continue panic after registration must free the process slot"
    );
    assert!(
        sched
            .process_services()
            .whereis_name(&AtomIndex::pack(atom("continue_retry"), 0, 0))
            .is_none(),
        "an init_continue panic must unregister the name"
    );

    let retry = spawn_gen_server::<Counter>(
        &mut sched,
        atom("continue_retry"),
        EtfTerm::Nil,
        rt.handle(),
    )
    .expect("the cleaned-up name can be reused");
    assert_eq!(retry, whereis(&sched, "continue_retry"));
    assert_eq!(
        sched.test_resident_count(),
        slots_before + 1,
        "only the successful retry should occupy a process slot"
    );

    drop(rt);
}

/// The init receive-timeout leg: a server that returns `{ok, State, Timeout}`
/// from init (via `init_timeout`) fires `timeout` to handle_info before any
/// message.
#[test]
fn init_timeout_fires_without_any_message() {
    struct InitTicker;
    impl GenServer for InitTicker {
        type State = i64;
        fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
            Ok(0)
        }
        fn init_timeout(_state: &Self::State) -> Timeout {
            Timeout::After { after_ms: 15 }
        }
        fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
            call.reply(EtfTerm::Integer(state as i32), state)
        }
        fn handle_cast(state: Self::State, _m: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
            CastReply::Continue { state }
        }
        fn handle_info(
            state: Self::State,
            msg: EtfTerm,
            _: &mut Ctx<'_>,
        ) -> InfoReply<Self::State> {
            match &msg {
                EtfTerm::Atom(a) if a.as_str() == "timeout" => {
                    InfoReply::Continue { state: state + 1 }
                }
                _ => InfoReply::Continue { state },
            }
        }
    }

    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let pid =
        spawn_gen_server::<InitTicker>(&mut sched, atom("init_ticker"), EtfTerm::Nil, rt.handle())
            .expect("spawn");
    // Stay quiet so the init receive-timeout (15ms) is not cancelled by a call.
    for _ in 0..60 {
        let _ = sched.run_one();
        std::thread::sleep(Duration::from_millis(3));
    }
    let ticks = call_int(&mut sched, &pid, atom_term("get"), 1);
    assert!(
        ticks >= 1,
        "the init timeout must fire `timeout` to handle_info (got {ticks})"
    );
    drop(rt);
}

/// E3 native `process_info` contract: a real supervised gen_server home carries
/// the native identity `initial_call = {dreamvm_native, gen_server, 0}`, stamped
/// during private root-host preparation. This is what makes
/// `process_info(Pid, initial_call)`
/// answer the native identity through the ordinary layer-6 arm (which reads
/// `Process::initial_call`) instead of the `undefined` a native pid returned
/// before. Recon and observer_cli therefore see the type identity, not a blank.
#[test]
fn a_gen_server_home_carries_the_native_initial_call() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));

    let pid = spawn_gen_server::<Counter>(&mut sched, atom("ident"), EtfTerm::Nil, rt.handle())
        .expect("spawn counter");

    let initial = sched
        .test_with_resident(&pid, |process| process.initial_call.clone())
        .expect("the spawned gen_server is in the table")
        .expect("a native gen_server home has a stamped initial_call, not None");

    let (m, f, a) = initial;
    assert_eq!(
        m.atom().as_str(),
        "dreamvm_native",
        "the native identity module is the reserved dreamvm_native atom"
    );
    assert_eq!(
        f.atom().as_str(),
        "gen_server",
        "the type name identifies the native home kind"
    );
    assert_eq!(a, 0, "the native identity MFA is arity 0 (a valid arity())");

    drop(rt);
}

#[test]
fn a_name_collision_fails_the_start_with_already_started() {
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));

    let first = spawn_gen_server::<Counter>(&mut sched, atom("taken"), EtfTerm::Nil, rt.handle())
        .expect("first start");

    // OTP: gen:init_it registers and acks {error, {already_started, Pid}}
    // without running init. The FIRST server must keep its registration --
    // a silently unregistered second server would let callers-by-name reach
    // the old process while holding the new pid.
    let second = spawn_gen_server::<Counter>(&mut sched, atom("taken"), EtfTerm::Nil, rt.handle());
    match second {
        Err(erly_genserver_core::GenServerError::InitFailed { reason }) => {
            let erly_etf::Term::Tuple(parts) = &reason else {
                panic!("expected {{already_started, Pid}}, got {reason:?}");
            };
            assert!(
                matches!(&parts[0], erly_etf::Term::Atom(a) if a.as_str() == "already_started"),
                "reason must be already_started-tagged, got {reason:?}"
            );
            assert!(
                matches!(&parts[1], erly_etf::Term::Pid(p) if *p == first.to_erly()),
                "the reason must name the FIRST holder, got {reason:?}"
            );
        }
        other => panic!("expected InitFailed(already_started), got {other:?}"),
    }
    assert_eq!(
        first,
        whereis(&sched, "taken"),
        "the first server keeps its registration"
    );
    drop(rt);
}

#[test]
fn a_port_name_collision_reports_undefined_before_init() {
    PORT_COLLISION_INITS.store(0, std::sync::atomic::Ordering::SeqCst);
    let rt = runtime();
    let mut sched = common::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE));
    let name = atom("port_taken");
    let name_idx = AtomIndex::pack(name.clone(), 0, 0);
    let port = sched
        .vm_identity_domain()
        .mint_port(19)
        .expect("mint local port fixture");
    sched
        .test_with_resident_ops(|residents| residents.register_port(name_idx.clone(), port.clone()))
        .expect("register port fixture");
    let baseline = sched.test_resident_count();

    let result =
        spawn_gen_server::<PortCollisionMustNotInit>(&mut sched, name, EtfTerm::Nil, rt.handle());
    match result {
        Err(erly_genserver_core::GenServerError::InitFailed { reason }) => {
            let EtfTerm::Tuple(parts) = &reason else {
                panic!("expected {{already_started, undefined}}, got {reason:?}");
            };
            assert!(matches!(&parts[0], EtfTerm::Atom(tag) if tag.as_str() == "already_started"));
            assert!(matches!(&parts[1], EtfTerm::Atom(owner) if owner.as_str() == "undefined"));
        }
        other => panic!("expected InitFailed(already_started), got {other:?}"),
    }

    assert_eq!(
        PORT_COLLISION_INITS.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert_eq!(sched.test_resident_count(), baseline);
    assert_eq!(
        sched.process_services().whereis_name(&name_idx),
        Some(RegName::Port(port)),
        "the original port keeps its registration"
    );
    drop(rt);
}
