//! Comprehensive integration tests for the Next-Gen polyglot Rust SDK homes and
//! OTP host runtime (`dreamvm_host_runtime::core_host`):
//! 1. `CoreAsyncCtx` (`AsyncFutureHome` + Drop-safe `CoreCallFuture` cancellation),
//! 2. `CoreThreadCtx` (`ThreadHome` + `ThreadTierPool` ceiling + `DrainThreadIdle` + finalizer),
//! 3. `CoreFiberCtx` / `CoreFiberCoroutine` (`FiberHome` + GC-relocated `pinned_roots_mut` + pinning),
//! 4. `CoreTypedService` (`ServiceHome` + `CoreResource` owner-down + `CoreDeferredReply` + stop),
//! 5. `CoreRawGenServerDriver` (`erly_genserver_core::GenServer` over `DirectNodeSubstrate` &
//!    `QueuedNodeSubstrate` + `LocalTimerWheel` receive-timeout + `sys` protocol),
//! 6. `CoreNode::with_process` (`!Send + !'static` stack/Rc borrow + `pdict` + panic cleanup),
//! 7. `CoreSupervisorHost` (`one_for_one`, `one_for_all`, `rest_for_one`, dynamic lifecycle,
//!    and `max_restarts` intensity shutdown),
//! 8. `#[cfg(feature = "beam")]` Same-PID Rust <-> `.beam` `apply` / `apply_caught` across homes
//!    using committed `.beam` fixtures (`arith`, `bif0_dispatch_perf`),
//! 9. `#[cfg(feature = "beam")]` OTP hosts (`CorePgHost`, `CoreGlobalHost`, `CoreCodeHost`,
//!    `CoreIoHost`, `CoreFileHost`, and `CoreErpcHost`).

#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, mpsc};
use std::time::Duration;

use dreamvm_core_actor::substrate::{ActorKernel, DirectNodeSubstrate};
use dreamvm_core_actor::{GenCallFrom, MigrationError};
use dreamvm_core_word::RawWord;
#[cfg(feature = "beam")]
use dreamvm_host_runtime::EvalError;
use dreamvm_host_runtime::core_host::{
    CoreAsyncCtx, CoreCallReply, CoreCastAction, CoreDeferredReply, CoreDest, CoreFiberCoroutine,
    CoreFiberCtx, CoreFiberStep, CoreProcessSpec, CoreRawGenServerDriver, CoreRecvTimeoutError,
    CoreScopeError, CoreServiceCtx, CoreServiceInitCtx, CoreShutdownOutcome, CoreSpawnError,
    CoreSupervisedChild, CoreSupervisorHost, CoreTypedService, CoreVm, CoreVmConfig,
};
use dreamvm_host_runtime::errors::CallError;
use dreamvm_nif::{BeamDecode, BeamEncode};
use dreamvm_resources::NifResource;
use dreamvm_resources::core_resource::{CoreOnOwnerDown, CorePid, CoreResource};
use erly_etf::Term as EtfTerm;
use erly_genserver_core::{CallReply, CastReply, GenServer, InfoReply, SysReply, Timeout};
use erly_node_substrate::{
    GenCallEnvelope, NodeSubstrate, SendTarget, SpawnOptions, SystemMessage,
};
use erly_supervisor_host_core::{
    AutoShutdown, ChildStatus, RestartStrategy, RestartType, Shutdown, SupervisorHostError,
};
use erly_symbols::{Atom, Pid as ErlPid};

#[cfg(feature = "beam")]
use dreamvm_core_actor::substrate::CoreOutboundEffect;
#[cfg(feature = "beam")]
use dreamvm_host_runtime::core_host::{
    CoreBoundaryOutcome, CoreCapturingIoSink, CoreCodeHost, CoreErpcHost, CoreFileHost,
    CoreGlobalHost, CoreIoHost, CorePgHost, decode_from_detached, encode_to_detached,
};

fn boot_native_and_default_vms(cfg_fn: impl Fn() -> CoreVmConfig) -> Vec<CoreVm> {
    #[cfg(feature = "beam")]
    {
        vec![
            CoreVm::start_native(cfg_fn()).expect("boot NativeActorPool CoreVm"),
            CoreVm::start(cfg_fn()).expect("boot MultiSchedulerPool CoreVm"),
        ]
    }
    #[cfg(not(feature = "beam"))]
    {
        vec![CoreVm::start(cfg_fn()).expect("boot NativeActorPool CoreVm")]
    }
}

struct TrackedOwnerHandle {
    hits: Arc<AtomicUsize>,
}

static TRACKED_OWNER_LIVE: AtomicUsize = AtomicUsize::new(0);

impl NifResource for TrackedOwnerHandle {
    const RESOURCE_NAME: &'static str = "core_host_test::tracked_owner_handle";

    fn live_count() -> &'static AtomicUsize {
        &TRACKED_OWNER_LIVE
    }
}

impl CoreOnOwnerDown for TrackedOwnerHandle {
    fn on_owner_down(&self, _owner: CorePid) {
        self.hits.fetch_add(1, Ordering::AcqRel);
    }
}

// ============================================================================
// 1. `CoreAsyncCtx` + Drop-safe `CoreCallFuture` cancellation
// ============================================================================

struct EchoAddService {
    base: i64,
    deferred: Vec<CoreDeferredReply>,
}

impl EchoAddService {
    const fn new(base: i64) -> Self {
        Self {
            base,
            deferred: Vec::new(),
        }
    }
}

impl CoreTypedService for EchoAddService {
    type CallReq = i64;
    type CallReply = i64;
    type CastMsg = i64;

    fn handle_call(
        &mut self,
        from: GenCallFrom,
        req: Self::CallReq,
        ctx: &mut CoreServiceCtx<'_>,
    ) -> CoreCallReply<Self::CallReply> {
        if req < -500 {
            self.deferred.push(ctx.defer(from));
            return CoreCallReply::Defer;
        }
        CoreCallReply::Reply(self.base + req)
    }

    fn handle_cast(&mut self, msg: Self::CastMsg, ctx: &mut CoreServiceCtx<'_>) -> CoreCastAction {
        for waiter in self.deferred.drain(..) {
            let _ = ctx.reply_deferred(waiter, &(self.base + msg));
        }
        CoreCastAction::Continue
    }
}

#[test]
fn core_async_home_send_call_timeout_and_drop_safe_cancel() {
    for vm in boot_native_and_default_vms(|| {
        CoreVmConfig::new()
            .node_name("async_test@localhost")
            .schedulers(2)
            .drain_timeout(Duration::from_millis(500))
    }) {
        let node = vm.node().clone();
        let (done_tx, done_rx) = mpsc::channel();

        let echo_svc = node
            .spawn_service(EchoAddService::new(100), Some("echo_add_svc"))
            .expect("spawn echo_add_svc");
        let echo_pid = echo_svc.raw_pid();

        let node_for_caller = node.clone();
        let _caller = node
            .spawn_process(CoreProcessSpec::async_fn(
                move |ctx: CoreAsyncCtx| async move {
                    ctx.register("async_caller_reg").expect("register self");
                    assert_eq!(ctx.whereis("async_caller_reg"), Some(ctx.self_pid()));

                    // Self-call must reject immediately with `CallingSelf`.
                    let self_err: Result<i64, CallError> = ctx
                        .call(
                            CoreDest::RawPid(ctx.raw_pid()),
                            &1_i64,
                            Duration::from_millis(50),
                        )
                        .await;
                    assert!(matches!(self_err, Err(CallError::CallingSelf)));

                    // Dead / unknown named target must reject with `NoProc`.
                    let noproc_err: Result<i64, CallError> = ctx
                        .call(
                            CoreDest::Named("missing_target".to_owned()),
                            &1_i64,
                            Duration::from_millis(50),
                        )
                        .await;
                    assert!(matches!(noproc_err, Err(CallError::ServerDown(ref reason)) if reason.as_atom().is_some_and(|a| a.as_str() == "noproc")));

                    // Normal `$gen_call` succeeds and decodes typed reply.
                    let sum: i64 = ctx
                        .call(
                            CoreDest::RawPid(echo_pid),
                            &23_i64,
                            Duration::from_millis(200),
                        )
                        .await
                        .expect("normal call succeeds");
                    assert_eq!(sum, 123);

                    // Deferred slow call (`-999` makes `EchoAddService` defer without replying):
                    // First test `LocalTimerWheel` call timeout!
                    let timeout_err: Result<i64, CallError> = ctx
                        .call(
                            CoreDest::RawPid(echo_pid),
                            &-999_i64,
                            Duration::from_millis(20),
                        )
                        .await;
                    assert!(matches!(timeout_err, Err(CallError::Timeout)));

                    // Now test explicit early Drop of `CoreCallFuture` BEFORE timeout or reply:
                    // poll once to arm `PendingRequest` and send `{'$gen_call', ...}`, then drop!
                    {
                        let mut fut = Box::pin(ctx.call::<i64, i64>(
                            CoreDest::RawPid(echo_pid),
                            &-888_i64,
                            Duration::from_millis(500),
                        ));
                        let waker = futures_util::task::noop_waker();
                        let mut poll_cx = core::task::Context::from_waker(&waker);
                        assert!(fut.as_mut().poll(&mut poll_cx).is_pending());
                        // `fut` drops here -> `RequestCancelCell::CANCELLED`!
                    }

                    // Trigger `EchoAddService` via cast to flush any held deferred replies (`-999`
                    // and `-888`) back toward our deactivated aliases; neither may pollute our mailbox!
                    node_for_caller
                        .cast(CoreDest::RawPid(echo_pid), &777_i64)
                        .expect("cast flush");

                    // Send ourselves a clean marker message and verify it is the VERY FIRST message
                    // received (zero stale alias replies or `'DOWN'` tuples in mailbox!).
                    ctx.send(
                        CoreDest::RawPid(ctx.raw_pid()),
                        &("clean_mailbox".to_owned(), 42_i64),
                    )
                    .expect("self send");
                    let marker: (String, i64) = ctx
                        .recv_timeout(Duration::from_millis(200))
                        .await
                        .expect("recv clean marker");
                    assert_eq!(marker, ("clean_mailbox".to_owned(), 42));

                    let _ = done_tx.send(sum);
                },
            ))
            .expect("spawn caller");

        assert_eq!(
            done_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("caller finished"),
            123
        );
        let _ = echo_svc.exit("kill");
        assert_eq!(vm.stop(), CoreShutdownOutcome::Drained);
    }
}

// ============================================================================
// 2. `CoreThreadCtx`: `ThreadTierPool` ceiling + `DrainThreadIdle` + finalizer
// ============================================================================

#[test]
fn core_thread_home_ceiling_drain_idle_probe_and_finalizer() {
    for vm in boot_native_and_default_vms(|| {
        CoreVmConfig::new()
            .node_name("thread_test@localhost")
            .schedulers(2)
            .max_threads(1)
            .thread_acquire_timeout(Duration::from_millis(25))
            .drain_timeout(Duration::from_millis(500))
    }) {
        let node = vm.node().clone();
        let svc = node
            .spawn_service(EchoAddService::new(10), None)
            .expect("spawn echo service");
        let svc_pid = svc.raw_pid();

        let entered = Arc::new(Barrier::new(2));
        let entered_c = Arc::clone(&entered);
        let finalizer_ran = Arc::new(AtomicBool::new(false));
        let finalizer_ran_c = Arc::clone(&finalizer_ran);
        let (t1_done_tx, t1_done_rx) = mpsc::channel();

        let t1 = node
            .spawn_process(
                CoreProcessSpec::thread(move |ctx| {
                    assert_eq!(ctx.probe(), 0);
                    entered_c.wait();
                    let gate_val: i64 = ctx
                        .recv(Duration::from_millis(500))
                        .expect("receive release");
                    let echoed: i64 = ctx
                        .call(
                            CoreDest::RawPid(svc_pid),
                            &gate_val,
                            Duration::from_millis(200),
                        )
                        .expect("thread call service");
                    let _ = t1_done_tx.send(echoed);
                    Ok(())
                })
                .with_finalizer(move || {
                    finalizer_ran_c.store(true, Ordering::Release);
                }),
            )
            .expect("spawn first thread home");

        entered.wait();

        // While `t1` holds the single `ThreadTierPool` permit (`max_threads = 1`),
        // spawning a second `ThreadHome` must fail fast with `ThreadPoolExhausted`!
        let exhausted = node.spawn_process(CoreProcessSpec::thread(|_ctx| Ok(())));
        assert!(matches!(
            exhausted,
            Err(CoreSpawnError::ThreadPoolExhausted)
        ));

        // Release `t1` so it finishes, runs `DrainThreadIdle` + finalizer, and returns its permit!
        node.send(CoreDest::RawPid(t1.raw_pid()), &32_i64)
            .expect("send release to t1");
        assert_eq!(
            t1_done_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("t1 result"),
            42
        );

        let (t3_tx, t3_rx) = mpsc::channel();
        let mut spawned_after_drain = false;
        for _ in 0..20 {
            if node
                .spawn_process(CoreProcessSpec::thread({
                    let tx = t3_tx.clone();
                    move |ctx| {
                        let _ = tx.send(ctx.raw_pid());
                        Ok(())
                    }
                }))
                .is_ok()
            {
                spawned_after_drain = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            spawned_after_drain,
            "permit must be released after DrainThreadIdle"
        );
        let _ = t3_rx.recv_timeout(Duration::from_secs(1)).expect("t3 ran");
        assert!(finalizer_ran.load(Ordering::Acquire));

        let _ = svc.exit("kill");
        assert_eq!(vm.stop(), CoreShutdownOutcome::Drained);
    }
}

// ============================================================================
// 3. `CoreFiberCtx`: GC-relocated `pinned_roots_mut` across yields + pinning
// ============================================================================

struct GcRootedFiber {
    stage: u8,
    roots: [RawWord; 2],
    done_tx: Option<mpsc::Sender<(i64, String)>>,
}

impl CoreFiberCoroutine for GcRootedFiber {
    fn resume(&mut self, ctx: &mut CoreFiberCtx<'_, '_>) -> CoreFiberStep {
        match self.stage {
            0 => {
                let word = ctx
                    .encode_on_heap(&(77_i64, "survives_minor_gc".to_owned()))
                    .expect("encode tuple onto young heap");
                self.roots[0] = word;
                self.stage = 1;
                CoreFiberStep::Yield
            }
            1 => {
                for i in 0..64_i64 {
                    let _ = ctx.encode_on_heap(&(i, i * 2, "churn".to_owned()));
                }
                let _stats = ctx.heap_mut().collect_minor(&mut self.roots, None);
                self.stage = 2;
                CoreFiberStep::Yield
            }
            _ => {
                let survived: (i64, String) = ctx
                    .decode_on_heap(self.roots[0])
                    .expect("decode GC-relocated pinned root");
                if let Some(tx) = self.done_tx.take() {
                    let _ = tx.send(survived);
                }
                CoreFiberStep::Done(RawWord::small(0))
            }
        }
    }

    fn pinned_roots_mut(&mut self) -> &mut [RawWord] {
        &mut self.roots
    }
}

#[test]
fn core_fiber_home_pinned_roots_gc_relocation_and_pinning_limit() {
    for vm in boot_native_and_default_vms(|| {
        CoreVmConfig::new()
            .node_name("fiber_test@localhost")
            .schedulers(2)
            .drain_timeout(Duration::from_millis(500))
    }) {
        let node = vm.node().clone();
        assert_eq!(
            node.try_migrate_pinned_fiber(),
            Err(MigrationError::PinnedFiberSystemLimit)
        );

        let (tx, rx) = mpsc::channel();
        let _fiber = node
            .spawn_process(CoreProcessSpec::fiber(GcRootedFiber {
                stage: 0,
                roots: [RawWord::nil(); 2],
                done_tx: Some(tx),
            }))
            .expect("spawn fiber");

        let survived = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("fiber completed across yields + GC");
        assert_eq!(survived, (77, "survives_minor_gc".to_owned()));
        assert_eq!(vm.stop(), CoreShutdownOutcome::Drained);
    }
}

// ============================================================================
// 4. `CoreTypedService`: `CoreResource` owner-down + `Defer` + `stop_with_reply`
// ============================================================================

#[derive(BeamEncode, BeamDecode, Debug, PartialEq, Eq)]
enum VaultReq {
    Add(i64),
    HoldForAsync,
    ShutdownVault,
}

struct VaultService {
    balance: i64,
    owner_down_hits: Arc<AtomicUsize>,
    terminate_hits: Arc<AtomicUsize>,
    held_resource: Option<CoreResource<TrackedOwnerHandle>>,
    deferred_tx: mpsc::Sender<CoreDeferredReply>,
}

impl CoreTypedService for VaultService {
    type CallReq = VaultReq;
    type CallReply = i64;
    type CastMsg = i64;

    fn init(&mut self, ctx: &mut CoreServiceInitCtx<'_>) -> Result<(), String> {
        let res = CoreResource::new_owned(
            TrackedOwnerHandle {
                hits: Arc::clone(&self.owner_down_hits),
            },
            ctx.resource_owner(),
        )
        .map_err(|e| e.to_string())?;
        self.held_resource = Some(res);
        Ok(())
    }

    fn handle_call(
        &mut self,
        from: GenCallFrom,
        req: Self::CallReq,
        ctx: &mut CoreServiceCtx<'_>,
    ) -> CoreCallReply<Self::CallReply> {
        match req {
            VaultReq::Add(n) => {
                self.balance += n;
                CoreCallReply::Reply(self.balance)
            }
            VaultReq::HoldForAsync => {
                let _ = self.deferred_tx.send(ctx.defer(from));
                CoreCallReply::Defer
            }
            VaultReq::ShutdownVault => CoreCallReply::stop_with_reply(self.balance, "normal"),
        }
    }

    fn handle_cast(&mut self, msg: Self::CastMsg, _ctx: &mut CoreServiceCtx<'_>) -> CoreCastAction {
        self.balance += msg;
        CoreCastAction::Continue
    }

    fn handle_info(&mut self, msg: RawWord, ctx: &mut CoreServiceCtx<'_>) -> CoreCastAction {
        if let Ok(tag) = ctx.decode_info::<String>(msg)
            && tag == "bonus"
        {
            self.balance += 5;
        }
        CoreCastAction::Continue
    }

    fn terminate(&mut self, _reason: &str) {
        self.terminate_hits.fetch_add(1, Ordering::AcqRel);
    }
}

#[test]
fn core_typed_service_resource_owner_deferred_reply_and_stop() {
    for vm in boot_native_and_default_vms(|| {
        CoreVmConfig::new()
            .node_name("service_test@localhost")
            .schedulers(2)
            .drain_timeout(Duration::from_millis(500))
    }) {
        let node = vm.node().clone();
        let owner_down_hits = Arc::new(AtomicUsize::new(0));
        let terminate_hits = Arc::new(AtomicUsize::new(0));
        let (def_tx, def_rx) = mpsc::channel();

        let svc = node
            .spawn_service(
                VaultService {
                    balance: 10,
                    owner_down_hits: Arc::clone(&owner_down_hits),
                    terminate_hits: Arc::clone(&terminate_hits),
                    held_resource: None,
                    deferred_tx: def_tx,
                },
                Some("vault_svc"),
            )
            .expect("spawn vault_svc");

        assert_eq!(
            svc.call_blocking::<_, i64>(&VaultReq::Add(15), Duration::from_millis(200))
                .expect("Add(15)"),
            25
        );
        node.cast(CoreDest::Named("vault_svc".to_owned()), &10_i64)
            .expect("cast +10");
        svc.send(&"bonus".to_owned()).expect("info +5");

        // Off-scheduler deferred reply via `CoreNode::reply_deferred`!
        let node_worker = node.clone();
        let worker = std::thread::spawn(move || {
            let deferred = def_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("received deferred handle");
            node_worker
                .reply_deferred(deferred, &777_i64)
                .expect("reply deferred off-actor");
        });
        assert_eq!(
            svc.call_blocking::<_, i64>(&VaultReq::HoldForAsync, Duration::from_millis(500))
                .expect("deferred reply arrived"),
            777
        );
        worker.join().expect("worker joined");

        // `ShutdownVault` runs `terminate`, delivers final balance (`40`), and fires `on_owner_down`!
        let final_bal: i64 = svc
            .call_blocking(&VaultReq::ShutdownVault, Duration::from_millis(200))
            .expect("shutdown reply");
        assert_eq!(final_bal, 40);
        assert_eq!(terminate_hits.load(Ordering::Acquire), 1);

        for _ in 0..20 {
            if owner_down_hits.load(Ordering::Acquire) == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(owner_down_hits.load(Ordering::Acquire), 1);
        assert_eq!(vm.stop(), CoreShutdownOutcome::Drained);
    }
}

// ============================================================================
// 5. `CoreRawGenServerDriver` over `DirectNodeSubstrate` & `QueuedNodeSubstrate`
// ============================================================================

struct RawTimerServer;

impl GenServer for RawTimerServer {
    type State = i32;

    fn init(args: EtfTerm) -> Result<Self::State, EtfTerm> {
        match args {
            EtfTerm::SmallInteger(n) => Ok(i32::from(n)),
            EtfTerm::Integer(n) => Ok(n),
            _ => Ok(0),
        }
    }

    fn init_timeout(_state: &Self::State) -> Timeout {
        Timeout::After { after_ms: 50 }
    }

    fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        let next = match envelope.request {
            EtfTerm::SmallInteger(d) => state + i32::from(d),
            EtfTerm::Integer(d) => state + d,
            _ => state,
        };
        CallReply::Reply {
            reply_term: EtfTerm::Integer(next),
            state: next,
        }
    }

    fn handle_cast(state: Self::State, msg: EtfTerm) -> CastReply<Self::State> {
        let next = match msg {
            EtfTerm::SmallInteger(d) => state + i32::from(d),
            EtfTerm::Integer(d) => state + d,
            _ => state,
        };
        CastReply::Continue { state: next }
    }

    fn handle_info(state: Self::State, msg: EtfTerm) -> InfoReply<Self::State> {
        if msg == EtfTerm::Atom(Atom::known("timeout")) {
            return InfoReply::Continue { state: state + 100 };
        }
        InfoReply::Continue { state }
    }

    fn handle_sys(state: Self::State, message: SystemMessage) -> SysReply<Self::State> {
        match message {
            SystemMessage::GetState => SysReply::Reply {
                reply_term: EtfTerm::Integer(state),
                state,
            },
            _ => SysReply::Ignore { state },
        }
    }
}

#[test]
fn core_raw_gen_server_driver_over_direct_and_queued_substrates() {
    let kernel = ActorKernel::new("raw_gs@localhost", 1)
        .expect("kernel")
        .into_handle();
    let mut direct = kernel.direct_substrate();
    let mut queued = kernel.queued_substrate();

    let mut driver = CoreRawGenServerDriver::<RawTimerServer>::spawn_on(
        &mut direct,
        Some(Atom::known("raw_timer_gs")),
        EtfTerm::Integer(5),
    )
    .expect("spawn raw gen_server");
    assert_eq!(driver.state(), Some(&5));

    // Advance `ActorKernel` timer wheel past `50ms` -> `timeout` atom fires `+100`!
    kernel.advance_timers_to(60);
    assert_eq!(driver.drain_turn(&mut direct), 1);
    assert_eq!(driver.state(), Some(&105));

    // Send `$gen_call` and `sys:get_state` from off-scheduler `QueuedNodeSubstrate`!
    let (caller_pid, caller_mb) = queued
        .spawn_local(SpawnOptions { trap_exit: false })
        .expect("spawn caller");
    kernel.service();

    let call_ref = queued.local_ref();
    queued
        .send(
            SendTarget::LocalName(Atom::known("raw_timer_gs")),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(Atom::known("$gen_call")),
                EtfTerm::Tuple(vec![
                    EtfTerm::Pid(caller_pid.clone()),
                    EtfTerm::Reference(call_ref.clone()),
                ]),
                EtfTerm::Integer(20),
            ]),
        )
        .expect("send $gen_call");
    let sys_ref = queued.local_ref();
    queued
        .send(
            SendTarget::LocalPid(driver.pid().clone()),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(Atom::known("system")),
                EtfTerm::Tuple(vec![
                    EtfTerm::Pid(caller_pid),
                    EtfTerm::Reference(sys_ref.clone()),
                ]),
                EtfTerm::Atom(Atom::known("get_state")),
            ]),
        )
        .expect("send sys get_state");
    kernel.service();

    assert_eq!(driver.drain_turn(&mut queued), 2);
    kernel.service();

    let r1 = caller_mb.try_recv().expect("call reply");
    assert_eq!(
        r1,
        EtfTerm::Tuple(vec![
            EtfTerm::Reference(call_ref),
            EtfTerm::SmallInteger(125),
        ])
    );
    let r2 = caller_mb.try_recv().expect("sys get_state reply");
    assert_eq!(
        r2,
        EtfTerm::Tuple(vec![
            EtfTerm::Reference(sys_ref),
            EtfTerm::SmallInteger(125),
        ])
    );
}

// ============================================================================
// 6. `CoreNode::with_process`: `!Send + !'static` borrow + `pdict` + panic cleanup
// ============================================================================

#[test]
fn core_with_process_non_send_borrow_pdict_and_panic_cleanup() {
    // The caller's own executor polls the body, so it may hold `!Send` state.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    for vm in boot_native_and_default_vms(|| {
        CoreVmConfig::new()
            .node_name("scoped_test@localhost")
            .schedulers(2)
            .drain_timeout(Duration::from_millis(500))
    }) {
        let node = vm.node().clone();
        let svc = node
            .spawn_service(EchoAddService::new(200), None)
            .expect("spawn svc");
        let svc_pid = svc.raw_pid();

        // `!Send` `Rc<RefCell<Vec<i64>>>` + stack `&mut i64` borrowed directly without `'static`!
        let local_rc: Rc<RefCell<Vec<i64>>> = Rc::new(RefCell::new(vec![1, 2]));
        let mut stack_acc: i64 = 10;
        let normal_owner_down = Arc::new(AtomicUsize::new(0));
        let normal_owner_down_c = Arc::clone(&normal_owner_down);
        let mut kept_normal_res: Option<CoreResource<TrackedOwnerHandle>> = None;

        let scoped_out = rt
            .block_on(node.with_process(async |scope| {
                let res = CoreResource::new_owned(
                    TrackedOwnerHandle {
                        hits: normal_owner_down_c,
                    },
                    scope.resource_owner(),
                )
                .expect("owned resource in with_process");
                kept_normal_res = Some(res);

                assert!(
                    scope
                        .pdict_put::<i64, i64>("cursor", &55_i64)
                        .await
                        .expect("pdict put")
                        .is_none()
                );
                assert_eq!(
                    scope
                        .pdict_put::<i64, i64>("cursor", &56_i64)
                        .await
                        .expect("pdict replace"),
                    Some(55)
                );
                assert_eq!(
                    scope.pdict_get::<i64>("cursor").await.expect("pdict get"),
                    Some(56)
                );
                assert_eq!(
                    scope
                        .pdict_get::<i64>("never_put_key")
                        .await
                        .expect("pdict get"),
                    None
                );

                scope
                    .send(CoreDest::RawPid(scope.raw_pid()), &9_i64)
                    .expect("self send");
                let self_msg: i64 = scope
                    .recv_timeout(Duration::from_millis(100))
                    .await
                    .expect("recv self msg");
                assert!(matches!(
                    scope.recv_timeout::<i64>(Duration::from_millis(10)).await,
                    Err(CoreRecvTimeoutError::Timeout)
                ));

                let reply: i64 = scope
                    .call(
                        CoreDest::RawPid(svc_pid),
                        &self_msg,
                        Duration::from_millis(200),
                    )
                    .await
                    .expect("scoped call");
                local_rc.borrow_mut().push(reply);
                stack_acc += reply;
                stack_acc
            }))
            .expect("with_process normal completion");

        assert_eq!(scoped_out, 219);
        assert_eq!(&*local_rc.borrow(), &[1, 2, 209]);
        assert_eq!(normal_owner_down.load(Ordering::Acquire), 1);
        drop(kept_normal_res);

        // A panic inside `with_process` MUST still fire `CoreOnOwnerDown` and release the PID.
        let panic_owner_down = Arc::new(AtomicUsize::new(0));
        let panic_owner_down_c = Arc::clone(&panic_owner_down);
        let mut kept_panic_res: Option<CoreResource<TrackedOwnerHandle>> = None;
        let mut leaked_raw_pid = RawWord::nil();
        let outcome = rt.block_on(node.with_process(async |scope| {
            leaked_raw_pid = scope.raw_pid();
            let res = CoreResource::new_owned(
                TrackedOwnerHandle {
                    hits: panic_owner_down_c,
                },
                scope.resource_owner(),
            )
            .expect("owned resource before panic");
            kept_panic_res = Some(res);
            panic!("intentional scoped panic");
        }));
        let Err(CoreScopeError::Panicked(payload)) = outcome else {
            panic!("a panicking body reports Panicked");
        };
        assert_eq!(
            payload.downcast_ref::<&str>(),
            Some(&"intentional scoped panic")
        );
        assert_eq!(panic_owner_down.load(Ordering::Acquire), 1);
        for _ in 0..25 {
            if !node.is_alive_raw(leaked_raw_pid) {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!node.is_alive_raw(leaked_raw_pid));
        drop(kept_panic_res);

        let _ = svc.exit("kill");
        assert_eq!(vm.stop(), CoreShutdownOutcome::Drained);
    }
}

// ============================================================================
// 7. `CoreSupervisorHost`: strategies + dynamic ops + restart intensity
// ============================================================================

fn spawn_dummy_child(id: &str, restart: RestartType) -> CoreSupervisedChild {
    let mut child = CoreSupervisedChild::worker(id, |sub: &mut DirectNodeSubstrate| {
        let (pid, _mb) = sub
            .spawn_local(SpawnOptions { trap_exit: false })
            .map_err(|e| e.to_string())?;
        Ok(pid)
    });
    child.spec.restart_type = restart;
    child.spec.shutdown = Shutdown::BrutalKill;
    child
}

fn running_pids(sup: &CoreSupervisorHost) -> Vec<Option<ErlPid>> {
    sup.which_children()
        .into_iter()
        .map(|c| match c.status {
            ChildStatus::Running(p) => Some(p),
            _ => None,
        })
        .collect()
}

#[test]
fn core_supervisor_host_one_for_one_one_for_all_rest_for_one_and_intensity() {
    let kernel = ActorKernel::new("sup_test@localhost", 1)
        .expect("kernel")
        .into_handle();
    let mut ctl = kernel.direct_substrate();

    // A) `OneForAll`: crashing middle child restarts ALL 3 children!
    let mut sup_all = CoreSupervisorHost::start(
        &kernel,
        Some("sup_one_for_all"),
        RestartStrategy::OneForAll,
        5,
        10,
        AutoShutdown::Never,
        vec![
            spawn_dummy_child("c1", RestartType::Permanent),
            spawn_dummy_child("c2", RestartType::Permanent),
            spawn_dummy_child("c3", RestartType::Permanent),
        ],
    )
    .expect("start OneForAll");
    let before_all = running_pids(&sup_all);
    ctl.exit(
        before_all[1].clone().unwrap(),
        EtfTerm::Atom(Atom::known("boom")),
    )
    .expect("crash c2");
    sup_all.step_events().expect("step OneForAll");
    let after_all = running_pids(&sup_all);
    for i in 0..3 {
        assert!(after_all[i].is_some());
        assert_ne!(
            before_all[i], after_all[i],
            "OneForAll must restart child {i}"
        );
    }

    // B) `RestForOne`: crashing `r2` keeps `r1` untouched and restarts `r2` + `r3`!
    let mut sup_rest = CoreSupervisorHost::start(
        &kernel,
        None,
        RestartStrategy::RestForOne,
        5,
        10,
        AutoShutdown::Never,
        vec![
            spawn_dummy_child("r1", RestartType::Permanent),
            spawn_dummy_child("r2", RestartType::Permanent),
            spawn_dummy_child("r3", RestartType::Permanent),
        ],
    )
    .expect("start RestForOne");
    let before_rest = running_pids(&sup_rest);
    ctl.exit(
        before_rest[1].clone().unwrap(),
        EtfTerm::Atom(Atom::known("boom")),
    )
    .expect("crash r2");
    sup_rest.step_events().expect("step RestForOne");
    let after_rest = running_pids(&sup_rest);
    assert_eq!(
        before_rest[0], after_rest[0],
        "RestForOne must keep r1 running"
    );
    assert_ne!(before_rest[1], after_rest[1], "RestForOne must restart r2");
    assert_ne!(before_rest[2], after_rest[2], "RestForOne must restart r3");

    // C) Dynamic `start_child` / `terminate_child` / `restart_child` / `delete_child`
    // + `max_restarts = 1` intensity breach!
    let mut sup_one = CoreSupervisorHost::start(
        &kernel,
        None,
        RestartStrategy::OneForOne,
        1,
        60,
        AutoShutdown::Never,
        vec![spawn_dummy_child("w1", RestartType::Permanent)],
    )
    .expect("start OneForOne");
    let dyn_pid = sup_one
        .start_child(spawn_dummy_child("dyn", RestartType::Transient))
        .expect("dynamic start_child");
    assert_eq!(sup_one.count_children().active, 2);
    sup_one.terminate_child("dyn").expect("terminate_child");
    assert_eq!(sup_one.count_children().active, 1);
    let restarted_dyn = sup_one.restart_child("dyn").expect("restart_child");
    assert_ne!(dyn_pid, restarted_dyn);
    sup_one
        .terminate_child("dyn")
        .expect("terminate_child again");
    sup_one.delete_child("dyn").expect("delete_child");
    assert_eq!(sup_one.count_children().specs, 1);

    // First crash within `max_restarts = 1` succeeds; second crash exceeds intensity!
    let p1 = running_pids(&sup_one)[0].clone().unwrap();
    ctl.exit(p1, EtfTerm::Atom(Atom::known("crash_1"))).unwrap();
    sup_one.step_events().expect("first restart allowed");
    let p2 = running_pids(&sup_one)[0].clone().unwrap();
    ctl.exit(p2, EtfTerm::Atom(Atom::known("crash_2"))).unwrap();
    let breach = sup_one.step_events();
    assert!(matches!(
        breach,
        Err(SupervisorHostError::MaxRestartIntensityExceeded { .. })
    ));
    assert!(sup_one.is_stopped());
}

// ============================================================================
// 8. `#[cfg(feature = "beam")]` Same-PID Rust <-> `.beam` `apply` / `apply_caught`
// ============================================================================

#[cfg(feature = "beam")]
#[derive(BeamEncode)]
#[term(tag = "bif0_go")]
struct Bif0GoMsg(RawWord, AtomWrap);

#[cfg(feature = "beam")]
struct AtomWrap(&'static str);

#[cfg(feature = "beam")]
impl BeamEncode for AtomWrap {
    fn encode_beam<S: dreamvm_nif::core_codec::TermSink>(
        &self,
        sink: &mut S,
    ) -> Result<RawWord, dreamvm_nif::core_codec::CoreEncodeError> {
        sink.intern_atom_str(self.0)
    }
}

#[cfg(feature = "beam")]
enum Bif0RunArg {
    Atom(&'static str),
    Int(i64),
}

#[cfg(feature = "beam")]
impl BeamEncode for Bif0RunArg {
    fn encode_beam<S: dreamvm_nif::core_codec::TermSink>(
        &self,
        sink: &mut S,
    ) -> Result<RawWord, dreamvm_nif::core_codec::CoreEncodeError> {
        match self {
            Self::Atom(a) => sink.intern_atom_str(a),
            Self::Int(n) => n.encode_beam(sink),
        }
    }
}

#[cfg(feature = "beam")]
struct BeamFiberCaller {
    stage: u8,
    done_tx: Option<mpsc::Sender<i64>>,
}

#[cfg(feature = "beam")]
impl CoreFiberCoroutine for BeamFiberCaller {
    fn resume(&mut self, ctx: &mut CoreFiberCtx<'_, '_>) -> CoreFiberStep {
        if self.stage == 0 {
            self.stage = 1;
            CoreFiberStep::ApplyBeam {
                mod_name: "arith".to_owned(),
                fun_name: "add".to_owned(),
                args: vec![RawWord::small(19), RawWord::small(23)],
                catch_exceptions: false,
            }
        } else {
            let outcome = ctx.take_apply_outcome().expect("apply outcome present");
            if let CoreBoundaryOutcome::Returned(w) = outcome {
                let sum: i64 = ctx.decode_on_heap(w).expect("decode sum");
                if let Some(tx) = self.done_tx.take() {
                    let _ = tx.send(sum);
                }
            }
            CoreFiberStep::Done(RawWord::small(0))
        }
    }
}

#[cfg(feature = "beam")]
struct BeamDelegatingService {
    pending: Option<CoreDeferredReply>,
}

#[cfg(feature = "beam")]
impl CoreTypedService for BeamDelegatingService {
    type CallReq = (i64, i64);
    type CallReply = i64;
    type CastMsg = ();

    fn handle_call(
        &mut self,
        from: GenCallFrom,
        req: Self::CallReq,
        ctx: &mut CoreServiceCtx<'_>,
    ) -> CoreCallReply<Self::CallReply> {
        self.pending = Some(ctx.defer(from));
        ctx.request_apply_beam("arith", "mul", &[req.0, req.1], false)
            .expect("schedule same-pid arith:mul");
        CoreCallReply::Defer
    }

    fn on_apply_complete(&mut self, outcome: CoreBoundaryOutcome, ctx: &mut CoreServiceCtx<'_>) {
        if let CoreBoundaryOutcome::Returned(raw) = outcome
            && let Some(waiter) = self.pending.take()
        {
            let prod: i64 = ctx.decode_info(raw).expect("decode product");
            let _ = ctx.reply_deferred(waiter, &prod);
        }
    }
}

#[cfg(feature = "beam")]
#[test]
fn core_same_pid_rust_to_beam_apply_across_homes() {
    let arith_bytes = dreamvm_test_fixtures::fixture_bytes("arith");
    let bif0_bytes = dreamvm_test_fixtures::fixture_bytes("bif0_dispatch_perf");

    let vm = CoreVm::builder()
        .node_name("polyglot_beam@localhost")
        .schedulers(2)
        .drain_timeout(Duration::from_millis(500))
        .with_beam_bytes(arith_bytes)
        .with_beam_bytes(bif0_bytes)
        .start()
        .expect("boot mixed Rust + .beam CoreVm");
    let node = vm.node().clone();

    // 1. `CoreAsyncCtx::apply` ("bif0_dispatch_perf:run/3") + `apply_caught` ("arith:div_(42, 0)")!
    let (async_tx, async_rx) = mpsc::channel();
    let _async_proc = node
        .spawn_process(CoreProcessSpec::async_fn(
            move |ctx: CoreAsyncCtx| async move {
                let my_raw_pid = ctx.raw_pid();
                ctx.send(
                    CoreDest::RawPid(my_raw_pid),
                    &Bif0GoMsg(my_raw_pid, AtomWrap("polyglot_beam@localhost")),
                )
                .expect("pre-seed own mailbox for .beam receive");

                let (_tag, echoed_pid, _node_atom, rounds, graph): (
                    RawWord,
                    RawWord,
                    RawWord,
                    i64,
                    i64,
                ) = ctx
                    .apply(
                        "bif0_dispatch_perf",
                        "run",
                        &[
                            Bif0RunArg::Atom("self"),
                            Bif0RunArg::Int(3),
                            Bif0RunArg::Int(99),
                        ],
                    )
                    .await
                    .expect("same-pid bif0_dispatch_perf:run/3");
                assert_eq!(echoed_pid, my_raw_pid);
                assert_eq!(rounds, 3);
                assert_eq!(graph, 99);

                // `apply_caught` catches `arith:div_(42, 0)` (`error:badarith`) cleanly without
                // terminating this Rust actor!
                let caught: Result<i64, EvalError> =
                    ctx.apply_caught("arith", "div_", &[42_i64, 0_i64]).await;
                match caught {
                    Err(EvalError::Raised { class, reason }) => {
                        assert_eq!(class.as_str(), "error");
                        assert_eq!(reason.as_atom(), Some(Atom::known("badarith")));
                    }
                    other => panic!("expected Err(Caught(badarith)), got {other:?}"),
                }

                // Actor is still alive and can immediately call `.beam` again!
                let after_catch: i64 = ctx
                    .apply("arith", "mul", &[6_i64, 7_i64])
                    .await
                    .expect("arith:mul after caught exception");
                let _ = async_tx.send(after_catch);
            },
        ))
        .expect("spawn async caller");
    assert_eq!(
        async_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("async apply done"),
        42
    );

    // 2. `CoreThreadCtx::apply` ("arith:sub/2")!
    let (th_tx, th_rx) = mpsc::channel();
    let _th = node
        .spawn_process(CoreProcessSpec::thread(move |ctx| {
            let diff: i64 = ctx
                .apply(
                    "arith",
                    "sub",
                    &[100_i64, 58_i64],
                    Duration::from_millis(500),
                )
                .expect("thread apply arith:sub");
            let _ = th_tx.send(diff);
            Ok(())
        }))
        .expect("spawn thread caller");
    assert_eq!(
        th_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("thread apply"),
        42
    );

    // 3. `CoreFiberCoroutine` `CoreFiberStep::ApplyBeam` ("arith:add/2")!
    let (fb_tx, fb_rx) = mpsc::channel();
    let _fb = node
        .spawn_process(CoreProcessSpec::fiber(BeamFiberCaller {
            stage: 0,
            done_tx: Some(fb_tx),
        }))
        .expect("spawn fiber caller");
    assert_eq!(
        fb_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("fiber apply"),
        42
    );

    // 4. `CoreTypedService::request_apply_beam` -> `on_apply_complete`!
    let beam_svc = node
        .spawn_service(BeamDelegatingService { pending: None }, None)
        .expect("spawn beam delegating service");
    let prod: i64 = beam_svc
        .call_blocking(&(9_i64, 8_i64), Duration::from_millis(500))
        .expect("service delegated arith:mul");
    assert_eq!(prod, 72);
    let _ = beam_svc.exit("kill");

    let det = encode_to_detached(
        &(123_i64, "ok".to_owned()),
        node.atoms(),
        Some(node.resource_table()),
    )
    .expect("encode detached");
    let dec: (i64, String) = decode_from_detached(&det, node.atoms(), Some(node.resource_table()))
        .expect("decode detached");
    assert_eq!(dec, (123, "ok".to_owned()));

    assert_eq!(vm.stop(), CoreShutdownOutcome::Drained);
}

// ============================================================================
// 9. `#[cfg(feature = "beam")]` All 6 BEAM OTP Hosts over Direct & Queued Substrates
// ============================================================================

#[cfg(feature = "beam")]
#[test]
fn core_otp_hosts_pg_global_code_io_file_and_erpc() {
    use erly_code_host_core::ModuleEntry;
    use erly_node_substrate::{MonitorTarget, SpawnMfa, SpawnOpts, SpawnRequest, SpawnResponse};
    use erly_symbols::NodeName;

    let kernel = ActorKernel::new("hosts@localhost", 1)
        .expect("kernel")
        .into_handle();
    let mut direct = kernel.direct_substrate();
    let (client_pid, client_mb) = direct
        .spawn_local(SpawnOptions { trap_exit: false })
        .expect("spawn client");
    let (member_pid, _member_mb) = direct
        .spawn_local(SpawnOptions { trap_exit: false })
        .expect("spawn member");

    // 1. `CorePgHost`: scope monitor + `join_many` + automatic `'DOWN'` eviction!
    let mut pg = CorePgHost::new(&kernel, "pg").expect("start pg");
    let (scope_ref, initial_snap) = pg.monitor_scope(client_pid.clone()).expect("monitor_scope");
    assert!(initial_snap.is_empty());
    let grp = EtfTerm::Atom(Atom::known("workers"));
    pg.join_many(grp.clone(), std::slice::from_ref(&member_pid))
        .expect("join_many");
    assert_eq!(pg.get_members(&grp), vec![member_pid.clone()]);
    let join_notif = client_mb.try_recv().expect("pg join notification");
    assert_eq!(
        join_notif,
        EtfTerm::Tuple(vec![
            EtfTerm::Reference(scope_ref.clone()),
            EtfTerm::Atom(Atom::known("join")),
            grp.clone(),
            EtfTerm::List {
                elements: vec![EtfTerm::Pid(member_pid.clone())],
                tail: Box::new(EtfTerm::Nil),
            },
        ])
    );

    // 2. `CoreGlobalHost`: `register_name` conflict + dead-holder automatic release!
    let mut global = CoreGlobalHost::new(&kernel).expect("start global_name_server");
    let gname = EtfTerm::Atom(Atom::known("singleton_leader"));
    assert!(global.register_name(gname.clone(), member_pid.clone()));
    assert!(!global.register_name(gname.clone(), client_pid.clone()));
    assert_eq!(global.whereis_name(&gname), Some(member_pid.clone()));

    // Kill `member_pid` -> BOTH `pg` AND `global` evict `member_pid`!
    direct
        .exit(member_pid, EtfTerm::Atom(Atom::known("kill")))
        .expect("kill member_pid");
    pg.step_events().expect("pg drain DOWN");
    global.step_events();
    let _leave_notif = client_mb.try_recv().expect("pg leave notification");
    assert!(pg.get_members(&grp).is_empty());
    assert_eq!(global.whereis_name(&gname), None);
    assert!(pg.demonitor(&scope_ref));

    // 3. `CoreCodeHost`: serves real `arith.beam` bytes via `{code_call, Caller, {get_object_code, arith}}`!
    let arith_bytes = dreamvm_test_fixtures::fixture_bytes("arith").to_vec();
    let mut code_host = CoreCodeHost::new(
        &kernel,
        vec![ModuleEntry {
            module: Atom::known("arith"),
            object_code: arith_bytes.clone(),
            source_path: "a.beam".into(),
        }],
    )
    .expect("start code_server");
    direct
        .send(
            SendTarget::LocalName(Atom::known("code_server")),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(Atom::known("code_call")),
                EtfTerm::Pid(client_pid.clone()),
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom(Atom::known("get_object_code")),
                    EtfTerm::Atom(Atom::known("arith")),
                ]),
            ]),
        )
        .expect("send code_call");
    code_host.step_events().expect("step code_server");
    let code_reply = client_mb.try_recv().expect("code_server reply");
    match &code_reply {
        EtfTerm::Tuple(outer) => {
            assert_eq!(outer.len(), 2);
            assert_eq!(outer[0], EtfTerm::Atom(Atom::known("code_server")));
            match &outer[1] {
                EtfTerm::Tuple(inner) => {
                    assert_eq!(inner.len(), 3);
                    assert_eq!(inner[0], EtfTerm::Atom(Atom::known("arith")));
                    assert_eq!(inner[1], EtfTerm::Binary(arith_bytes));
                }
                other => panic!("expected inner 3-tuple, got {other:?}"),
            }
        }
        other => panic!("expected code_server reply tuple, got {other:?}"),
    }

    // 4. `CoreIoHost` + `CoreCapturingIoSink`: `{io_request, From, ReplyAs, {put_chars, unicode, ...}}`!
    let sink = CoreCapturingIoSink::new();
    let mut io_host = CoreIoHost::new(&kernel, sink.clone()).expect("start group_leader");
    let reply_as = EtfTerm::Reference(direct.local_ref());
    direct
        .send(
            SendTarget::LocalPid(io_host.pid().clone()),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(Atom::known("io_request")),
                EtfTerm::Pid(client_pid.clone()),
                reply_as.clone(),
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom(Atom::known("put_chars")),
                    EtfTerm::Atom(Atom::known("unicode")),
                    EtfTerm::Binary(b"hello next-gen dream!".to_vec()),
                ]),
            ]),
        )
        .expect("send io_request");
    io_host.step_events().expect("step group_leader");
    assert_eq!(sink.text(), "hello next-gen dream!");
    assert_eq!(
        client_mb.try_recv().expect("io_reply"),
        EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::known("io_reply")),
            reply_as,
            EtfTerm::Atom(Atom::known("ok")),
        ])
    );

    // 5. `CoreFileHost` over `QueuedNodeSubstrate` against a real `tempfile::TempDir`!
    let temp_dir = tempfile::tempdir().expect("tempdir");
    let mut file_host =
        CoreFileHost::new_read_write(kernel.queued_substrate(), temp_dir.path().to_path_buf())
            .expect("start file_server_2");
    kernel.service();

    let write_ref = direct.local_ref();
    direct
        .send(
            SendTarget::LocalName(Atom::known("file_server_2")),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(Atom::known("$gen_call")),
                EtfTerm::Tuple(vec![
                    EtfTerm::Pid(client_pid.clone()),
                    EtfTerm::Reference(write_ref.clone()),
                ]),
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom(Atom::known("write_file")),
                    EtfTerm::Binary(b"greeting.txt".to_vec()),
                    EtfTerm::Binary(b"sandboxed bytes".to_vec()),
                ]),
            ]),
        )
        .expect("send write_file");
    file_host
        .step_with_kernel(&kernel)
        .expect("step write_file");
    assert_eq!(
        client_mb.try_recv().expect("write_file reply"),
        EtfTerm::Tuple(vec![
            EtfTerm::Reference(write_ref),
            EtfTerm::Atom(Atom::known("ok")),
        ])
    );

    let read_ref = direct.local_ref();
    direct
        .send(
            SendTarget::LocalName(Atom::known("file_server_2")),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(Atom::known("$gen_call")),
                EtfTerm::Tuple(vec![
                    EtfTerm::Pid(client_pid.clone()),
                    EtfTerm::Reference(read_ref.clone()),
                ]),
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom(Atom::known("read_file")),
                    EtfTerm::Binary(b"greeting.txt".to_vec()),
                ]),
            ]),
        )
        .expect("send read_file");
    file_host.step_with_kernel(&kernel).expect("step read_file");
    assert_eq!(
        client_mb.try_recv().expect("read_file reply"),
        EtfTerm::Tuple(vec![
            EtfTerm::Reference(read_ref),
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(Atom::known("ok")),
                EtfTerm::Binary(b"sandboxed bytes".to_vec()),
            ]),
        ])
    );

    // 6. `CoreErpcHost` over `QueuedNodeSubstrate` inside Tokio runtime!
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let mut erpc_host = CoreErpcHost::new(kernel.queued_substrate(), |call| async move {
        assert_eq!(call.module.as_str(), "math_svc");
        assert_eq!(call.function.as_str(), "triple");
        match call.args.as_ref() {
            EtfTerm::List { elements, .. } => match elements.first() {
                Some(EtfTerm::Integer(n)) => EtfTerm::Integer(n * 3),
                _ => EtfTerm::Integer(0),
            },
            _ => EtfTerm::Integer(0),
        }
    });

    let peer_node = NodeName::parse("caller@peerhost").expect("peer node");
    let spawn_req_ref = direct.local_ref();
    let erpc_reply_ref = direct.local_ref();
    let spawn_req = SpawnRequest {
        from: client_pid.clone(),
        ref_: spawn_req_ref.clone(),
        group_leader: client_pid.clone(),
        mfa: SpawnMfa {
            module: Atom::known("erpc"),
            function: Atom::known("execute_call"),
            arity: 4,
        },
        args: EtfTerm::List {
            elements: vec![
                EtfTerm::Reference(erpc_reply_ref.clone()),
                EtfTerm::Atom(Atom::known("math_svc")),
                EtfTerm::Atom(Atom::known("triple")),
                EtfTerm::List {
                    elements: vec![EtfTerm::Integer(14)],
                    tail: Box::new(EtfTerm::Nil),
                },
            ],
            tail: Box::new(EtfTerm::Nil),
        },
        opts: SpawnOpts::default(),
        trace_token: None,
    };

    rt.block_on(async {
        erpc_host
            .submit_spawn_request(peer_node.clone(), spawn_req)
            .expect("submit erpc spawn_request");
        tokio::task::yield_now().await;
    });

    kernel.service();
    let initial_effects = kernel.with_kernel_mut(|k| k.drain_outbound_effects());
    let work_pid = initial_effects
        .iter()
        .find_map(|eff| match eff {
            CoreOutboundEffect::SpawnReply {
                peer_node: Some(pn),
                request_ref,
                response: SpawnResponse::Accepted { pid },
                ..
            } if pn == &peer_node && request_ref == &spawn_req_ref => Some(pid.clone()),
            _ => None,
        })
        .expect("SpawnReply Accepted(work_pid)");

    let mon_ref = direct
        .monitor(client_pid, MonitorTarget::Pid(work_pid.clone()))
        .expect("monitor erpc work_pid");

    for _ in 0..20 {
        let _ = erpc_host.drain_with_kernel(&kernel).expect("drain erpc");
        if !direct.is_process_alive(&work_pid) {
            break;
        }
        rt.block_on(async {
            tokio::time::sleep(Duration::from_millis(2)).await;
        });
    }
    assert!(!direct.is_process_alive(&work_pid));
    let down_msg = client_mb.try_recv().expect("erpc worker DOWN message");
    assert_eq!(
        down_msg,
        EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::known("DOWN")),
            EtfTerm::Reference(mon_ref),
            EtfTerm::Atom(Atom::known("process")),
            EtfTerm::Pid(work_pid),
            EtfTerm::Tuple(vec![
                EtfTerm::Reference(erpc_reply_ref),
                EtfTerm::Atom(Atom::known("return")),
                EtfTerm::SmallInteger(42),
            ]),
        ])
    );
}

/// Request 1 panics in `handle_call`; 2 stops with reply `7` through a panicking
/// `terminate`; 3 stops without a reply through a panicking `terminate`.
struct FragileCoreService;

impl CoreTypedService for FragileCoreService {
    type CallReq = i64;
    type CallReply = i64;
    type CastMsg = i64;

    fn handle_call(
        &mut self,
        _from: GenCallFrom,
        req: Self::CallReq,
        _ctx: &mut CoreServiceCtx<'_>,
    ) -> CoreCallReply<Self::CallReply> {
        match req {
            1 => panic!("core call panicked"),
            2 => CoreCallReply::Stop {
                reason: "normal".to_owned(),
                reply: Some(7),
            },
            _ => CoreCallReply::Stop {
                reason: "normal".to_owned(),
                reply: None,
            },
        }
    }

    fn terminate(&mut self, _reason: &str) {
        panic!("core terminate panicked");
    }
}

#[test]
fn core_typed_service_panics_exit_with_rust_panic_message() {
    for vm in boot_native_and_default_vms(|| CoreVmConfig::new().schedulers(2)) {
        let node = vm.node().clone();
        let call = |req: i64| {
            let svc = node
                .spawn_service(FragileCoreService, None)
                .expect("spawn fragile core service");
            node.call_blocking::<i64, i64>(
                CoreDest::RawPid(svc.raw_pid()),
                &req,
                Duration::from_secs(5),
            )
        };
        let outcomes = (call(1), call(2), call(3));
        let panic_reason = |result: Result<i64, CallError>| match result {
            Err(CallError::ServerDown(reason)) => reason
                .decode::<(Atom, String)>()
                .expect("{rust_panic, Message}"),
            other => panic!("expected ServerDown, got {other:?}"),
        };
        let (call_panic, reply_through_panic, stop_through_panic) = outcomes;
        assert_eq!(
            panic_reason(call_panic),
            (Atom::known("rust_panic"), "core call panicked".to_owned())
        );
        assert_eq!(
            reply_through_panic.expect("the reply survives a panicking terminate"),
            7
        );
        assert_eq!(
            panic_reason(stop_through_panic),
            (
                Atom::known("rust_panic"),
                "core terminate panicked".to_owned()
            )
        );
    }
}
