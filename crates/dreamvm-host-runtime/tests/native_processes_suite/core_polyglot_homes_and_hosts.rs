//! Integration tests for the polyglot Rust process homes
//! (`dreamvm_host_runtime::core_host`):
//! 1. `CoreAsyncCtx` (`AsyncFutureHome` + Drop-safe `CoreCallFuture` cancellation),
//! 2. `CoreThreadCtx` (`ThreadHome` + `ThreadTierPool` ceiling + `DrainThreadIdle` + finalizer),
//! 3. `CoreFiberCtx` / `CoreFiberCoroutine` (`FiberHome` + GC-relocated `pinned_roots_mut`),
//! 4. `CoreTypedService` (`ServiceHome` + `CoreResource` owner-down + `CoreDeferredReply` + stop),
//! 5. `CoreNode::with_process` (`!Send + !'static` stack/Rc borrow + `pdict` + panic cleanup),
//! 6. `#[cfg(feature = "beam-std")]` Same-PID Rust <-> `.beam` `apply` / `apply_caught` across homes
//!    using committed `.beam` fixtures (`arith`, `bif0_dispatch_perf`).

#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, mpsc};
use std::time::Duration;

use dreamvm_core_actor::GenCallFrom;
use dreamvm_core_word::RawWord;
#[cfg(feature = "beam-std")]
use dreamvm_host_runtime::EvalError;
#[cfg(feature = "tokio")]
use dreamvm_host_runtime::core_host::CoreAsyncCtx;
use dreamvm_host_runtime::core_host::{
    CoreCallReply, CoreCastAction, CoreDeferredReply, CoreFiberCoroutine, CoreFiberCtx,
    CoreFiberStep, CoreProcessSpec, CoreRecvTimeoutError, CoreScopeError, CoreServiceCtx,
    CoreServiceInitCtx, CoreShutdownOutcome, CoreSpawnError, CoreTypedService, CoreVm,
    CoreVmConfig, ProcessDest,
};
use dreamvm_host_runtime::errors::CallError;
use dreamvm_nif::{BeamDecode, BeamEncode};
use dreamvm_resources::NifResource;
use dreamvm_resources::core_resource::{CoreOnOwnerDown, CoreResource};
use erly_symbols::{Atom, Pid};

#[cfg(feature = "beam-std")]
use dreamvm_host_runtime::core_host::{
    CoreBoundaryOutcome, decode_from_detached, encode_to_detached,
};

fn boot_native_and_default_vms(cfg_fn: impl Fn() -> CoreVmConfig) -> Vec<CoreVm> {
    #[cfg(feature = "beam-std")]
    {
        vec![
            CoreVm::start_native(cfg_fn()).expect("boot NativeActorPool CoreVm"),
            CoreVm::start(cfg_fn()).expect("boot MultiSchedulerPool CoreVm"),
        ]
    }
    #[cfg(not(feature = "beam-std"))]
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
    fn on_owner_down(&self, _owner: Pid) {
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

#[cfg(feature = "tokio")]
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

        let _caller = node
            .spawn_process(CoreProcessSpec::async_fn(
                move |ctx: CoreAsyncCtx| async move {
                    ctx.register("async_caller_reg").expect("register self");
                    assert_eq!(ctx.whereis("async_caller_reg"), Some(ctx.self_pid()));

                    // Self-call must reject immediately with `CallingSelf`.
                    let self_err: Result<i64, CallError> = ctx
                        .call(
                            ProcessDest::from(ctx.raw_pid()),
                            &1_i64,
                            Duration::from_millis(50),
                        )
                        .await;
                    assert!(matches!(self_err, Err(CallError::CallingSelf)));

                    // Dead / unknown named target must reject with `NoProc`.
                    let noproc_err: Result<i64, CallError> = ctx
                        .call(
                            ProcessDest::from("missing_target".to_owned()),
                            &1_i64,
                            Duration::from_millis(50),
                        )
                        .await;
                    assert!(matches!(noproc_err, Err(CallError::ServerDown(ref reason)) if reason.as_atom().is_some_and(|a| a.as_str() == "noproc")));

                    // Normal `$gen_call` succeeds and decodes typed reply.
                    let sum: i64 = ctx
                        .call(
                            ProcessDest::from(echo_pid),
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
                            ProcessDest::from(echo_pid),
                            &-999_i64,
                            Duration::from_millis(20),
                        )
                        .await;
                    assert!(matches!(timeout_err, Err(CallError::Timeout)));

                    // Now test explicit early Drop of `CoreCallFuture` BEFORE timeout or reply:
                    // poll once to arm `PendingRequest` and send `{'$gen_call', ...}`, then drop!
                    {
                        let mut fut = Box::pin(ctx.call::<i64, i64>(
                            ProcessDest::from(echo_pid),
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
                    // The cast and the call after it come from this process, so the service
                    // handles the cast, and attempts both late replies, before it answers the call.
                    ctx.send(
                        ProcessDest::from(echo_pid),
                        &(Atom::known("$gen_cast"), 777_i64),
                    )
                    .expect("cast flush");
                    let after_flush: i64 = ctx
                        .call(ProcessDest::from(echo_pid), &1_i64, Duration::from_millis(200))
                        .await
                        .expect("the service answers after the flush");
                    assert_eq!(after_flush, 101);

                    // Send ourselves a clean marker message and verify it is the VERY FIRST message
                    // received (zero stale alias replies or `'DOWN'` tuples in mailbox!).
                    ctx.send(
                        ProcessDest::from(ctx.raw_pid()),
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

/// Log of the reply tags a service captured for its deferred calls, shared
/// between the test's service and caller bodies.
#[derive(Default)]
struct HeldReplyLog {
    tags: std::sync::Mutex<Vec<(i64, u64)>>,
}

impl HeldReplyLog {
    fn record(&self, req: i64, tag_ref_id: u64) {
        self.tags
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((req, tag_ref_id));
    }

    fn tag_for(&self, req: i64) -> u64 {
        self.tags
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|(r, _)| *r == req)
            .map(|(_, tag)| *tag)
            .expect("deferred call recorded its reply tag")
    }
}

/// A service that defers negative calls and answers each one with its own
/// magnitude once any cast arrives, retaining the deferred replies for as
/// long as the caller likes.
struct HeldReplyService {
    deferred: Vec<(i64, CoreDeferredReply)>,
    log: std::sync::Arc<HeldReplyLog>,
}

impl HeldReplyService {
    fn new(log: std::sync::Arc<HeldReplyLog>) -> Self {
        Self {
            deferred: Vec::new(),
            log,
        }
    }
}

impl CoreTypedService for HeldReplyService {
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
            self.log
                .record(req, from.tag_ref_id().expect("alias reply tag"));
            self.deferred.push((req, ctx.defer(from)));
            return CoreCallReply::Defer;
        }
        // A regular call answers every deferred call first, each with its own
        // magnitude.
        for (deferred_req, waiter) in self.deferred.drain(..) {
            let _ = ctx.reply_deferred(waiter, &-deferred_req);
        }
        CoreCallReply::Reply(100 + req)
    }
}

/// A reply a service holds across later calls must never complete one of
/// those later calls' waiters: the held reply names an alias minted for the
/// abandoned call, and newer waiters mint distinct ids.
#[test]
fn a_held_reply_is_never_matched_by_a_newer_call_waiter() {
    for vm in boot_native_and_default_vms(|| {
        CoreVmConfig::new()
            .node_name("held_reply_test@localhost")
            .schedulers(2)
            .drain_timeout(Duration::from_millis(500))
    }) {
        let node = vm.node().clone();
        let log = std::sync::Arc::new(HeldReplyLog::default());
        let svc_log = std::sync::Arc::clone(&log);
        let (done_tx, done_rx) = mpsc::channel();

        let echo_svc = node
            .spawn_service(HeldReplyService::new(svc_log), Some("held_reply_svc"))
            .expect("spawn held_reply_svc");
        let echo_pid = echo_svc.raw_pid();

        let caller_log = std::sync::Arc::clone(&log);
        let _caller = node
            .spawn_process(CoreProcessSpec::async_fn(
                move |ctx: CoreAsyncCtx| async move {
                    ctx.register("held_reply_caller").expect("register self");

                    // A deferred call abandoned at its deadline: the service
                    // now holds a reply addressed to this call's alias.
                    let held_err: Result<i64, CallError> = ctx
                        .call(
                            ProcessDest::from(echo_pid),
                            &-999_i64,
                            Duration::from_millis(20),
                        )
                        .await;
                    assert!(matches!(held_err, Err(CallError::Timeout)));

                    // Consume reference ids up to the one whose low bits
                    // precede the held reply's alias sequence, so a mint that
                    // truncates the process-wide reference counter would hand
                    // the next call exactly the held reply's alias id.
                    let held_tag = caller_log.tag_for(-999);
                    let boundary = held_tag.wrapping_sub(1) & 0xFFFF;
                    while dreamvm_core_actor::alloc_kernel_ref_id() & 0xFFFF != boundary {}

                    // The newer call stays in flight while a follow-up call
                    // makes the service answer every deferred reply (the
                    // follow-up is handled after the newer call arrived, so
                    // the held reply races the newer waiter).
                    let newer_fut = ctx.call::<i64, i64>(
                        ProcessDest::from(echo_pid),
                        &-777_i64,
                        Duration::from_secs(5),
                    );
                    let ack_fut = ctx.call::<i64, i64>(
                        ProcessDest::from(echo_pid),
                        &1_i64,
                        Duration::from_secs(5),
                    );
                    let newer: i64 = newer_fut.await.expect("the newer call answers");
                    // The held reply's value is 999; the newer call's own
                    // answer is 777.
                    assert_eq!(newer, 777, "held reply must not answer the newer call");
                    let ack: i64 = ack_fut.await.expect("the follow-up call answers");
                    assert_eq!(ack, 101);

                    // The caller's mailbox holds no stale reply.
                    ctx.send(
                        ProcessDest::from(ctx.raw_pid()),
                        &("clean_mailbox".to_owned(), 42_i64),
                    )
                    .expect("self send");
                    let marker: (String, i64) = ctx
                        .recv_timeout(Duration::from_millis(200))
                        .await
                        .expect("recv clean marker");
                    assert_eq!(marker, ("clean_mailbox".to_owned(), 42));

                    let _ = done_tx.send(newer);
                },
            ))
            .expect("spawn caller");

        assert_eq!(
            done_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("caller finished"),
            777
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
                            ProcessDest::from(svc_pid),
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
        node.send(ProcessDest::from(t1.raw_pid()), &32_i64)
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
fn core_fiber_home_pinned_roots_survive_gc_relocation() {
    for vm in boot_native_and_default_vms(|| {
        CoreVmConfig::new()
            .node_name("fiber_test@localhost")
            .schedulers(2)
            .drain_timeout(Duration::from_millis(500))
    }) {
        let node = vm.node().clone();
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
        node.cast(ProcessDest::from("vault_svc".to_owned()), &10_i64)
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
// 5. `CoreNode::with_process`: `!Send + !'static` borrow + `pdict` + panic cleanup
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
                    .send(ProcessDest::from(scope.raw_pid()), &9_i64)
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
                        ProcessDest::from(svc_pid),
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
// 6. `#[cfg(feature = "beam-std")]` Same-PID Rust <-> `.beam` `apply` / `apply_caught`
// ============================================================================

#[cfg(feature = "beam-std")]
#[derive(BeamEncode)]
#[term(tag = "bif0_go")]
struct Bif0GoMsg(RawWord, AtomWrap);

#[cfg(feature = "beam-std")]
struct AtomWrap(&'static str);

#[cfg(feature = "beam-std")]
impl BeamEncode for AtomWrap {
    fn encode_beam<S: dreamvm_nif::core_codec::TermSink>(
        &self,
        sink: &mut S,
    ) -> Result<RawWord, dreamvm_nif::core_codec::CoreEncodeError> {
        sink.intern_atom_str(self.0)
    }
}

#[cfg(feature = "beam-std")]
enum Bif0RunArg {
    Atom(&'static str),
    Int(i64),
}

#[cfg(feature = "beam-std")]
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

#[cfg(feature = "beam-std")]
struct BeamFiberCaller {
    stage: u8,
    done_tx: Option<mpsc::Sender<i64>>,
}

#[cfg(feature = "beam-std")]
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

#[cfg(feature = "beam-std")]
struct BeamDelegatingService {
    pending: Option<CoreDeferredReply>,
}

#[cfg(feature = "beam-std")]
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

#[cfg(feature = "beam-std")]
#[test]
fn core_same_pid_rust_to_beam_apply_across_homes() {
    let arith_bytes = dreamvm_test_support::fixtures::fixture_bytes("arith");
    let bif0_bytes = dreamvm_test_support::fixtures::fixture_bytes("bif0_dispatch_perf");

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
                    ProcessDest::from(my_raw_pid),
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
                    Err(EvalError::Raised { class, reason, .. }) => {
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
                .apply("arith", "sub", &[100_i64, 58_i64])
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
        let panic_reason = |result: Result<i64, CallError>| match result {
            Err(CallError::ServerDown(reason)) => reason
                .decode::<(Atom, String)>()
                .expect("{rust_panic, Message}"),
            other => panic!("expected ServerDown, got {other:?}"),
        };

        let svc1 = node
            .spawn_service(FragileCoreService, None)
            .expect("spawn fragile core service 1");
        let call_panic = node.call_blocking::<i64, i64>(
            ProcessDest::from(svc1.raw_pid()),
            &1,
            Duration::from_secs(5),
        );
        assert_eq!(
            panic_reason(call_panic),
            (Atom::known("rust_panic"), "core call panicked".to_owned())
        );

        // The ordered caller is a Fiber.
        #[cfg(feature = "fiber")]
        {
            // Observe BOTH the surviving reply AND the terminate panic exit reason
            // on the exact same service instance from one ordered caller so monitor
            // admission strictly precedes the `$gen_call` request.
            let svc2 = node
                .spawn_service(FragileCoreService, None)
                .expect("spawn fragile core service 2");
            let svc2_pid = svc2.pid();
            let (result_tx, result_rx) = mpsc::channel();
            let _caller = node
                .spawn_process(CoreProcessSpec::stackful_fiber(
                    dreamvm_host_runtime::DEFAULT_STACK_BYTES,
                    move |fiber| {
                        let mon = fiber.monitor(&svc2_pid).expect("monitor svc2");
                        let reply = fiber
                            .call_raw::<i64, i64>(svc2_pid, 2, Duration::from_secs(5))
                            .expect("the reply survives a panicking terminate");
                        let down = loop {
                            match fiber
                                .recv_timeout::<dreamvm_nif::core_codec::OwnedTerm>(
                                    Duration::from_secs(5),
                                )
                                .expect("receive DOWN for svc2")
                            {
                                dreamvm_host_runtime::Delivery::Down { mref, reason, .. }
                                    if mref == *mon.reference() =>
                                {
                                    break reason;
                                }
                                _ => {}
                            }
                        };
                        let _ = result_tx.send((reply, down));
                        Ok(())
                    },
                ))
                .expect("spawn ordered caller");
            let (reply_through_panic, svc2_exit) = result_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("ordered caller completes");
            assert_eq!(reply_through_panic, 7);
            assert_eq!(
                svc2_exit
                    .decode::<(Atom, String)>()
                    .expect("{rust_panic, Message}"),
                (
                    Atom::known("rust_panic"),
                    "core terminate panicked".to_owned()
                )
            );
        }

        let svc3 = node
            .spawn_service(FragileCoreService, None)
            .expect("spawn fragile core service 3");
        let stop_through_panic = node.call_blocking::<i64, i64>(
            ProcessDest::from(svc3.raw_pid()),
            &3,
            Duration::from_secs(5),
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
