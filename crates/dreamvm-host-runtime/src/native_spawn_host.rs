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
        ::inventory::submit! {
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

/// Register a [`TypedGenServer`](crate::TypedGenServer) as a spawnable native
/// child type -- the typed (C2b) twin of
/// [`register_native_gen_server!`](crate::register_native_gen_server).
///
/// Exactly as [`spawn_typed_gen_server`](crate::spawn_typed_gen_server) is a
/// wrapper over `spawn_gen_server`, this hosts `$ty` through the
/// [`TypedAdapter`](crate::TypedAdapter) so a service written against the codec
/// registers without naming the adapter itself.
///
/// ```ignore
/// register_native_typed_gen_server!(pool_manager, PoolManager);
/// // => :dreamvm.spawn_native(:pool_manager, InitArgs)
/// ```
#[macro_export]
macro_rules! register_native_typed_gen_server {
    ($name:ident, $ty:ty) => {
        $crate::register_native_gen_server!($name, $crate::TypedAdapter<$ty>);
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
            let reply = match reply_rx.recv() {
                Ok(Ok(pid)) => Ok(pid),
                Ok(Err(e)) => Err(e.to_string()),
                Err(_) => Err("scheduler shut down before the child started".to_owned()),
            };
            let _ = out_tx.send(reply);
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
    });
    sched
        .process_table_mut()
        .set_native_spawner(spawner as Arc<dyn NativeSpawner>);
}
