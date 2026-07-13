//! The native child-type registry and the daemon's spawn seam (v0.8).
//!
//! This is the half of the reachability unblock that lives where `Scheduler` is
//! nameable. `dreamvm:spawn_native/2,3` (a `#[bif]` in `dreamvm-bif-erlang`,
//! far below the scheduler) reaches it through the erased
//! [`NativeSpawner`](dreamvm_bif_traits::NativeSpawner) hook installed on the
//! per-scheduler `ProcessTable` by [`install_native_spawner`].
//!
//! ## Registering a spawnable type
//!
//! A native crate declares its spawnable service types at link time, the same
//! way `#[bif]` and `#[resource]` declare theirs -- no first-party VM source is
//! edited to add one:
//!
//! ```ignore
//! dreamvm_host_runtime::register_native_gen_server!(my_planner, MyPlanner);
//! ```
//!
//! The macro submits a [`NativeChildType`] whose factory closes over the
//! concrete `G: GenServer`, so the type parameter is erased at registration and
//! the BIF never needs to name it.

use std::sync::Arc;

use dreamvm_bif_traits::{NativeSpawnError, NativeSpawnReply, NativeSpawner};
use dreamvm_sched::{ChildSpawnError, Scheduler, SpawnChildRequest};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, Pid as ErlPid};
use tokio::runtime::Handle;

/// The spawn action a registered native child type carries: run once, on the
/// scheduler thread, under `&mut Scheduler`.
///
/// Erased over the concrete `GenServer` (or other host) type -- that is the
/// whole point of the registry.
pub type NativeChildFactory =
    fn(&mut Scheduler, Atom, EtfTerm, &Handle) -> Result<NativeChildStart, ChildSpawnError>;

/// The scheduler-side half of a native child start.
///
/// Erly-hosted children complete init inline and carry no acknowledgement
/// receiver. Fiber children carry the receiver their first poll will resolve;
/// the off-scheduler spawn bridge waits on it while the scheduler keeps running.
#[doc(hidden)]
pub struct NativeChildStart {
    pid: ErlPid,
    init_ack: Option<std::sync::mpsc::Receiver<crate::process_tier::InitAck>>,
}

impl NativeChildStart {
    /// A child whose init completed inside its spawn factory.
    #[doc(hidden)]
    pub fn ready(pid: ErlPid) -> Self {
        Self {
            pid,
            init_ack: None,
        }
    }

    fn pending(
        pid: ErlPid,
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
/// hardcoded static array so a native crate registers its own types by being
/// linked in -- the same discipline the BIF and resource registries follow.
pub struct NativeChildType {
    /// The atom `dreamvm:spawn_native/2,3` names this type by.
    pub name: &'static str,
    /// The factory that spawns one.
    pub factory: NativeChildFactory,
}

inventory::collect!(NativeChildType);

/// Register a `GenServer` as a spawnable native child type.
///
/// `$name` is the atom BEAM code spawns it by; `$ty` is the Rust type.
///
/// ```ignore
/// register_native_gen_server!(my_planner, MyPlanner);
/// // => :dreamvm.spawn_native(:my_planner, init_args)
/// ```
#[macro_export]
macro_rules! register_native_gen_server {
    ($name:ident, $ty:ty) => {
        $crate::inventory::submit! {
            $crate::NativeChildType {
                name: stringify!($name),
                factory: |sched, name, init_args, rt| {
                    $crate::spawn_gen_server::<$ty>(sched, name, init_args, rt)
                        .map($crate::NativeChildStart::ready)
                        .map_err(|e| -> $crate::ChildSpawnError {
                            format!("{}: gen_server start failed: {e}", stringify!($name)).into()
                        })
                },
            }
        }
    };
}

/// Register a [`TypedGenServer`](crate::TypedGenServer) for BEAM child specs.
///
/// The constructor receives the `EtfTerm` passed to `dreamvm:spawn_native/2,3`
/// and returns the Rust service value or a BEAM error term. It must be a function
/// item or non-capturing closure because the registration is collected at link
/// time.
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
                    $crate::spawn_registered_typed_gen_server::<$ty, _>(
                        sched,
                        name,
                        init_args,
                        rt,
                        $constructor,
                    )
                    .map($crate::NativeChildStart::ready)
                    .map_err(|e| -> $crate::ChildSpawnError {
                        format!(
                            "{}: typed gen_server start failed: {e}",
                            stringify!($name)
                        )
                        .into()
                    })
                },
            }
        }
    };
}

// ---------------------------------------------------------------------------
// The FIBER arm of the registry (v0.8 E5, acceptance element 8)
// ---------------------------------------------------------------------------

/// A fiber-tier (Home 2) service that BEAM code can spawn by name, the way
/// [`register_native_gen_server!`](crate::register_native_gen_server) makes a
/// gen_server spawnable.
///
/// The body is blocking-STYLE straight-line Rust on a VM-owned coroutine stack,
/// polled IN the scheduler: it waits on its mailbox with the [`Fiber`] receive
/// verbs and returns `Result<(), ExitReason>` (the return value IS the exit
/// reason). It is handed a [`Node`] because a fiber has no `Env` in this
/// increment, so it answers a `Delivery::Call` off-`Env` through
/// `ReplyTo::reply_via` -- exactly the async/thread-tier idiom
/// (`process_tier_sync.rs`).
///
/// `init_args` is the term the `dreamvm:spawn_native/2,3` caller passed, i.e.
/// whatever the Elixir child spec named -- the same argument a `GenServer`'s
/// `init/1` would receive.
///
/// **The tier is EXPERIMENTAL** (`09-acceptance.md` element 8 does not gate).
/// See [`spawn_native_fiber`] for the daemon boot-phase exception to its init
/// handshake.
pub trait NativeFiber: 'static {
    /// The fiber body. Runs until it returns; a returned `Err(reason)` is an
    /// abnormal exit that reaches links and monitors.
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
/// This factory runs ON the scheduler thread, under `&mut Scheduler`, inside
/// `drain_spawn_child_requests`; waiting here would deadlock because the fiber
/// is polled by that same scheduler. It therefore returns the pid plus the init
/// receiver. `SchedulerNativeSpawner` hands the pid back to an off-scheduler
/// blocking task, which waits while subsequent scheduler slots poll the body.
/// A successful ack schedules the link on the scheduler and only then resolves
/// the BIF's trap with `{ok, Pid}`. A pre-ack body error resolves `{error,
/// Reason}` without ever linking the failed child to its caller.
///
/// ADR 0033's daemon boot relocation is the deliberate exception. While fiber
/// polls are deferred, the coroutine must remain unstarted until the scheduler
/// reaches its final OS thread; waiting for the body would wedge the boot phase
/// that must finish before that move. In that phase only, the bridge acknowledges
/// pid/name/link creation before body init. The broader boot-thread limitation is
/// tracked in `docs/rust-interop/known-issues.md`.
pub fn spawn_native_fiber<F: NativeFiber>(
    sched: &mut Scheduler,
    name: Atom,
    init_args: EtfTerm,
    _runtime: &Handle,
) -> Result<NativeChildStart, ChildSpawnError> {
    let init_poll_deferred = sched.fiber_polls_deferred();
    // The fiber's reply route. A fiber has no `Env`, so it answers a gen_call
    // through a captured `Node` -- whose `deliver` is a NON-BLOCKING `try_send`
    // onto the scheduler ingress, which is what makes it legal to call from a
    // body running on the scheduler thread.
    //
    // The thread-tier pool is a fresh default-ceiling semaphore rather than a
    // shared one: the daemon installs no thread tier, and a fiber cannot spawn
    // into one anyway (`Node::spawn_process` blocks its caller, and this caller is
    // the scheduler). It exists to satisfy `Node`'s constructor, and nothing on
    // the fiber path takes a permit from it.
    let node = crate::Node::new(
        sched.eval_handle(),
        dreamvm_node_substrate::QueryHandle::new(sched.substrate_query_sender()),
        sched.spawn_child_sender(),
        crate::ThreadTierPool::new(crate::DEFAULT_THREAD_CEILING),
    );

    // The scheduler thread must not wait here. Return the receiver with the pid;
    // SchedulerNativeSpawner's off-thread bridge waits while subsequent slots
    // poll the coroutine and resolve it.
    let (ack_tx, ack_rx) = std::sync::mpsc::channel();
    let factory = crate::process_tier::sync_spawn_factory(
        Box::new(move |fib: &mut dreamvm_fiber::Fiber<'_>| F::run(fib, node, init_args)),
        name,
        // The C1 seam links the child to the caller itself, after the factory
        // returns, so the spec adds no link of its own.
        None,
        false,
        dreamvm_fiber::DEFAULT_STACK_BYTES,
        crate::process_tier::AckLatch::new(ack_tx),
    )
    .map_err(|e| -> ChildSpawnError { format!("fiber spawn failed: {e}").into() })?;

    factory(sched).map(|pid| {
        if init_poll_deferred {
            // ADR 0033: the daemon will move this Scheduler to another OS
            // thread after boot, so the coroutine must remain unstarted until
            // that final thread claims it. Waiting for its body ack would make
            // boot wait for the move that boot itself prevents. This is the one
            // explicit early-ack exception; ordinary runtime spawns take the
            // pending path below.
            NativeChildStart::ready(pid)
        } else {
            NativeChildStart::pending(pid, ack_rx)
        }
    })
}

/// Register a [`NativeFiber`] as a spawnable native child type -- the fiber-tier
/// twin of [`register_native_gen_server!`](crate::register_native_gen_server).
///
/// ```ignore
/// register_native_fiber!(doc_watcher, DocWatcher);
/// // => :dreamvm.spawn_native(:doc_watcher, InitArgs)
/// ```
///
/// Experimental: the fiber tier does not gate v0.8 (`09-acceptance.md`).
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
        init_args_etf: Vec<u8>,
        name: Option<Atom>,
        link_to: ErlPid,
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

        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        let (init_ack_tx, init_ack_rx) = std::sync::mpsc::channel();
        let (out_tx, out_rx) = tokio::sync::oneshot::channel();
        let initial_link_to = link_to.clone();

        let spawn: dreamvm_sched::SpawnChildFactory = Box::new(move |sched: &mut Scheduler| {
            let init_args = erly_etf::decode_with_prefix(&init_args_etf)
                .map_err(|e| -> ChildSpawnError { format!("bad init args: {e}").into() })?;
            let started = factory(sched, name, init_args, &runtime)?;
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

        self.spawn_child
            .send(SpawnChildRequest {
                factory: spawn,
                reply: reply_tx,
            })
            .map_err(|_| NativeSpawnError::SchedulerGone)?;

        // Bridge the scheduler's blocking reply channel onto the oneshot the BIF
        // traps over. The scheduler answers `reply_tx` at its next slot boundary;
        // this blocking task is the only thing that waits, and it is NOT the
        // scheduler thread.
        let spawn_child = self.spawn_child.clone();
        self.runtime.spawn_blocking(move || {
            blocking_pool.run_tracked(move || {
                let reply = match reply_rx.recv() {
                    Ok(Ok(pid)) => match init_ack_rx.recv() {
                        Ok(None) => Ok(pid),
                        Ok(Some(ack_rx)) => match ack_rx.recv() {
                            Ok(crate::process_tier::InitAck::Ready) => {
                                // Complete start_link on the scheduler only
                                // after init succeeds, and still before the BIF
                                // receives `{ok, Pid}`.
                                let (link_tx, link_rx) = std::sync::mpsc::channel();
                                let child = pid.clone();
                                let parent = link_to.clone();
                                let link_factory: dreamvm_sched::SpawnChildFactory =
                                    Box::new(move |sched: &mut Scheduler| {
                                        if sched.process_table_mut().link(&parent, &child) {
                                            Ok(child)
                                        } else {
                                            if sched.process_table().is_alive(&child) {
                                                sched.process_table_mut().exit_process(
                                                    &child,
                                                    dreamvm_process::ExitReason::Kill,
                                                );
                                            }
                                            Err("native fiber or caller exited during init".into())
                                        }
                                    });
                                if spawn_child
                                    .send(SpawnChildRequest {
                                        factory: link_factory,
                                        reply: link_tx,
                                    })
                                    .is_err()
                                {
                                    Err("scheduler shut down before linking the child".to_owned())
                                } else {
                                    match link_rx.recv() {
                                        Ok(Ok(linked_pid)) => Ok(linked_pid),
                                        Ok(Err(e)) => Err(e.to_string()),
                                        Err(_) => {
                                            Err("scheduler shut down before linking the child"
                                                .to_owned())
                                        }
                                    }
                                }
                            }
                            Ok(crate::process_tier::InitAck::Failed(reason)) => {
                                Err(reason.into_raw().to_string())
                            }
                            Err(_) => {
                                Err("native fiber ended before acknowledging init".to_owned())
                            }
                        },
                        Err(_) => {
                            Err("scheduler shut down before publishing child init state".to_owned())
                        }
                    },
                    Ok(Err(e)) => Err(e.to_string()),
                    Err(_) => Err("scheduler shut down before the child started".to_owned()),
                };
                let _ = out_tx.send(reply);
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

/// Install the native child-spawn seam on `sched`, making
/// `dreamvm:spawn_native/2,3` (and every native substrate behind it) reachable
/// from BEAM code running in the daemon.
///
/// Called at daemon boot alongside `install_native_file_server_2` /
/// `install_native_erpc_host` / `install_native_io_host` /
/// `install_native_code_host` -- the same `&mut Scheduler` seam, one more
/// install.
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
