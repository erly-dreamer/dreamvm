//! The runtime child-spawn seam for a tokio-hosted supervisor (v0.8 C1).
//!
//! A DREAM Rust supervisor (`dreamvm-host-runtime`'s `spawn_supervisor`) runs its
//! restart logic on a tokio drive task holding only a push-only
//! `DreamSubstrateTx`. But spawning / restarting a real supervised child (a
//! gen_server `RustProcess`) needs `&mut Scheduler` -- `spawn_rust_process` +
//! `install_rust_host` + `register_name` -- which the tokio task cannot hold
//! (the `ProcessTable` is owned by the scheduler thread by value, ADR 0014).
//! `DreamSubstrateTx::spawn_local` only mints a bare pid with no process-table
//! slot, so a monitored / crashable / restartable child cannot be created off
//! the scheduler thread.
//!
//! This is the request/reply round-trip that closes that gap, built as the exact
//! sibling of the ADR-0015 [`SubstrateQuery`](dreamvm_node_substrate::SubstrateQuery)
//! `is_process_alive` handshake: the supervisor task pushes a
//! [`SpawnChildRequest`] carrying a factory closure + a one-shot reply, blocks
//! the drive-task thread on the reply, and the scheduler runs the factory under
//! its `&mut Scheduler` at the next slot boundary
//! (`Scheduler::drain_spawn_child_requests`). Blocking the drive-task thread is
//! sound for the same reason the query handshake's block is: it is a DIFFERENT
//! thread than the scheduler (no deadlock), and supervisor (re)starts are a
//! low-frequency lifecycle event, not a hot path.
//!
//! The factory names [`Scheduler`], so this type lives in `dreamvm-sched`
//! (not `dreamvm-node-substrate`, which must stay below the scheduler) -- the
//! consumer, `dreamvm-host-runtime`, is layered ABOVE `dreamvm-sched` and can
//! name it.

use erly_symbols::Pid as ErlPid;

use crate::Scheduler;

/// The spawn action a [`SpawnChildRequest`] carries: run once, on the scheduler
/// thread, with `&mut Scheduler`, returning the spawned child's pid or a
/// failure reason.
pub type SpawnChildFactory = Box<dyn FnOnce(&mut Scheduler) -> Result<ErlPid, String> + Send>;

/// A request to spawn a supervised child process on the scheduler thread.
///
/// The `factory` is invoked once, under `&mut Scheduler`, by
/// [`Scheduler::drain_spawn_child_requests`]; its returned pid (or error reason)
/// is sent back on `reply`. A supervisor's start / restart closure builds one of
/// these (the factory calling `spawn_gen_server::<ChildG>`), pushes it onto the
/// scheduler's `spawn_child_sender()`, and blocks on `reply`.
pub struct SpawnChildRequest {
    /// The spawn action, run once on the scheduler thread with `&mut Scheduler`.
    /// Returns the spawned child's pid, or a human-readable failure reason (an
    /// `init` failure, a name collision) the supervisor turns into a
    /// `ChildStartFailed` + a deferred retry.
    pub factory: SpawnChildFactory,
    /// The one-shot reply channel the scheduler answers on.
    pub reply: std::sync::mpsc::Sender<Result<ErlPid, String>>,
}
