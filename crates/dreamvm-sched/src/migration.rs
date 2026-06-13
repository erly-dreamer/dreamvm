//! Cross-table process migration handoff (multi-scheduler M1).
//!
//! A migration moves one live process `P` from a victim scheduler `V`'s tables
//! to a thief scheduler `T`'s tables. In DREAM a run-queue entry is only a pid;
//! the data the entry refers to -- the [`Task`] (interp state: registers, call
//! stack, IP, fcalls) in `V`'s [`Pool`](crate::Pool) and the
//! [`dreamvm_process::Process`] (lifecycle: heap, mailbox, links, monitors,
//! signal queue, flags, status) in `V`'s [`ProcessTable`](dreamvm_process::ProcessTable)
//! -- live **by value** in `V`'s owned, lock-free structures (ADR 0014). So a
//! coherent steal in DREAM is not a pointer swap (OTP's model) but a **physical
//! cross-thread move of two owned records**.
//!
//! The move travels over the *same* R2 cross-scheduler inbox the
//! [`CrossSchedSignal`](dreamvm_resources::cross_sched::CrossSchedSignal) surface
//! already uses, as one heavier variant: the victim packs the two records into a
//! [`MigratableProcess`], wraps it in the opaque
//! [`MigrationPayload`](dreamvm_resources::cross_sched::MigrationPayload) trait
//! object the layer-5 transport carries without inspecting, and enqueues a
//! `CrossSchedSignal::Migrate` onto the thief's inbox. The thief downcasts back
//! to `MigratableProcess` at its drain and installs the records under its own
//! `&mut`. See `docs/design/scheduler-migration.md` (the M1 chunk).
//!
//! # Why a concrete payload behind a `dyn` trait object
//!
//! `Process` (layer 6) and `Task` (layer 7) cannot be named by
//! `dreamvm-resources` (layer 5), where the inbox transport lives. The transport
//! therefore carries `Box<dyn MigrationPayload + Send>` -- a marker trait defined
//! at layer 5 and implemented here by the concrete `MigratableProcess` that owns
//! both records. This reuses the one inbox notify/drain seam (the design's
//! decided default over a dedicated typed migration channel, which would double
//! the slot-boundary drain seams for a downcast the v0.6 migration frequency
//! makes negligible). The `dyn`-to-concrete downcast at the drain is one
//! `Box<dyn Any>::downcast` per handoff -- a rare event by construction.

use dreamvm_interp::Process as InterpProcess;
use dreamvm_process::Process as LifecycleProcess;
use dreamvm_resources::cross_sched::MigrationPayload;
use dreamvm_term::Pid;

use crate::Task;
use crate::queue::Priority;

/// The two owned records that travel in a [`CrossSchedSignal::Migrate`] handoff
/// (multi-scheduler M1).
///
/// Packed by the victim under its `&mut` (removing the [`LifecycleProcess`] from
/// its `ProcessTable` and the [`Task`] from its `Pool`), carried opaquely over
/// the inbox, and installed by the thief under its `&mut`. Everything a process
/// is -- mailbox, signal queue, links, monitors, flags, status, and its full
/// interp execution state -- lives *in* these two records, so it all follows the
/// process to its new home with zero rewriting (identities are
/// location-independent: a link/monitor names a pid/ref, not a table slot).
///
/// [`CrossSchedSignal::Migrate`]: dreamvm_resources::cross_sched::CrossSchedSignal::Migrate
pub struct MigratableProcess {
    /// The pid being migrated -- the routing key and the override-directory key.
    pub pid: Pid,
    /// The lifecycle record (heap, mailbox, signal queue, links, monitors,
    /// flags, status). Boxed so the trait object stays a thin pointer and the
    /// `CrossSchedSignal` enum's other (pid-sized) variants are not bloated by a
    /// heavy inline `Process`.
    pub process: Box<LifecycleProcess>,
    /// The execution record (interp state + module + entry atom + priority). At
    /// v0.6 only `Task<LatencyPolicy>` exists, so the handoff carries the
    /// concrete `LatencyPolicy` task. The module is an `Arc<DreamModule>` --
    /// shared immutable code, OTP's absolute-code-pointer analogue -- so the
    /// `Task` move clones the `Arc` (cheap), not the module bytes.
    pub task: Box<Task<crate::LatencyPolicy>>,
    /// Whether `P` was on `V`'s run queue (steal only ever migrates runnable
    /// processes; a parked / `Waiting` / `TrapWaiting` process is never a steal
    /// candidate). `T` enqueues `P` iff `runnable`.
    pub runnable: bool,
}

impl MigratableProcess {
    /// Pack the two records (and the runnable flag) into the migratable envelope.
    pub fn new(
        pid: Pid,
        process: LifecycleProcess,
        task: Task<crate::LatencyPolicy>,
        runnable: bool,
    ) -> Self {
        MigratableProcess {
            pid,
            process: Box::new(process),
            task: Box::new(task),
            runnable,
        }
    }

    /// The interp execution state, for installers that need to re-seat it.
    pub fn interp(&self) -> &InterpProcess {
        &self.task.interp
    }

    /// The priority the task was queued at (re-enqueued at the same priority on
    /// the thief's run queue so migration does not perturb scheduling fairness).
    pub fn priority(&self) -> Priority {
        self.task.priority
    }
}

impl std::fmt::Debug for MigratableProcess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MigratableProcess")
            .field("pid", &self.pid)
            .field("runnable", &self.runnable)
            .finish_non_exhaustive()
    }
}

impl MigrationPayload for MigratableProcess {
    fn target_pid(&self) -> &Pid {
        &self.pid
    }

    fn as_any(self: Box<Self>) -> Box<dyn std::any::Any> {
        self
    }

    fn clone_box(&self) -> Box<dyn MigrationPayload + Send> {
        // Migration signals are never cloned in production (one handoff, moved
        // once). `Process` / `Task` are deliberately not `Clone` (a process is a
        // single-owner record; cloning one would duplicate identity). This impl
        // exists solely so `CrossSchedSignal`'s `#[derive(Clone)]` type-checks;
        // calling it is a contract violation, not a recoverable path.
        panic!(
            "MigratableProcess must never be cloned: a migration handoff moves \
             the single-owner records exactly once (clone would duplicate a \
             live process's identity)"
        );
    }
}
