//! `Task<P>` -- the per-process execution state for the scheduler.
//!
//! `Task<P>` holds the execution-side state the scheduler needs to drive a
//! process slot: the interpreter, the module, the entry function atom, and
//! the priority. Lifecycle state (heap, mailbox, links, monitors, flags,
//! status) lives in `ProcessTable`, accessed via
//! `self.scheduler.process_table().get(pid)`.
//!
//! # Why no `Process` field?
//!
//! `dreamvm-process` (layer 6) and `dreamvm-interp` (layer 7) cannot depend
//! on each other without a layer violation (ADR 0001). The scheduler at
//! layer 7 is the correct composition point. Carrying a separate `Process`
//! copy inside `Task` created a dual-record problem: the table's copy is
//! authoritative; the task's copy was never read, only written, and was
//! constructed with discarded `SpawnOpts` anyway. Removed in B2 fix pass.
//!
//! # What each field owns
//!
//! - `pid`: canonical `dreamvm_term::Pid` for fast identity access without
//!   borrowing either sub-struct.
//! - `interp`: the `ProcessImpl<P>` carrying registers, call stack, IP,
//!   and `fcalls`. Mutated exclusively by `Dispatcher::run()` during a slot.
//! - `module`: the loaded `DreamModule` the process executes against.
//! - `entry_fn`: the atom index of the top-level function this task runs.
//!   At v0.2, used to resolve the entry IP at spawn time. On resume after
//!   a yield (v0.3+) the dispatcher resumes from `interp.ip`.
//! - `priority`: the priority at which this task is queued. Stored here so
//!   the pool can re-enqueue a yielded task at the same priority without loss.

use std::sync::Arc;

use dreamvm_interp::{ProcessImpl, SchedulingPolicy};
use dreamvm_ir::DreamModule;
use dreamvm_term::{AtomIndex, Pid};

use crate::Priority;

/// Per-process execution state held by `Pool<P>`.
///
/// The scheduler picks a runnable task from the run queue, borrows it
/// mutably to drive `Dispatcher::run()`, and then inspects `ProcessTable`
/// for the lifecycle outcome. Lifecycle state (status, mailbox, links,
/// monitors, flags) is the canonical record in `ProcessTable`; `Task<P>`
/// holds only the execution-side state needed for one scheduler slot.
pub struct Task<P: SchedulingPolicy> {
    /// Canonical PID for this task (fast identity access).
    ///
    /// Not read internally at v0.2; stored for the v0.3+ resume path where
    /// the dispatcher needs the PID to re-attach to the table entry.
    #[allow(dead_code)]
    pub(crate) pid: Pid,

    /// Interpreter execution state: registers, call stack, IP, reduction
    /// counter. Mutated exclusively by `Dispatcher::run()` during a slot.
    pub interp: ProcessImpl<P>,

    /// The loaded module this task executes against.
    ///
    /// Stored as `Arc<DreamModule>` so all processes spawned for the same
    /// module share one instruction stream rather than each holding an
    /// independent deep copy. OTP shares code globally via absolute code
    /// pointers; `Arc<DreamModule>` is the faithful analog. The module is
    /// immutable after load; hot reload replaces the Arc in `env.modules`
    /// without mutating any existing `DreamModule` value.
    pub(crate) module: Arc<DreamModule>,

    /// Atom index of the top-level function for this task.
    ///
    /// At v0.2, used to resolve the entry IP at spawn time. On resume after
    /// a yield (v0.3+), the dispatcher will resume from `interp.ip` which
    /// already points at the suspended location.
    #[allow(dead_code)]
    pub(crate) entry_fn: AtomIndex,

    /// The priority at which this task is queued.
    ///
    /// Stored here so the pool can re-enqueue a yielded task at the same
    /// priority without loss. Mirrors `Process.flags.priority` but is a
    /// scheduler-side concept.
    pub priority: Priority,

    /// The owning scheduler's slot clock at the moment this task was last
    /// installed via a migration handoff (multi-scheduler M2 steal cooldown).
    ///
    /// `None` for a task that has never migrated (the common case). Set by
    /// `Pool::install_migrated` from the thief's slot clock when the handoff
    /// lands; consulted by the victim's `MigrateRequest` grant predicate so a
    /// just-migrated process is not immediately re-stolen
    /// (`STEAL_COOLDOWN_SLOTS`). This breaks the A-steals-from-B-then-B-steals-
    /// back ping-pong: the freshly-moved process is pinned-by-recency for a few
    /// slots, long enough to make progress on its new home. It travels with the
    /// `Task` across migration, so the cooldown is evaluated against the home
    /// scheduler that now owns the task -- exactly the scheduler a re-steal would
    /// target. A scheduler-side concept (the `Task` is the per-process scheduler
    /// record), so it lives here, not on the layer-6 `Process`.
    pub migrated_at_slot: Option<u64>,

    /// `system_profile(runnable_procs)` activity state: `true` while this
    /// process is counted as a runnable ("active") process by the profiler.
    ///
    /// OTP emits a `{profile, Pid, active|inactive, ...}` message only at a
    /// true runnable<->non-runnable transition, NOT on every scheduler context
    /// switch (`profile_runnable_proc`, `erl_process.c`). This flag is the
    /// edge detector: the scheduler emits `active` (and sets it true) when a
    /// process runs while the flag is false, and `inactive` (and clears it)
    /// when a process leaves a slot for a non-runnable state (parked on
    /// receive, trapped, or exiting -- anything but a reduction-exhaustion
    /// `Yielded`, which stays runnable). A reduction yield re-enqueues the
    /// process with the flag still set, so no spurious pair is emitted.
    ///
    /// Touched only while a profiler with `runnable_procs` is registered (the
    /// emit sites are gated on `system_profile::runnable_procs_active()`), so
    /// the common no-profiler path never reads or writes it -- zero hot-path
    /// cost when profiling is off. A scheduler-side concept, so it lives on
    /// the `Task`, not the layer-6 `Process`.
    pub(crate) profile_runnable: bool,
}

impl<P: SchedulingPolicy> Task<P> {
    /// Create a new task.
    ///
    /// The caller is responsible for:
    /// 1. Setting `interp.ip` to the entry-function offset before the first
    ///    slot runs.
    /// 2. Registering the process in `ProcessTable` before calling this
    ///    (done by `Scheduler::spawn` via `ProcessTable::spawn`).
    ///
    /// Lifecycle state for this process lives in `ProcessTable`; `Task` does
    /// not own a `Process` copy. The scheduler accesses lifecycle state via
    /// `process_table().get(pid)`.
    pub fn new(
        pid: Pid,
        interp: ProcessImpl<P>,
        module: Arc<DreamModule>,
        entry_fn: AtomIndex,
        priority: Priority,
    ) -> Self {
        Self {
            pid,
            interp,
            module,
            entry_fn,
            priority,
            migrated_at_slot: None,
            profile_runnable: false,
        }
    }
}
