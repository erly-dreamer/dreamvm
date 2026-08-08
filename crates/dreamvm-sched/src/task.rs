//! Scheduler-owned execution state for one BEAM process.
//!
//! [`Task`] combines interpreter state with the immutable code generation and
//! scheduling metadata needed to run a process. Its lifecycle record remains
//! in `ProcessTable`: heap, mailbox, links, monitors, flags, and status are not
//! duplicated here. `dreamvm-sched` is the layer that composes those records
//! because the process and interpreter crates do not depend on each other.

use std::sync::Arc;

use dreamvm_interp::{ProcessImpl, SchedulingPolicy};
use dreamvm_ir::DreamModule;
use dreamvm_term::Pid;

use crate::Priority;

/// Per-process execution state held by `Pool<P>`.
///
/// The scheduler picks a runnable task from the run queue, borrows it
/// mutably to drive `Dispatcher::run()`, and then inspects `ProcessTable`
/// for the lifecycle outcome. Lifecycle state (status, mailbox, links,
/// monitors, flags) is the canonical record in `ProcessTable`; `Task<P>`
/// holds only the execution-side state needed for one scheduler slot.
pub struct Task<P: SchedulingPolicy> {
    /// Canonical pid used to correlate the task with its lifecycle record.
    pub(crate) pid: Pid,

    /// Interpreter execution state: registers, call stack, IP, reduction
    /// counter. Mutated exclusively by `Dispatcher::run()` during a slot.
    pub interp: ProcessImpl<P>,

    /// The loaded module this task executes against.
    ///
    /// Tasks from the same code generation share this immutable value. Loading
    /// a new generation replaces the registry entry without changing tasks
    /// that still execute the old generation.
    pub(crate) module: Arc<DreamModule>,

    /// The priority at which this task is queued.
    ///
    /// The pool updates this from the process flag before queue placement and
    /// uses it again when a yielded or woken task is enqueued.
    pub priority: Priority,

    /// Owning scheduler's slot clock when the latest migration completed.
    ///
    /// The migration grant path uses this to keep a newly installed task on its
    /// new scheduler long enough to make progress instead of immediately moving
    /// it back. `None` means the task has not migrated.
    pub migrated_at_slot: Option<u64>,

    /// Whether `system_profile(runnable_procs)` currently counts this task as
    /// active.
    ///
    /// OTP emits a `{profile, Pid, active|inactive, ...}` message only at a
    /// true runnable-to-non-runnable transition, not on every context switch
    /// (`profile_runnable_proc` in `erl_process.c`). This edge state suppresses
    /// a false inactive/active pair when reduction exhaustion re-enqueues a
    /// process that remains runnable.
    ///
    /// Emit sites first check whether runnable-process profiling is enabled, so
    /// ordinary scheduling does not read or update this field.
    pub(crate) profile_runnable: bool,
}

/// Scheduler task fields admitted to one process-GC inventory.
#[doc(hidden)]
pub(crate) struct TaskGcRootParts<'roots, P: SchedulingPolicy> {
    /// Interpreter-owned execution roots.
    pub(crate) interp: &'roots mut ProcessImpl<P>,
    /// Proof that the remaining task fields are identity or metadata only.
    pub(crate) detached: TaskDetachedRootAuthority,
}

/// Owner-minted proof for scheduler task fields outside interpreter state.
///
/// The token is sealed inside this module. [`Task::split_gc_roots`] mints it
/// only after exhaustively destructuring the owning task record.
#[doc(hidden)]
pub(crate) struct TaskDetachedRootAuthority {
    _private: (),
}

impl TaskDetachedRootAuthority {
    pub(crate) fn acknowledge(&self) {}
}

impl<P: SchedulingPolicy> Task<P> {
    /// Create a new task.
    ///
    /// The caller must set `interp.ip` to the entry offset and register the
    /// process in `ProcessTable` before its first slot runs.
    ///
    /// Lifecycle state for this process lives in `ProcessTable`; `Task` does
    /// not own a `Process` copy. The scheduler accesses lifecycle state via
    /// `process_table().get(pid)`.
    pub(crate) fn new(
        pid: Pid,
        interp: ProcessImpl<P>,
        module: Arc<DreamModule>,
        priority: Priority,
    ) -> Self {
        Self {
            pid,
            interp,
            module,
            priority,
            migrated_at_slot: None,
            profile_runnable: false,
        }
    }

    /// Split this task at the scheduler's process-GC ownership seam.
    ///
    /// The exhaustive pattern prevents a future term-bearing task field from
    /// sitting beside `interp` without an explicit inventory decision.
    pub(crate) fn split_gc_roots(&mut self) -> TaskGcRootParts<'_, P> {
        let Self {
            pid,
            interp,
            module,
            priority,
            migrated_at_slot,
            profile_runnable,
        } = self;
        let _: &Pid = pid;
        let _: &Arc<DreamModule> = module;
        let _: &Priority = priority;
        let _: &Option<u64> = migrated_at_slot;
        let _: &bool = profile_runnable;
        TaskGcRootParts {
            interp,
            detached: TaskDetachedRootAuthority { _private: () },
        }
    }
}
