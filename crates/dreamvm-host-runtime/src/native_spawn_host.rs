//! The native child-type registry and BEAM-to-Rust spawn bridge.
//!
//! `dreamvm:spawn_native/2,3` reaches the scheduler through the erased
//! [`NativeSpawner`](dreamvm_bif_traits::NativeSpawner) hook installed through
//! the scheduler-owned capability boundary by [`install_native_spawner`].
//!
//! ## Registering a spawnable type
//!
//! Application code normally reaches this registry through the
//! `dreamvm-native` facade. A native crate declares spawnable service types at
//! link time, alongside its own code:
//!
//! ```ignore
//! use dreamvm_native::process::register_native_gen_server;
//!
//! register_native_gen_server!(my_planner, MyPlanner);
//! ```
//!
//! The macro submits a [`NativeChildType`] whose factory closes over the
//! concrete `G: GenServer`. The BIF only needs the registered type name.

use std::sync::Arc;

use dreamvm_bif_traits::{NativeSpawnError, NativeSpawnFuture, NativeSpawnOrigin, NativeSpawner};
use dreamvm_process::{RegName, SpawnOpts};
use dreamvm_sched::{
    ChildAdmission, ChildAdmissionError, ChildConfig, ChildPlan, ChildSeat, ChildSpawnError,
    ResidentRuntimeReceiver, Scheduler, SpawnChildRequest,
};
use dreamvm_term::{OffHeapTerm, Term as DreamTerm};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;
use tokio::runtime::Handle;

/// The spawn action a registered native child type carries: run once, on the
/// scheduler thread, under one exact [`ChildAdmission`].
///
/// The registry erases the concrete `GenServer` or fiber type behind this
/// function pointer.
pub type NativeChildFactory = fn(
    &mut ChildAdmission<'_>,
    ResidentRuntimeReceiver,
    Atom,
    OffHeapTerm,
    &Handle,
) -> Result<NativeChildStart, NativeChildStartError>;

/// A native child's BEAM-visible initialization failure.
///
/// The wrapper keeps the reason detached while scheduler-owned startup crosses
/// blocking and async channels. It is hidden from the application facade; BEAM
/// callers receive the inner term as `{error, Reason}`.
#[doc(hidden)]
#[derive(Debug)]
pub struct NativeChildStartError {
    terminal: NativeChildStartTerminal,
}

#[derive(Debug)]
enum NativeChildStartTerminal {
    Reason(OffHeapTerm),
    Admission(ChildSpawnError),
}

impl NativeChildStartError {
    /// Wrap an exact detached BEAM reason.
    #[doc(hidden)]
    pub fn new(reason: OffHeapTerm) -> Self {
        Self {
            terminal: NativeChildStartTerminal::Reason(reason),
        }
    }

    fn into_reason(self) -> OffHeapTerm {
        match self.terminal {
            NativeChildStartTerminal::Reason(reason) => reason,
            NativeChildStartTerminal::Admission(error) => native_child_error_reason(error),
        }
    }

    pub(crate) fn from_admission(error: ChildSpawnError) -> Self {
        Self {
            terminal: NativeChildStartTerminal::Admission(error),
        }
    }

    pub(crate) fn from_message(message: impl Into<String>) -> Self {
        text_start_error(message.into())
    }
}

impl std::fmt::Display for NativeChildStartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.terminal {
            NativeChildStartTerminal::Reason(reason) => {
                write!(
                    f,
                    "native child initialization failed: {}",
                    reason.as_term()
                )
            }
            NativeChildStartTerminal::Admission(error) => {
                write!(f, "native child admission failed: {error}")
            }
        }
    }
}

impl std::error::Error for NativeChildStartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.terminal {
            NativeChildStartTerminal::Reason(_) => None,
            NativeChildStartTerminal::Admission(error) => Some(error.as_ref()),
        }
    }
}

/// The scheduler-side half of a native child start.
///
/// Erly-hosted children complete init inline and carry no acknowledgement
/// receiver. Fiber children carry the receiver their first poll will resolve;
/// the off-scheduler spawn bridge waits on it while the scheduler keeps running.
#[doc(hidden)]
pub struct NativeChildStart {
    seat: ChildSeat,
    init_ack: Option<tokio::sync::oneshot::Receiver<crate::process_tier::InitAck>>,
}

impl NativeChildStart {
    /// A child whose init completed inside its spawn factory.
    #[doc(hidden)]
    pub fn ready(seat: ChildSeat) -> Self {
        Self {
            seat,
            init_ack: None,
        }
    }

    pub(crate) fn pending(
        seat: ChildSeat,
        init_ack: tokio::sync::oneshot::Receiver<crate::process_tier::InitAck>,
    ) -> Self {
        Self {
            seat,
            init_ack: Some(init_ack),
        }
    }
}

/// A spawnable native child type, collected at link time.
///
/// Submitted by [`register_native_gen_server!`](crate::register_native_gen_server),
/// collected by [`SchedulerNativeSpawner`]. Inventory-based rather than a
/// hardcoded static array so a native crate registers its own types when it is
/// linked into the executable.
pub struct NativeChildType {
    /// The atom `dreamvm:spawn_native/2,3` names this type by.
    pub name: &'static str,
    /// The factory that spawns one.
    pub factory: NativeChildFactory,
}

inventory::collect!(NativeChildType);

/// Convert the detached native-spawn argument at the boundary of a callback
/// whose public contract uses `erly_etf::Term`.
#[doc(hidden)]
pub fn raw_native_gen_server_init<G: crate::raw_gen_server::GenServer>(
    admission: &mut ChildAdmission<'_>,
    runtime_receiver: ResidentRuntimeReceiver,
    name: Atom,
    init_args: OffHeapTerm,
    runtime: &Handle,
) -> Result<NativeChildStart, NativeChildStartError> {
    let init_args = dreamvm_etf::dream_to_etf(init_args.as_term()).map_err(|error| {
        text_start_error(format!(
            "gen_server init argument cannot be represented as ETF: {error}"
        ))
    })?;
    let (seat, started) = crate::gen_server_host::seat_raw_gen_server::<G>(
        admission,
        runtime_receiver,
        Some(name),
        init_args,
        runtime,
    )
    .map_err(|error| match error {
        crate::gen_server_host::ChildGenServerBootError::Init(reason) => {
            let reason = dreamvm_etf::etf_to_dream_unindexed(&reason).unwrap_or_else(|error| {
                DreamTerm::binary(
                    format!("gen_server init reason cannot be represented by DREAM: {error}")
                        .into_bytes(),
                )
            });
            NativeChildStartError::new(OffHeapTerm::detach(&reason))
        }
        crate::gen_server_host::ChildGenServerBootError::Admission(error) => {
            NativeChildStartError::from_admission(error)
        }
    })?;
    Ok(match started.into_process_initialization() {
        Some((init_ack, _timeout)) => NativeChildStart::pending(seat, init_ack),
        None => NativeChildStart::ready(seat),
    })
}

/// Let BEAM code start a raw [`GenServer`](crate::raw_gen_server::GenServer).
///
/// `$name` is the type atom passed to `dreamvm:spawn_native/2,3`; `$ty` is the
/// Rust service type. The macro adds the service to the executable's link-time
/// registry and does not start a process by itself. Each spawn request calls
/// `$ty`'s ordinary `GenServer::init` with the raw ETF `InitArgs` term.
///
/// ```ignore
/// use dreamvm_native::process::register_native_gen_server;
///
/// register_native_gen_server!(my_planner, MyPlanner);
/// // Elixir: :dreamvm.spawn_native(:my_planner, init_args)
/// ```
///
/// Rust-started services do not need link-time registration: describe them with
/// [`ServiceSpec::gen_server`](crate::ServiceSpec::gen_server). Prefer
/// [`register_native_typed_gen_server!`](crate::register_native_typed_gen_server)
/// when the initialization and callback protocol can use the typed codec.
#[macro_export]
macro_rules! register_native_gen_server {
    ($name:ident, $ty:ty) => {
        $crate::inventory::submit! {
            $crate::NativeChildType {
                name: stringify!($name),
                factory: |admission, runtime_receiver, name, init_args, rt| {
                    $crate::raw_native_gen_server_init::<$ty>(
                        admission,
                        runtime_receiver,
                        name,
                        init_args,
                        rt,
                    )
                },
            }
        }
    };
}

/// Register a [`TypedGenServer`](crate::TypedGenServer) for BEAM child specs.
///
/// `$name` becomes the type atom accepted by `dreamvm:spawn_native/2,3`. `$ty`
/// implements [`TypedGenServer`](crate::TypedGenServer). The constructor is
/// inferred as `FnOnce(I) -> Result<$ty, E>`, where `I` implements
/// [`Decode`](dreamvm_nif::Decode) and `E` implements
/// [`Encode`](dreamvm_nif::Encode).
///
/// The macro adds one factory to the executable's link-time native-child
/// registry; it does not start a process. The constructor runs for every spawn
/// request, so each child receives a fresh service value. Use a function item
/// or non-capturing closure because the registry stores a function pointer.
///
/// ```ignore
/// register_native_typed_gen_server!(pool_manager, PoolManager, PoolManager::from_beam_args);
/// // => :dreamvm.spawn_native(:pool_manager, InitArgs)
/// ```
#[macro_export]
macro_rules! register_native_typed_gen_server {
    ($name:ident, $ty:ty, $constructor:expr) => {
        $crate::inventory::submit! {
            $crate::NativeChildType {
                name: stringify!($name),
                factory: |admission, runtime_receiver, name, init_args, rt| {
                    $crate::seat_registered_typed_gen_server::<$ty, _, _, _>(
                        admission,
                        runtime_receiver,
                        name,
                        init_args,
                        rt,
                        $constructor,
                    )
                },
            }
        }
    };
}

// ---------------------------------------------------------------------------
// Fiber registrations
// ---------------------------------------------------------------------------

/// A fiber-backed service that BEAM code can spawn by name, the way
/// [`register_native_gen_server!`](crate::register_native_gen_server) makes a
/// gen_server spawnable.
///
/// The body is blocking-style straight-line Rust on a VM-owned coroutine stack,
/// polled in the scheduler. It waits on its mailbox through
/// [`dreamvm_fiber::Fiber`] and returns `Result<(), ExitReason>`. An error is
/// the process exit reason. The body receives a [`crate::Node`] for off-process
/// runtime work; calls received by the fiber should be answered through
/// [`dreamvm_fiber::Fiber::reply`].
///
/// `init_args` is the term passed to `dreamvm:spawn_native/2,3`, including the
/// argument from an Elixir child specification.
///
/// # Stability
///
/// This API is experimental.
pub trait NativeFiber: 'static {
    /// The fiber body. Runs until it returns; a returned `Err(reason)` is an
    /// abnormal exit that reaches links and monitors.
    ///
    /// # Errors
    ///
    /// `Err(reason)` is not a failure of the call itself; it is the fiber's
    /// process exit reason. An implementor returns `Err(reason)` to end the
    /// fiber abnormally with `reason`, delivered to links and monitors the
    /// same way any other DREAM process's abnormal exit is. `Ok(())` ends
    /// the fiber as a normal exit.
    fn run(
        fib: &mut dreamvm_fiber::Fiber<'_>,
        node: crate::Node,
        init_args: EtfTerm,
    ) -> Result<(), dreamvm_process::ExitReason>;
}

/// Spawn a [`NativeFiber`] as a registered, linked native child -- the factory
/// behind [`register_native_fiber!`](crate::register_native_fiber).
///
/// ## Scheduler-safe init handshake
///
/// This factory runs on the scheduler thread. Waiting there would deadlock
/// because the same scheduler polls the fiber, so it returns the pid and an
/// initialization receiver. `SchedulerNativeSpawner` waits for that receiver
/// off the scheduler thread while later scheduler slots poll the body.
/// A successful ack schedules the link on the scheduler and only then resolves
/// the BIF's trap with `{ok, Pid}`. A pre-ack body error resolves `{error,
/// Reason}` without ever linking the failed child to its caller.
///
/// # Errors
///
/// Returns `Err(NativeChildStartError)` -- an opaque term surfaced to BEAM as
/// `{error, Reason}`, not a discriminated enum -- in three cases: `init_args`
/// cannot be converted from a DREAM term to `erly_etf::Term`; the coroutine
/// factory fails to build (`crate::process_tier::sync_spawn_factory`); or the
/// scheduler has no room to install the fiber's coroutine when the factory
/// runs (for example, the resident store is full).
///
/// # Panics
///
/// The installed body asserts that the scheduler released its exact runtime
/// slot before polling it. The fiber wrapper catches an invariant violation
/// and reports it as the child's `rust_panic` initialization failure.
pub fn spawn_native_fiber<F: NativeFiber>(
    admission: &mut ChildAdmission<'_>,
    mut runtime_receiver: ResidentRuntimeReceiver,
    name: Atom,
    init_args: OffHeapTerm,
    _runtime: &Handle,
) -> Result<NativeChildStart, NativeChildStartError> {
    let init_args = dreamvm_etf::dream_to_etf(init_args.as_term()).map_err(|error| {
        text_start_error(format!(
            "fiber init argument cannot be represented as ETF: {error}"
        ))
    })?;
    // The scheduler thread must not wait here. Return the receiver with the pid;
    // SchedulerNativeSpawner's off-thread bridge waits while subsequent slots
    // poll the coroutine and resolve it.
    let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
    let latch = crate::process_tier::AckLatch::new_async(ack_tx);
    let runtime_latch = latch.clone();
    let fiber = crate::process_tier::prepare_fiber(
        Box::new(move |fib: &mut dreamvm_fiber::Fiber<'_>| {
            let runtime = runtime_receiver
                .take_if_active()
                .expect("a native fiber body runs only after exact activation");
            runtime_latch.bind_runtime(Arc::clone(&runtime));
            let node = crate::Node::assemble_resident(
                &runtime,
                crate::ThreadTierPool::new(crate::DEFAULT_THREAD_CEILING),
            );
            F::run(fib, node, init_args)
        }),
        Some(&name),
        dreamvm_fiber::DEFAULT_STACK_BYTES,
        latch,
    )
    .map_err(|error| text_start_error(format!("fiber spawn failed: {error}")))?;
    let seat = admission
        .seat_fiber(fiber, ChildConfig::new("fiber").registered(name))
        .map_err(|error| text_start_error(format!("fiber spawn failed: {error}")))?;
    Ok(NativeChildStart::pending(seat, ack_rx))
}

/// Register a [`NativeFiber`] as a spawnable native child type.
///
/// `$name` becomes the type atom accepted by `dreamvm:spawn_native/2,3`, and
/// `$ty` implements [`NativeFiber`]. The macro adds one factory to the
/// executable's link-time native-child registry; it does not start a process.
/// Each spawn request starts a new fiber and passes its init term to
/// [`NativeFiber::run`].
///
/// ```ignore
/// register_native_fiber!(doc_watcher, DocWatcher);
/// // => :dreamvm.spawn_native(:doc_watcher, InitArgs)
/// ```
///
/// # Stability
///
/// This API is experimental.
#[macro_export]
macro_rules! register_native_fiber {
    ($name:ident, $ty:ty) => {
        $crate::inventory::submit! {
            $crate::NativeChildType {
                name: stringify!($name),
                factory: |admission, runtime_receiver, name, init_args, rt| {
                    $crate::spawn_native_fiber::<$ty>(
                        admission,
                        runtime_receiver,
                        name,
                        init_args,
                        rt,
                    )
                },
            }
        }
    };
}

/// The installed [`NativeSpawner`]: the scheduler's `SpawnChildRequest` sender
/// plus the runtime handle the spawned host's drive task rides.
///
/// One per scheduler (the sender belongs to exactly one), which is why it is
/// installed through `Scheduler` rather than kept in a process-wide static: a
/// BIF must push to the scheduler it is executing on.
pub struct SchedulerNativeSpawner {
    spawn_child: dreamvm_sched::ChildRequestSender,
    runtime: Handle,
}

impl SchedulerNativeSpawner {
    /// Look a registered type up by name.
    fn lookup(ty: &str) -> Option<&'static NativeChildType> {
        inventory::iter::<NativeChildType>().find(|t| t.name == ty)
    }
}

impl NativeSpawner for SchedulerNativeSpawner {
    fn request_spawn(
        &self,
        origin: NativeSpawnOrigin,
        ty: &str,
        init_args: OffHeapTerm,
        name: Option<Atom>,
    ) -> Result<NativeSpawnFuture, NativeSpawnError> {
        let child = Self::lookup(ty).ok_or_else(|| NativeSpawnError::UnknownType {
            requested: ty.to_owned(),
            known: self.types(),
        })?;
        let authority = origin
            .downcast::<dreamvm_process::NativeSpawnAuthority>()
            .map_err(|_| NativeSpawnError::SchedulerGone)?;
        // The BIF only ever issues a NAMED spawn (`spawn_native/2` defaults the
        // name to the type atom); the erly gen_server home registers the name
        // atomically before `init`, which is the contract the BIF's
        // `{already_started, Pid}` answer relies on.
        let name = name.unwrap_or_else(|| Atom::known(child.name));
        let factory = child.factory;
        let runtime = self.runtime.clone();
        let (init_ack_tx, init_ack_rx) = tokio::sync::oneshot::channel();
        let plan = ChildPlan::new(
            SpawnOpts::default(),
            Box::new(move |admission, runtime_receiver| {
                let NativeChildStart { seat, init_ack } =
                    factory(admission, runtime_receiver, name, init_args, &runtime)
                        .map_err(|error| -> ChildSpawnError { Box::new(error) })?;
                init_ack_tx.send(init_ack).map_err(|_| -> ChildSpawnError {
                    Box::new(NativeChildStartError::from_message(
                        "native init waiter stopped before child admission",
                    ))
                })?;
                Ok(seat)
            }),
        );

        let (request, reply) = SpawnChildRequest::new_async(plan);
        self.spawn_child
            .send(request.bind_native_origin(authority))
            .map_err(|_| NativeSpawnError::SchedulerGone)?;
        Ok(Box::pin(async move {
            let pending = reply
                .await
                .map_err(|_| text_reason("scheduler shut down before the child started"))?
                .map_err(native_child_error_reason)?;
            let init_ack = init_ack_rx.await.map_err(|_| {
                text_reason("scheduler shut down before publishing child init state")
            })?;
            let active = pending
                .activate()
                .await
                .map_err(native_ready_error_reason)?;
            if let Some(init_ack) = init_ack {
                match init_ack.await {
                    Ok(crate::process_tier::InitAck::Ready) => {}
                    Ok(crate::process_tier::InitAck::Failed {
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        reason,
                        cleanup,
                    }) => {
                        drop(active);
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        {
                            if let Some(cleanup) = cleanup {
                                cleanup.wait().await;
                            }
                            return Err(reason.into_off_heap());
                        }
                        #[cfg(feature = "term-heap-kernel-migration")]
                        {
                            let cleanup = cleanup.ok_or_else(|| {
                                text_reason(
                                    "scheduler stopped before publishing the child init failure",
                                )
                            })?;
                            let reason = cleanup.wait_reason().await.map_err(|_| {
                                text_reason(
                                    "scheduler stopped before publishing the child init failure",
                                )
                            })?;
                            return Err(reason.into_off_heap());
                        }
                    }
                    Ok(crate::process_tier::InitAck::FactoryPanicked { message, cleanup }) => {
                        drop(active);
                        if let Some(cleanup) = cleanup {
                            cleanup.wait().await;
                        }
                        return Err(OffHeapTerm::detach(&dreamvm_resources::rust_panic_reason(
                            &message,
                        )));
                    }
                    Err(_) => {
                        drop(active);
                        return Err(text_reason("native child ended before acknowledging init"));
                    }
                }
            }
            let claim = active
                .finish_ready_claim()
                .await
                .map_err(native_ready_error_reason)?;
            claim.consume().map_err(native_ready_error_reason)
        }))
    }

    fn types(&self) -> Vec<String> {
        inventory::iter::<NativeChildType>()
            .map(|t| t.name.to_owned())
            .collect()
    }
}

fn native_child_error_reason(error: ChildSpawnError) -> OffHeapTerm {
    let error = match error.downcast::<NativeChildStartError>() {
        Ok(error) => return error.into_reason(),
        Err(error) => error,
    };
    match error.downcast::<ChildAdmissionError>() {
        Ok(error) => native_admission_error_reason(*error),
        Err(error) => text_reason(error.to_string()),
    }
}

fn native_admission_error_reason(error: ChildAdmissionError) -> OffHeapTerm {
    let reason = match error {
        ChildAdmissionError::ProcessLimit | ChildAdmissionError::AtomLimit => {
            DreamTerm::atom(Atom::known("system_limit"))
        }
        ChildAdmissionError::Name {
            reason: dreamvm_process::NameRegError::NameAlreadyRegistered,
            existing: Some(existing),
            ..
        } => {
            let existing = match existing {
                RegName::Pid(pid) => DreamTerm::pid(pid),
                RegName::Port(port) => DreamTerm::port(port),
            };
            DreamTerm::tuple2(DreamTerm::atom(Atom::known("already_started")), existing)
        }
        ChildAdmissionError::RequesterGone | ChildAdmissionError::LinkFailed => {
            DreamTerm::atom(Atom::known("noproc"))
        }
        ChildAdmissionError::VmStopped | ChildAdmissionError::ActivationFailed => {
            DreamTerm::atom(Atom::known("shutdown"))
        }
        ChildAdmissionError::UnboundLink => DreamTerm::atom(Atom::known("badarg")),
        other => return text_reason(other.to_string()),
    };
    OffHeapTerm::detach(&reason)
}

fn native_ready_error_reason(error: dreamvm_sched::ChildReadyError) -> OffHeapTerm {
    let reason = match error {
        dreamvm_sched::ChildReadyError::LinkFailed => Atom::known("noproc"),
        dreamvm_sched::ChildReadyError::SchedulerGone
        | dreamvm_sched::ChildReadyError::StaleGeneration
        | dreamvm_sched::ChildReadyError::ActivationFailed
        | dreamvm_sched::ChildReadyError::AdmissionIncomplete
        | dreamvm_sched::ChildReadyError::DeliveryFailed
        | dreamvm_sched::ChildReadyError::StartupTerminated => Atom::known("shutdown"),
    };
    OffHeapTerm::detach(&DreamTerm::atom(reason))
}

fn text_reason(message: impl AsRef<str>) -> OffHeapTerm {
    OffHeapTerm::detach(&DreamTerm::binary(message.as_ref().as_bytes().to_vec()))
}

fn text_start_error(message: impl AsRef<str>) -> NativeChildStartError {
    NativeChildStartError::new(text_reason(message))
}

/// Install native child spawning on `sched`.
///
/// After installation, BEAM code can start types from the link-time registry
/// through `dreamvm:spawn_native/2,3`.
pub fn install_native_spawner(sched: &mut Scheduler, runtime: &Handle) {
    let spawner = Arc::new(SchedulerNativeSpawner {
        spawn_child: sched.spawn_child_sender(),
        runtime: runtime.clone(),
    });
    sched.install_native_spawner(spawner as Arc<dyn NativeSpawner>);
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_process::ProcessStatus;
    use dreamvm_term::AtomIndex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    static STALLED: std::sync::Mutex<Option<StalledNativeChild>> = std::sync::Mutex::new(None);

    struct StalledNativeChild {
        drops: Arc<AtomicUsize>,
        receiver: Option<ResidentRuntimeReceiver>,
        ack: Option<tokio::sync::oneshot::Sender<crate::process_tier::InitAck>>,
    }

    struct DropTrackedProcess(Arc<AtomicUsize>);

    impl Drop for DropTrackedProcess {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl dreamvm_rust_process::RustProcess for DropTrackedProcess {
        fn handle_message(&mut self, _msg: DreamTerm) -> Vec<DreamTerm> {
            Vec::new()
        }
    }

    fn stalled_native_child(
        admission: &mut ChildAdmission<'_>,
        runtime_receiver: ResidentRuntimeReceiver,
        name: Atom,
        _init_args: OffHeapTerm,
        _runtime: &Handle,
    ) -> Result<NativeChildStart, NativeChildStartError> {
        let drops = STALLED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .expect("the stalled native test installs its control state")
            .drops
            .clone();
        let seat = admission
            .seat_rust_process(
                DropTrackedProcess(drops),
                ChildConfig::new("stalled-native-child").registered(name),
            )
            .map_err(NativeChildStartError::from_admission)?;
        let (ack, init_ack) = tokio::sync::oneshot::channel();
        let mut stalled = STALLED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stalled = stalled
            .as_mut()
            .expect("the stalled native test retains its control state");
        stalled.receiver = Some(runtime_receiver);
        stalled.ack = Some(ack);
        Ok(NativeChildStart::pending(seat, init_ack))
    }

    inventory::submit! {
        NativeChildType {
            name: "stalled_native_child",
            factory: stalled_native_child,
        }
    }

    fn scheduler(runtime: &Handle) -> Scheduler {
        let mut scheduler = Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        );
        install_native_spawner(&mut scheduler, runtime);
        scheduler
    }

    fn request(
        scheduler: &mut Scheduler,
        caller: &dreamvm_term::Pid,
        name: Atom,
    ) -> NativeSpawnFuture {
        scheduler
            .test_request_native_spawn(
                caller,
                "stalled_native_child",
                OffHeapTerm::detach(&DreamTerm::nil()),
                Some(name),
            )
            .expect("the registered stalled child issues a request")
    }

    fn poll_spawn(future: &mut NativeSpawnFuture) -> Option<dreamvm_bif_traits::NativeSpawnReply> {
        let waker = std::task::Waker::noop();
        let mut context = std::task::Context::from_waker(waker);
        match future.as_mut().poll(&mut context) {
            std::task::Poll::Ready(result) => Some(result),
            std::task::Poll::Pending => None,
        }
    }

    fn registered_pid(scheduler: &Scheduler, name: &Atom) -> Option<dreamvm_term::Pid> {
        match scheduler
            .process_services()
            .whereis_name(&AtomIndex::pack(name.clone(), 0, 0))
        {
            Some(RegName::Pid(pid)) => Some(pid),
            Some(RegName::Port(_)) | None => None,
        }
    }

    fn drive_to_stalled_active(
        scheduler: &mut Scheduler,
        future: &mut NativeSpawnFuture,
        name: &Atom,
    ) -> dreamvm_term::Pid {
        for _ in 0..1_000 {
            assert!(poll_spawn(future).is_none());
            let _ = scheduler.run_one();
            if let Some(pid) = registered_pid(scheduler, name)
                && scheduler
                    .test_with_resident(&pid, |process| {
                        matches!(&process.status, ProcessStatus::Runnable)
                    })
                    .unwrap_or(false)
                && STALLED
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_ref()
                    .is_some_and(|stalled| stalled.ack.is_some())
            {
                assert!(poll_spawn(future).is_none());
                return pid;
            }
            std::thread::yield_now();
        }
        panic!("the native child did not reach its stalled init wait");
    }

    #[test]
    fn native_ready_errors_preserve_beam_terminals() {
        assert_eq!(
            native_ready_error_reason(dreamvm_sched::ChildReadyError::LinkFailed).as_term(),
            &DreamTerm::atom(Atom::known("noproc"))
        );
        for error in [
            dreamvm_sched::ChildReadyError::SchedulerGone,
            dreamvm_sched::ChildReadyError::StaleGeneration,
            dreamvm_sched::ChildReadyError::ActivationFailed,
            dreamvm_sched::ChildReadyError::AdmissionIncomplete,
            dreamvm_sched::ChildReadyError::DeliveryFailed,
            dreamvm_sched::ChildReadyError::StartupTerminated,
        ] {
            assert_eq!(
                native_ready_error_reason(error).as_term(),
                &DreamTerm::atom(Atom::known("shutdown"))
            );
        }
    }

    #[test]
    fn native_future_cancellation_during_init_closes_and_ignores_late_ack() {
        let _test = TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("test runtime builds");
        let mut scheduler = scheduler(runtime.handle());
        let caller = scheduler.test_admit_resident(SpawnOpts::default());
        let baseline = scheduler.test_resident_count();
        let drops = Arc::new(AtomicUsize::new(0));
        *STALLED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(StalledNativeChild {
            drops: Arc::clone(&drops),
            receiver: None,
            ack: None,
        });
        let name = Atom::from_utf8(b"stalled_cancelled_child").expect("test atom");
        let mut future = request(&mut scheduler, &caller, name.clone());
        let pid = drive_to_stalled_active(&mut scheduler, &mut future, &name);

        drop(future);
        for _ in 0..1_000 {
            let _ = scheduler.run_one();
            if !scheduler.is_alive(&pid) {
                break;
            }
        }
        assert!(!scheduler.is_alive(&pid));
        assert_eq!(registered_pid(&scheduler, &name), None);
        assert_eq!(scheduler.test_resident_count(), baseline);
        assert_eq!(drops.load(Ordering::SeqCst), 1);

        let mut stalled = STALLED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("the test retains its stalled control state");
        assert!(
            stalled
                .ack
                .take()
                .expect("the body retains its delayed init ack")
                .send(crate::process_tier::InitAck::Ready)
                .is_err(),
            "a late init acknowledgement cannot revive a cancelled future"
        );
        drop(stalled.receiver.take());
        for _ in 0..4 {
            let _ = scheduler.run_one();
        }
        assert!(!scheduler.is_alive(&pid));
        assert_eq!(registered_pid(&scheduler, &name), None);

        let replacement = scheduler
            .try_test_admit_resident(SpawnOpts::default())
            .expect("cancellation returns the exact +P slot");
        scheduler
            .register_name(AtomIndex::pack(name.clone(), 0, 0), replacement.clone())
            .expect("cancellation returns the registered name");
        scheduler.terminate_process(&replacement, dreamvm_process::ExitReason::Kill);
    }

    #[test]
    fn native_parent_loss_after_activation_returns_noproc() {
        let _test = TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("test runtime builds");
        let mut scheduler = scheduler(runtime.handle());
        let caller = scheduler.test_admit_resident(SpawnOpts::default());
        let drops = Arc::new(AtomicUsize::new(0));
        *STALLED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(StalledNativeChild {
            drops: Arc::clone(&drops),
            receiver: None,
            ack: None,
        });
        let name = Atom::from_utf8(b"stalled_parent_gone").expect("test atom");
        let mut future = request(&mut scheduler, &caller, name.clone());
        let pid = drive_to_stalled_active(&mut scheduler, &mut future, &name);
        scheduler.terminate_process(&caller, dreamvm_process::ExitReason::Kill);
        assert!(
            STALLED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_mut()
                .and_then(|stalled| stalled.ack.take())
                .expect("the body retains its delayed init ack")
                .send(crate::process_tier::InitAck::Ready)
                .is_ok(),
            "the native future still awaits init"
        );

        let result = loop {
            if let Some(result) = poll_spawn(&mut future) {
                break result;
            }
            let _ = scheduler.run_one();
        };
        assert_eq!(
            result
                .expect_err("the dead exact parent rejects ready linking")
                .as_term(),
            &DreamTerm::atom(Atom::known("noproc"))
        );
        assert!(
            !scheduler.is_alive(&pid),
            "the failed ready link is fully reaped before noproc is published"
        );
        let mut stalled = STALLED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("the test retains its stalled control state");
        drop(stalled.receiver.take());
        assert!(!scheduler.is_alive(&pid));
        assert_eq!(registered_pid(&scheduler, &name), None);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}
