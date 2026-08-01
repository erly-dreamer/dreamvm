use crate::raw_gen_server::Context as Ctx;

#[cfg(feature = "beam")]
use std::sync::Arc;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::raw_gen_server::{Call, CallReply, CastReply, GenServer, InfoReply, ReplyTo};
#[cfg(feature = "beam")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "beam")]
use dreamvm_bif_erlang::BifTable;
#[cfg(feature = "beam")]
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_messaging::Request;
#[cfg(feature = "beam")]
use dreamvm_nif::OwnedTerm;
use dreamvm_nif::{Decode, Encode};
use dreamvm_sched::Scheduler;
#[cfg(feature = "beam")]
use dreamvm_term::AtomIndex;
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

use super::{RuntimeCancellationState, SchedulerRuntime};
use crate::{CallError, NodeDest, ProcessSpec, WaitError, spawn_gen_server};

#[cfg(feature = "beam")]
const NODE_PREFIX: &str = "cancel";
fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid atom")
}

#[cfg(feature = "beam")]
struct TableLowerer<'a>(&'a AtomTable);

#[cfg(feature = "beam")]
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table capacity")
    }
}

#[cfg(feature = "beam")]
fn scheduler_with_eval_probe() -> Scheduler {
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("node_eval_probe");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse probe beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(scheduler.atom_table()),
        &BifTable::new(),
    )
    .expect("lower probe beam");
    scheduler.register_module(Arc::new(module));
    scheduler
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[cfg(feature = "beam")]
async fn dropping_pending_owned_term_eval_reclaims_its_alias_and_runner() {
    let vm =
        SchedulerRuntime::spawn(scheduler_with_eval_probe()).expect("scheduler runtime starts");
    let node = vm.node().clone();
    let baseline = vm.quiesce_state().expect("scheduler running");

    let mut eval = Box::pin(node.eval_terms(
        "node_eval_probe",
        "stuck",
        Vec::<OwnedTerm>::new(),
        Duration::from_secs(60),
    ));
    assert!(
        futures_util::poll!(eval.as_mut()).is_pending(),
        "the real stuck MFA must leave Node::eval_terms pending"
    );
    assert_eq!(
        vm.quiesce_state(),
        Some(RuntimeCancellationState {
            eval_pending: baseline.eval_pending,
            channel_aliases: baseline.channel_aliases + 1,
            eval_runners: baseline.eval_runners + 1,
        }),
        "the accepted eval owns one live reply alias and one real runner"
    );

    drop(eval);
    assert_eq!(
        vm.quiesce_state(),
        Some(baseline),
        "dropping the future must queue observable alias and runner cleanup"
    );

    drop(vm);
}

static DEFERRED_CALL: OnceLock<Mutex<Option<std::sync::mpsc::SyncSender<ReplyTo>>>> =
    OnceLock::new();

struct DeferredServer;

impl GenServer for DeferredServer {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        DEFERRED_CALL
            .get_or_init(|| Mutex::new(None))
            .lock()
            .expect("deferred-call sender poisoned")
            .as_ref()
            .expect("test installed deferred-call sender")
            .send(call.reply_to)
            .expect("test receives deferred reply capability");
        CallReply::Defer { state }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

#[derive(Clone, Encode, Decode, Request)]
#[term(tuple)]
#[reply(i64)]
struct Hold;

static BLOCKING_MULTI_CALL: OnceLock<Mutex<Option<std::sync::mpsc::Sender<ReplyTo>>>> =
    OnceLock::new();
static ORDERED_MULTI_CALL: OnceLock<Mutex<Option<std::sync::mpsc::Sender<ReplyTo>>>> =
    OnceLock::new();
static ORDERED_IMMEDIATE: OnceLock<Mutex<Option<std::sync::mpsc::Sender<()>>>> = OnceLock::new();
static SHUTDOWN_MULTI_CALL: OnceLock<Mutex<Option<std::sync::mpsc::Sender<ReplyTo>>>> =
    OnceLock::new();
static SHUTDOWN_CALL: OnceLock<Mutex<Option<std::sync::mpsc::Sender<ReplyTo>>>> = OnceLock::new();

struct BlockingDeferredServer;

impl GenServer for BlockingDeferredServer {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        BLOCKING_MULTI_CALL
            .get_or_init(|| Mutex::new(None))
            .lock()
            .expect("blocking multi-call sender poisoned")
            .as_ref()
            .expect("test installed blocking multi-call sender")
            .send(call.reply_to)
            .expect("test receives blocking multi-call reply capability");
        CallReply::Defer { state }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

struct ShutdownDeferredServer;

impl GenServer for ShutdownDeferredServer {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        SHUTDOWN_CALL
            .get_or_init(|| Mutex::new(None))
            .lock()
            .expect("shutdown-call sender poisoned")
            .as_ref()
            .expect("test installed shutdown-call sender")
            .send(call.reply_to)
            .expect("test receives shutdown-call reply capability");
        CallReply::Defer { state }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

struct OrderedDeferredServer;

impl GenServer for OrderedDeferredServer {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        ORDERED_MULTI_CALL
            .get_or_init(|| Mutex::new(None))
            .lock()
            .expect("ordered multi-call sender poisoned")
            .as_ref()
            .expect("test installed ordered multi-call sender")
            .send(call.reply_to)
            .expect("test receives ordered deferred reply capability");
        CallReply::Defer { state }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

struct OrderedImmediateServer;

impl GenServer for OrderedImmediateServer {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        ORDERED_IMMEDIATE
            .get_or_init(|| Mutex::new(None))
            .lock()
            .expect("ordered immediate sender poisoned")
            .as_ref()
            .expect("test installed ordered immediate sender")
            .send(())
            .expect("test observes immediate completion");
        call.reply(EtfTerm::Integer(7), state)
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

struct ShutdownMultiCallServer;

impl GenServer for ShutdownMultiCallServer {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        SHUTDOWN_MULTI_CALL
            .get_or_init(|| Mutex::new(None))
            .lock()
            .expect("shutdown multi-call sender poisoned")
            .as_ref()
            .expect("test installed shutdown multi-call sender")
            .send(call.reply_to)
            .expect("test receives shutdown multi-call reply capability");
        CallReply::Defer { state }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

struct ImmediateServer;

impl GenServer for ImmediateServer {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        call.reply(EtfTerm::Integer(7), state)
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

struct ExitWithoutReply;

impl GenServer for ExitWithoutReply {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, _call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        CallReply::StopNoReply {
            reason: EtfTerm::Tuple(vec![
                EtfTerm::Atom(atom("server_crash")),
                EtfTerm::Integer(42),
            ]),
            state,
        }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

struct ReplyThenExit;

impl GenServer for ReplyThenExit {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, call: Call, _: &mut Ctx<'_>) -> CallReply<Self::State> {
        call.stop(EtfTerm::Integer(7), EtfTerm::Atom(atom("normal")), state)
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm, _: &mut Ctx<'_>) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

fn scheduler() -> Scheduler {
    #[cfg(feature = "beam")]
    {
        super::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE_PREFIX))
    }
    #[cfg(not(feature = "beam"))]
    {
        Scheduler::new()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_pending_process_wait_reclaims_its_alias_and_monitor() {
    let vm = SchedulerRuntime::spawn_with_handle(scheduler(), tokio::runtime::Handle::current())
        .expect("scheduler runtime starts");
    let process = vm
        .node()
        .spawn_process(ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            let _ = ctx.recv::<Atom>().await;
            Ok(())
        }))
        .await
        .expect("spawn wait target");
    let baseline = vm.quiesce_state().expect("scheduler running");

    let mut wait = Box::pin(process.wait());
    assert!(
        futures_util::poll!(wait.as_mut()).is_pending(),
        "a live process leaves its monitor wait pending"
    );
    assert_eq!(
        vm.quiesce_state(),
        Some(RuntimeCancellationState {
            eval_pending: baseline.eval_pending,
            channel_aliases: baseline.channel_aliases + 1,
            eval_runners: baseline.eval_runners,
        }),
        "the accepted wait owns one monitored channel alias"
    );

    drop(wait);
    assert_eq!(
        vm.quiesce_state(),
        Some(baseline),
        "dropping the wait removes its alias and target subscription"
    );

    process
        .send(atom("stop"))
        .await
        .expect("release wait target");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blocking_process_wait_timeout_reclaims_its_alias_and_monitor() {
    let vm = SchedulerRuntime::spawn_with_handle(scheduler(), tokio::runtime::Handle::current())
        .expect("scheduler runtime starts");
    let process = vm
        .node()
        .spawn_process(ProcessSpec::async_task(|mut ctx| async move {
            ctx.ready();
            let _ = ctx.recv::<Atom>().await;
            Ok(())
        }))
        .await
        .expect("spawn wait target");
    let baseline = vm.quiesce_state().expect("scheduler running");

    assert!(matches!(
        process.wait_timeout_blocking(Duration::from_millis(20)),
        Err(WaitError::Timeout)
    ));
    assert_eq!(
        vm.quiesce_state(),
        Some(baseline),
        "the timeout must remove its alias and target subscription"
    );

    process
        .send(atom("stop"))
        .await
        .expect("release wait target");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn absent_local_call_reports_noproc_without_consuming_the_deadline() {
    let vm = SchedulerRuntime::spawn_with_handle(scheduler(), tokio::runtime::Handle::current())
        .expect("scheduler runtime starts");
    let baseline = vm.quiesce_state().expect("scheduler running");
    let started = std::time::Instant::now();

    let result: Result<i64, CallError> = vm
        .node()
        .call(atom("absent_server"), Hold, Duration::from_secs(5))
        .await;

    let Err(CallError::ServerDown(reason)) = result else {
        panic!("absent server must report ServerDown(noproc), got {result:?}");
    };
    assert_eq!(
        reason.decode::<Atom>().expect("atom reason").as_str(),
        "noproc"
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(vm.quiesce_state(), Some(baseline));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_exit_completes_call_with_the_exact_reason() {
    let mut scheduler = scheduler();
    let pid = spawn_gen_server::<ExitWithoutReply>(
        &mut scheduler,
        atom("exit_without_reply"),
        EtfTerm::Nil,
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn exiting server");
    let vm = SchedulerRuntime::spawn_with_handle(scheduler, tokio::runtime::Handle::current())
        .expect("scheduler runtime starts");
    let baseline = vm.quiesce_state().expect("scheduler running");
    let handle = vm.node().scope_identity(pid);

    let result: Result<i64, CallError> = vm
        .node()
        .call(atom("exit_without_reply"), Hold, Duration::from_secs(5))
        .await;

    let Err(CallError::ServerDown(reason)) = result else {
        panic!("server exit must complete the call, got {result:?}");
    };
    assert_eq!(
        reason.decode::<(Atom, i64)>().expect("tuple reason"),
        (atom("server_crash"), 42)
    );
    assert_eq!(vm.quiesce_state(), Some(baseline));

    let absent_pid: Result<i64, CallError> = handle.call(Hold, Duration::from_secs(5)).await;
    let Err(CallError::ServerDown(reason)) = absent_pid else {
        panic!("an exited pid must report ServerDown(noproc), got {absent_pid:?}");
    };
    assert_eq!(
        reason.decode::<Atom>().expect("atom reason").as_str(),
        "noproc"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reply_wins_when_the_server_exits_after_sending_it() {
    let mut scheduler = scheduler();
    let pid = spawn_gen_server::<ReplyThenExit>(
        &mut scheduler,
        atom("reply_then_exit"),
        EtfTerm::Nil,
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn reply-then-exit server");
    let vm = SchedulerRuntime::spawn_with_handle(scheduler, tokio::runtime::Handle::current())
        .expect("scheduler runtime starts");
    let baseline = vm.quiesce_state().expect("scheduler running");

    let reply: i64 = vm
        .node()
        .call(atom("reply_then_exit"), Hold, Duration::from_secs(5))
        .await
        .expect("reply must beat the later DOWN");

    assert_eq!(reply, 7);
    assert_eq!(vm.quiesce_state(), Some(baseline));

    let after_exit: Result<i64, CallError> = vm
        .node()
        .scope_identity(pid)
        .call(Hold, Duration::from_secs(5))
        .await;
    let Err(CallError::ServerDown(reason)) = after_exit else {
        panic!("the normal self-exit must reclaim the server, got {after_exit:?}");
    };
    assert_eq!(
        reason.decode::<Atom>().expect("atom reason").as_str(),
        "noproc"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vm_shutdown_closes_a_pending_monitored_call() {
    let (envelope_tx, envelope_rx) = std::sync::mpsc::channel();
    *SHUTDOWN_CALL
        .get_or_init(|| Mutex::new(None))
        .lock()
        .expect("shutdown-call sender poisoned") = Some(envelope_tx);
    let mut scheduler = scheduler();
    spawn_gen_server::<ShutdownDeferredServer>(
        &mut scheduler,
        atom("shutdown_deferred"),
        EtfTerm::Nil,
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn shutdown-deferred server");
    let vm = SchedulerRuntime::spawn_with_handle(scheduler, tokio::runtime::Handle::current())
        .expect("scheduler runtime starts");
    let node = vm.node().clone();
    let mut call = Box::pin(node.call(atom("shutdown_deferred"), Hold, Duration::from_secs(60)));
    assert!(futures_util::poll!(call.as_mut()).is_pending());
    envelope_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("server observed pending call");

    drop(vm);
    assert!(matches!(call.await, Err(CallError::VmStopped)));

    *SHUTDOWN_CALL
        .get()
        .expect("shutdown sender cell initialized")
        .lock()
        .expect("shutdown-call sender poisoned") = None;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blocking_multi_call_timeout_reclaims_pending_alias_and_drops_late_reply() {
    let (envelope_tx, envelope_rx) = std::sync::mpsc::channel();
    *BLOCKING_MULTI_CALL
        .get_or_init(|| Mutex::new(None))
        .lock()
        .expect("blocking multi-call sender poisoned") = Some(envelope_tx);

    #[cfg(feature = "beam")]
    let mut scheduler =
        super::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE_PREFIX));
    #[cfg(not(feature = "beam"))]
    let mut scheduler = Scheduler::new();
    spawn_gen_server::<BlockingDeferredServer>(
        &mut scheduler,
        atom("blocking_deferred"),
        EtfTerm::Nil,
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn deferred server");
    spawn_gen_server::<ImmediateServer>(
        &mut scheduler,
        atom("immediate"),
        EtfTerm::Nil,
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn immediate server");
    let vm = SchedulerRuntime::spawn_with_handle(scheduler, tokio::runtime::Handle::current())
        .expect("scheduler runtime starts");
    let baseline = vm.quiesce_state().expect("scheduler running");
    let node = vm.node().clone();

    let outcomes = tokio::task::spawn_blocking(move || {
        node.multi_call_blocking::<Hold>(
            vec![
                NodeDest::local_name(atom("blocking_deferred")),
                NodeDest::local_name(atom("immediate")),
            ],
            Hold,
            Duration::from_millis(250),
        )
    })
    .await
    .expect("blocking multi-call task");

    assert_eq!(outcomes.len(), 2);
    assert_eq!(
        outcomes[0].destination().as_local_name().map(Atom::as_str),
        Some("blocking_deferred")
    );
    assert!(matches!(outcomes[0].result(), Err(CallError::Timeout)));
    assert_eq!(
        outcomes[1].destination().as_local_name().map(Atom::as_str),
        Some("immediate")
    );
    assert!(matches!(outcomes[1].result(), Ok(reply) if *reply == 7));

    let reply_to = envelope_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("deferred server observed the call");
    assert_eq!(
        vm.quiesce_state(),
        Some(baseline),
        "timeout must reclaim the pending sender and registered reply alias"
    );

    reply_to
        .reply(EtfTerm::Integer(42))
        .expect("queue deliberately late reply");
    assert!(vm.quiesce(), "scheduler accepts the late reply fence");
    assert_eq!(
        vm.quiesce_state(),
        Some(baseline),
        "a late reply to the timed-out alias must remain discarded"
    );

    *BLOCKING_MULTI_CALL
        .get()
        .expect("blocking multi-call sender initialized")
        .lock()
        .expect("blocking multi-call sender poisoned") = None;
    drop(vm);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blocking_multi_call_preserves_input_order_after_out_of_order_replies() {
    let (deferred_tx, deferred_rx) = std::sync::mpsc::channel();
    *ORDERED_MULTI_CALL
        .get_or_init(|| Mutex::new(None))
        .lock()
        .expect("ordered multi-call sender poisoned") = Some(deferred_tx);
    let (immediate_tx, immediate_rx) = std::sync::mpsc::channel();
    *ORDERED_IMMEDIATE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .expect("ordered immediate sender poisoned") = Some(immediate_tx);

    #[cfg(feature = "beam")]
    let mut scheduler =
        super::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE_PREFIX));
    #[cfg(not(feature = "beam"))]
    let mut scheduler = Scheduler::new();
    spawn_gen_server::<OrderedDeferredServer>(
        &mut scheduler,
        atom("ordered_deferred"),
        EtfTerm::Nil,
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn ordered deferred server");
    spawn_gen_server::<OrderedImmediateServer>(
        &mut scheduler,
        atom("ordered_immediate"),
        EtfTerm::Nil,
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn ordered immediate server");
    let vm = SchedulerRuntime::spawn_with_handle(scheduler, tokio::runtime::Handle::current())
        .expect("scheduler runtime starts");
    let node = vm.node().clone();

    let calls = tokio::task::spawn_blocking(move || {
        node.multi_call_blocking::<Hold>(
            vec![
                NodeDest::local_name(atom("ordered_deferred")),
                NodeDest::local_name(atom("ordered_immediate")),
            ],
            Hold,
            Duration::from_secs(5),
        )
    });
    let reply_to = deferred_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("deferred call reaches its server");
    immediate_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("second input completes before the first replies");
    reply_to
        .reply(EtfTerm::Integer(42))
        .expect("release the first input after the second completed");

    let outcomes = calls.await.expect("blocking multi-call task");
    assert!(matches!(outcomes[0].result(), Ok(value) if *value == 42));
    assert!(matches!(outcomes[1].result(), Ok(value) if *value == 7));

    *ORDERED_MULTI_CALL
        .get()
        .expect("ordered multi-call sender initialized")
        .lock()
        .expect("ordered multi-call sender poisoned") = None;
    *ORDERED_IMMEDIATE
        .get()
        .expect("ordered immediate sender initialized")
        .lock()
        .expect("ordered immediate sender poisoned") = None;
    drop(vm);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blocking_multi_call_reports_vm_stop_while_a_reply_is_pending() {
    let (envelope_tx, envelope_rx) = std::sync::mpsc::channel();
    *SHUTDOWN_MULTI_CALL
        .get_or_init(|| Mutex::new(None))
        .lock()
        .expect("shutdown multi-call sender poisoned") = Some(envelope_tx);

    #[cfg(feature = "beam")]
    let mut scheduler =
        super::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE_PREFIX));
    #[cfg(not(feature = "beam"))]
    let mut scheduler = Scheduler::new();
    spawn_gen_server::<ShutdownMultiCallServer>(
        &mut scheduler,
        atom("shutdown_multi_call"),
        EtfTerm::Nil,
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn shutdown multi-call server");
    let vm = SchedulerRuntime::spawn_with_handle(scheduler, tokio::runtime::Handle::current())
        .expect("scheduler runtime starts");
    let node = vm.node().clone();

    let calls = tokio::task::spawn_blocking(move || {
        node.multi_call_blocking::<Hold>(
            vec![NodeDest::local_name(atom("shutdown_multi_call"))],
            Hold,
            Duration::from_secs(60),
        )
    });
    envelope_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("server observed the pending multi-call");
    drop(vm);

    let outcomes = calls.await.expect("blocking multi-call task");
    assert!(matches!(outcomes[0].result(), Err(CallError::VmStopped)));

    *SHUTDOWN_MULTI_CALL
        .get()
        .expect("shutdown multi-call sender initialized")
        .lock()
        .expect("shutdown multi-call sender poisoned") = None;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_pending_call_reclaims_alias_and_drops_a_late_reply() {
    let (envelope_tx, envelope_rx) = std::sync::mpsc::sync_channel(1);
    *DEFERRED_CALL
        .get_or_init(|| Mutex::new(None))
        .lock()
        .expect("deferred-call sender poisoned") = Some(envelope_tx);

    #[cfg(feature = "beam")]
    let mut scheduler =
        super::scheduler_on_node(AtomTable::default(), BifTable::new(), Some(NODE_PREFIX));
    #[cfg(not(feature = "beam"))]
    let mut scheduler = Scheduler::new();
    spawn_gen_server::<DeferredServer>(
        &mut scheduler,
        atom("deferred_server"),
        EtfTerm::Nil,
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn deferred server");
    let vm = SchedulerRuntime::spawn_with_handle(scheduler, tokio::runtime::Handle::current())
        .expect("scheduler runtime starts");
    let node = vm.node().clone();
    let baseline = vm.quiesce_state().expect("scheduler running");

    let mut call = Box::pin(node.call(atom("deferred_server"), Hold, Duration::from_secs(60)));
    assert!(
        futures_util::poll!(call.as_mut()).is_pending(),
        "the deferred real gen_call must leave Node::call pending"
    );
    let reply_to = envelope_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("real gen_server observed the call");
    assert_eq!(
        vm.quiesce_state(),
        Some(RuntimeCancellationState {
            eval_pending: baseline.eval_pending,
            channel_aliases: baseline.channel_aliases + 1,
            eval_runners: baseline.eval_runners,
        }),
        "the accepted call owns one live reply alias and no eval runner"
    );

    drop(call);
    assert_eq!(
        vm.quiesce_state(),
        Some(baseline),
        "dropping the future must queue observable call-alias cleanup"
    );

    reply_to
        .reply(EtfTerm::Integer(42))
        .expect("queue deliberately late reply");
    assert!(vm.quiesce(), "scheduler accepts the late reply fence");
    assert_eq!(
        vm.quiesce_state(),
        Some(baseline),
        "a late reply to the spent alias must drop without recreating state"
    );

    *DEFERRED_CALL
        .get()
        .expect("deferred sender cell initialized")
        .lock()
        .expect("deferred-call sender poisoned") = None;
    drop(vm);
}
