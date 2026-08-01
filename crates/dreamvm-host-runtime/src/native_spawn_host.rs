//! The native child-type registry and BEAM-to-Rust spawn bridge.
//!
//! `dreamvm:spawn_native/2,3` reaches the scheduler through the erased
//! [`NativeSpawner`](dreamvm_bif_traits::NativeSpawner) hook installed on the
//! per-scheduler `ProcessTable` by [`install_native_spawner`].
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

use dreamvm_bif_traits::{NativeSpawnError, NativeSpawnReply, NativeSpawner};
use dreamvm_sched::{ChildSpawnError, Scheduler, SpawnChildRequest};
use dreamvm_term::{OffHeapTerm, Pid as DreamPid, Term as DreamTerm};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;
use tokio::runtime::Handle;

/// The spawn action a registered native child type carries: run once, on the
/// scheduler thread, under `&mut Scheduler`.
///
/// The registry erases the concrete `GenServer` or fiber type behind this
/// function pointer.
pub type NativeChildFactory = fn(
    &mut Scheduler,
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
    reason: OffHeapTerm,
}

impl NativeChildStartError {
    /// Wrap an exact detached BEAM reason.
    #[doc(hidden)]
    pub fn new(reason: OffHeapTerm) -> Self {
        Self { reason }
    }

    fn into_reason(self) -> OffHeapTerm {
        self.reason
    }
}

impl std::fmt::Display for NativeChildStartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "native child initialization failed: {}",
            self.reason.as_term()
        )
    }
}

impl std::error::Error for NativeChildStartError {}

/// The scheduler-side half of a native child start.
///
/// Erly-hosted children complete init inline and carry no acknowledgement
/// receiver. Fiber children carry the receiver their first poll will resolve;
/// the off-scheduler spawn bridge waits on it while the scheduler keeps running.
#[doc(hidden)]
pub struct NativeChildStart {
    pid: DreamPid,
    init_ack: Option<std::sync::mpsc::Receiver<crate::process_tier::InitAck>>,
}

impl NativeChildStart {
    /// A child whose init completed inside its spawn factory.
    #[doc(hidden)]
    pub fn ready(pid: DreamPid) -> Self {
        Self {
            pid,
            init_ack: None,
        }
    }

    fn pending(
        pid: DreamPid,
        init_ack: std::sync::mpsc::Receiver<crate::process_tier::InitAck>,
    ) -> Self {
        Self {
            pid,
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
    sched: &mut Scheduler,
    name: Atom,
    init_args: OffHeapTerm,
    runtime: &Handle,
) -> Result<DreamPid, NativeChildStartError> {
    let init_args = dreamvm_etf::dream_to_etf(init_args.as_term()).map_err(|error| {
        text_start_error(format!(
            "gen_server init argument cannot be represented as ETF: {error}"
        ))
    })?;
    let pid = crate::gen_server_host::spawn_raw_gen_server_with_limits::<G>(
        sched,
        Some(name),
        init_args,
        runtime,
        dreamvm_process::PendingWorkLimits::new(),
    )
    .map_err(|error| match error {
        erly_genserver_core::GenServerError::InitFailed { reason } => {
            let reason = dreamvm_etf::etf_to_dream_unindexed(&reason).unwrap_or_else(|error| {
                DreamTerm::binary(
                    format!("gen_server init reason cannot be represented by DREAM: {error}")
                        .into_bytes(),
                )
            });
            NativeChildStartError::new(OffHeapTerm::detach(&reason))
        }
        erly_genserver_core::GenServerError::Substrate(
            dreamvm_node_substrate::SubstrateError::ProcessLimitReached,
        ) => NativeChildStartError::new(OffHeapTerm::detach(&DreamTerm::atom(Atom::known(
            "system_limit",
        )))),
        erly_genserver_core::GenServerError::Substrate(error) => {
            text_start_error(format!("gen_server substrate error: {error}"))
        }
    })?;
    Ok(pid)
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
                factory: |sched, name, init_args, rt| {
                    $crate::raw_native_gen_server_init::<$ty>(sched, name, init_args, rt)
                        .map($crate::NativeChildStart::ready)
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
                factory: |sched, name, init_args, rt| {
                    $crate::spawn_registered_typed_gen_server::<$ty, _, _, _>(
                        sched,
                        name,
                        init_args,
                        rt,
                        $constructor,
                    )
                    .map($crate::NativeChildStart::ready)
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
/// A host which defers fiber polling while moving the scheduler to its final OS
/// thread acknowledges pid, name, and link creation before the body starts.
/// Ordinary spawns wait for the body acknowledgement.
///
/// # Errors
///
/// Returns `Err(NativeChildStartError)` -- an opaque term surfaced to BEAM as
/// `{error, Reason}`, not a discriminated enum -- in three cases: `init_args`
/// cannot be converted from a DREAM term to `erly_etf::Term`; the coroutine
/// factory fails to build (`crate::process_tier::sync_spawn_factory`); or the
/// scheduler has no room to install the fiber's coroutine when the factory
/// runs (e.g. the process table is full).
pub fn spawn_native_fiber<F: NativeFiber>(
    sched: &mut Scheduler,
    name: Atom,
    init_args: OffHeapTerm,
    _runtime: &Handle,
) -> Result<NativeChildStart, NativeChildStartError> {
    let init_args = dreamvm_etf::dream_to_etf(init_args.as_term()).map_err(|error| {
        text_start_error(format!(
            "fiber init argument cannot be represented as ETF: {error}"
        ))
    })?;
    let init_poll_deferred = sched.fiber_polls_deferred();
    // A fiber has no `Env`, so it answers a gen_call through a captured `Node`.
    // That route uses non-blocking scheduler ingress and is safe to call from a
    // body running on the scheduler thread.
    //
    // The thread-tier pool is a fresh default-ceiling semaphore rather than a
    // shared one: the daemon installs no thread tier, and a fiber cannot spawn
    // into one anyway (`Node::spawn_process` blocks its caller, and this caller is
    // the scheduler). It exists to satisfy `Node`'s constructor, and nothing on
    // the fiber path takes a permit from it.
    let node = crate::Node::assemble(
        sched.eval_handle(),
        dreamvm_node_substrate::QueryHandle::new(sched.substrate_query_sender()),
        sched.spawn_child_sender(),
        sched.arc_atom_table(),
        crate::ThreadTierPool::new(crate::DEFAULT_THREAD_CEILING),
    );

    // The scheduler thread must not wait here. Return the receiver with the pid;
    // SchedulerNativeSpawner's off-thread bridge waits while subsequent slots
    // poll the coroutine and resolve it.
    let (ack_tx, ack_rx) = std::sync::mpsc::channel();
    let factory = crate::process_tier::sync_spawn_factory(
        Box::new(move |fib: &mut dreamvm_fiber::Fiber<'_>| F::run(fib, node, init_args)),
        Some(name),
        // The spawn bridge links the child to its caller after this factory
        // returns, so the spec adds no link of its own.
        None,
        false,
        dreamvm_fiber::DEFAULT_STACK_BYTES,
        crate::process_tier::AckLatch::new(ack_tx),
        dreamvm_process::PendingWorkLimits::new(),
    )
    .map_err(|error| text_start_error(format!("fiber spawn failed: {error}")))?;

    factory(sched)
        .map(|pid| {
            if init_poll_deferred {
                // This scheduler will move to its drive thread before polling
                // fibers. Waiting for the body acknowledgement here would prevent
                // that move, so this boot path acknowledges only pid, name, and link
                // creation. Ordinary spawns wait for the body below.
                NativeChildStart::ready(pid)
            } else {
                NativeChildStart::pending(pid, ack_rx)
            }
        })
        .map_err(|error| text_start_error(format!("fiber spawn failed: {error}")))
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
                factory: |sched, name, init_args, rt| {
                    $crate::spawn_native_fiber::<$ty>(sched, name, init_args, rt)
                },
            }
        }
    };
}

/// The installed [`NativeSpawner`]: the scheduler's `SpawnChildRequest` sender
/// plus the runtime handle the spawned host's drive task rides.
///
/// One per scheduler (the sender belongs to exactly one), which is why it is
/// installed on `ProcessTable` rather than kept in a process-wide static: a BIF
/// must push to the scheduler it is executing on.
pub struct SchedulerNativeSpawner {
    spawn_child: std::sync::mpsc::Sender<SpawnChildRequest>,
    runtime: Handle,
    blocking_pool: Arc<dreamvm_resources::blocking_pool::BlockingPoolAccounting>,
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
        ty: &str,
        init_args: OffHeapTerm,
        name: Option<Atom>,
        link_to: DreamPid,
    ) -> Result<tokio::sync::oneshot::Receiver<NativeSpawnReply>, NativeSpawnError> {
        let child = Self::lookup(ty).ok_or_else(|| NativeSpawnError::UnknownType {
            requested: ty.to_owned(),
            known: self.types(),
        })?;
        // The BIF only ever issues a NAMED spawn (`spawn_native/2` defaults the
        // name to the type atom); the erly gen_server home registers the name
        // atomically before `init`, which is the contract the BIF's
        // `{already_started, Pid}` answer relies on.
        let name = name.unwrap_or_else(|| Atom::known(child.name));
        let factory = child.factory;
        let runtime = self.runtime.clone();
        let blocking_pool = Arc::clone(&self.blocking_pool);
        let (init_ack_tx, init_ack_rx) = std::sync::mpsc::channel();
        let (out_tx, out_rx) = tokio::sync::oneshot::channel();
        let initial_link_to = link_to.clone();

        let spawn: dreamvm_sched::SpawnChildFactory = Box::new(move |sched: &mut Scheduler| {
            let started = factory(sched, name, init_args, &runtime)
                .map_err(|error| -> ChildSpawnError { Box::new(error) })?;
            let pid = started.pid;
            // Inline-init homes can link now. A fiber must not link until its
            // asynchronous init acknowledgement succeeds: a pre-ack failure is
            // a start failure and must not kill the caller as a later crash.
            if started.init_ack.is_none() {
                sched.process_table_mut().link(&initial_link_to, &pid);
            }
            let _ = init_ack_tx.send(started.init_ack);
            Ok(pid)
        });

        let (request, reply_rx) = SpawnChildRequest::new_blocking(spawn);
        self.spawn_child
            .send(request)
            .map_err(|_| NativeSpawnError::SchedulerGone)?;

        // Bridge the scheduler's blocking reply channel onto the oneshot the BIF
        // traps over. The scheduler answers `reply_tx` at its next slot boundary;
        // this blocking task is the only thing that waits, and it is NOT the
        // scheduler thread.
        let spawn_child = self.spawn_child.clone();
        self.runtime.spawn_blocking(move || {
            blocking_pool.run_tracked(move || {
                let (reply, lease) = match reply_rx.recv() {
                    Ok(Ok(lease)) => {
                        let pid = lease.pid().clone();
                        let initialized = match init_ack_rx.recv() {
                            Ok(None) => Ok(pid.clone()),
                            Ok(Some(ack_rx)) => match ack_rx.recv() {
                                Ok(crate::process_tier::InitAck::Ready) => {
                                    // Complete start_link on the scheduler only
                                    // after init succeeds, and still before the BIF
                                    // receives `{ok, Pid}`.
                                    let child = pid.clone();
                                    let parent = link_to.clone();
                                    let link_factory: dreamvm_sched::SpawnChildFactory =
                                        Box::new(move |sched: &mut Scheduler| {
                                            if sched.process_table_mut().link(&parent, &child) {
                                                Ok(child.clone())
                                            } else {
                                                if sched.process_table().is_alive(&child) {
                                                    sched.terminate_process(
                                                        &child,
                                                        dreamvm_process::ExitReason::Kill,
                                                    );
                                                }
                                                Err("native fiber or caller exited during init"
                                                    .into())
                                            }
                                        });
                                    let (request, link_rx) =
                                        SpawnChildRequest::new_blocking(link_factory);
                                    if spawn_child.send(request).is_err() {
                                        Err(text_reason(
                                            "scheduler shut down before linking the child",
                                        ))
                                    } else {
                                        match link_rx.recv() {
                                            Ok(Ok(linked)) => {
                                                let linked = linked.claim();
                                                Ok(linked)
                                            }
                                            Ok(Err(error)) => Err(text_reason(error.to_string())),
                                            Err(_) => Err(text_reason(
                                                "scheduler shut down before linking the child",
                                            )),
                                        }
                                    }
                                }
                                Ok(crate::process_tier::InitAck::Failed(reason)) => {
                                    Err(reason.into_off_heap())
                                }
                                Err(_) => {
                                    Err(text_reason("native fiber ended before acknowledging init"))
                                }
                            },
                            Err(_) => Err(text_reason(
                                "scheduler shut down before publishing child init state",
                            )),
                        };
                        (initialized, Some(lease))
                    }
                    Ok(Err(error)) => {
                        let reason = match error.downcast::<NativeChildStartError>() {
                            Ok(error) => error.into_reason(),
                            Err(error) => text_reason(error.to_string()),
                        };
                        (Err(reason), None)
                    }
                    Err(_) => (
                        Err(text_reason("scheduler shut down before the child started")),
                        None,
                    ),
                };
                let claim = reply.is_ok();
                let delivered = out_tx.send(reply).is_ok();
                if claim && delivered {
                    let lease = lease.expect("a successful spawn retains its lease");
                    let _ = lease.claim();
                }
            });
        });

        Ok(out_rx)
    }

    fn types(&self) -> Vec<String> {
        inventory::iter::<NativeChildType>()
            .map(|t| t.name.to_owned())
            .collect()
    }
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
        blocking_pool: Arc::clone(&sched.vm_registries().blocking_pool),
    });
    sched
        .process_table_mut()
        .set_native_spawner(spawner as Arc<dyn NativeSpawner>);
}
