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
    fn(&mut Scheduler, Atom, EtfTerm, &Handle) -> Result<ErlPid, ChildSpawnError>;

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
/// **The tier is EXPERIMENTAL** (`09-acceptance.md` element 8 does not gate),
/// and its spawn contract is weaker than the gen_server arm's in one stated way:
/// see [`spawn_native_fiber`].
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
/// ## Why this does NOT await the init handshake
///
/// `Node::spawn_process` (the off-VM route) blocks the caller until the body's
/// first receive verb acks init, so it can answer `InitFailed` / `InitTimeout`.
/// This factory CANNOT: it runs ON the scheduler thread, under `&mut Scheduler`,
/// inside `drain_spawn_child_requests` -- and a fiber is polled BY that same
/// scheduler. The body physically cannot reach its first `recv` until this
/// function returns and the run loop resumes, so awaiting the ack here is a
/// guaranteed deadlock, not a missing feature.
///
/// The consequence is a stated deviation from the gen_server arm, which runs
/// `init` inline and can therefore fail the start: a fiber's
/// `dreamvm:spawn_native` answers `{ok, Pid}` as soon as the pid exists, is
/// named, and is linked. A body that dies before its first receive surfaces as
/// an ordinary EXIT on that link an instant later -- so a supervisor sees a
/// child that started and immediately crashed, rather than a start that failed.
/// Filed in `docs/rust-interop/known-issues.md`.
pub fn spawn_native_fiber<F: NativeFiber>(
    sched: &mut Scheduler,
    name: Atom,
    init_args: EtfTerm,
    _runtime: &Handle,
) -> Result<ErlPid, ChildSpawnError> {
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
        sched.spawn_child_sender(),
        crate::ThreadTierPool::new(crate::DEFAULT_THREAD_CEILING),
    );

    // The init-ack latch fires into a dropped receiver (see above: nobody can
    // wait for it here). `AckLatch::fire` is a no-op when the receiver is gone,
    // so this is inert rather than an error path.
    let (ack_tx, _ack_rx) = std::sync::mpsc::channel();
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

    factory(sched)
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
        let (out_tx, out_rx) = tokio::sync::oneshot::channel();

        let spawn: dreamvm_sched::SpawnChildFactory = Box::new(move |sched: &mut Scheduler| {
            let init_args = erly_etf::decode_with_prefix(&init_args_etf)
                .map_err(|e| -> ChildSpawnError { format!("bad init args: {e}").into() })?;
            let pid = factory(sched, name, init_args, &runtime)?;
            // Link INSIDE the factory, under `&mut Scheduler`, before the reply
            // is sent: `start_link` semantics must hold even if the caller dies
            // between the spawn and the reply reaching it.
            sched.process_table_mut().link(&link_to, &pid);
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
        self.runtime.spawn_blocking(move || {
            blocking_pool.run_tracked(move || {
                let reply = match reply_rx.recv() {
                    Ok(Ok(pid)) => Ok(pid),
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
