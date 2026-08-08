//! Run-queue and execution-task storage for one scheduler.
//!
//! A [`Pool`] retains every [`Task`] resident on its scheduler and keeps the
//! runnable subset in priority order. Process lifecycle state remains canonical
//! in the scheduler's `ProcessTable`; the pool mutates only the matching
//! `Created -> Runnable` edge inside its joined pending-spawn activation seam,
//! where Task installation and queue publication must bracket that transition.

use std::collections::{HashMap, HashSet};

use dreamvm_interp::SchedulingPolicy;
use dreamvm_process::{Process, ProcessStatus};
use dreamvm_term::Pid;

use crate::queue::{Priority, PriorityQueue, StealHandles};
use crate::task::{Task, TaskGcRootParts};

/// Identity hasher over the packed `(id, serial)` of a local pid.
///
/// The pool contains only processes on this VM: foreign pids are routed to
/// distribution before reaching it, while sibling-owned pids use the same
/// node-wide identity space. Hashing the packed local fields avoids repeatedly
/// hashing the pid's node atom on scheduler hot paths.
#[derive(Default)]
struct PoolPidHasher(u64);

impl std::hash::Hasher for PoolPidHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write_u64(&mut self, n: u64) {
        self.0 = n;
    }
    fn write(&mut self, _: &[u8]) {
        unreachable!("pool pid keys are u64; only write_u64 is called");
    }
}

type PidHashSet = HashSet<u64, std::hash::BuildHasherDefault<PoolPidHasher>>;
type PidHashMap<V> = HashMap<u64, V, std::hash::BuildHasherDefault<PoolPidHasher>>;

/// Failure to retain direct-admission task or queue-membership capacity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DirectTaskReservationError;

/// A move-only reservation for one exact scheduler pool.
///
/// Both task storage and the run-queue membership mirror retain one slot while
/// this token exists. Dropping it changes neither map and publishes no queue
/// token.
#[must_use = "dropping a direct-task reservation publishes nothing"]
pub(crate) struct PreparedDirectTaskAdmission<'pool, P: SchedulingPolicy> {
    pool: &'pool mut Pool<P>,
}

/// A direct task seated in private pool storage but not yet runnable.
///
/// This token exists only inside the no-error admission tail. Unexpected unwind
/// before process publication removes the private task again. Normal publication
/// consumes it and pushes the run-queue token last.
#[must_use = "a seated direct task must publish its run-queue token"]
pub(crate) struct SeatedDirectTask<'pool, P: SchedulingPolicy> {
    pool: &'pool mut Pool<P>,
    pid: Pid,
    priority: Priority,
    armed: bool,
}

/// Pack a local pid into its map key.
///
/// `id` occupies the low bits because the identity hasher passes this value
/// directly to hashbrown, and live pids normally have a zero `serial`.
#[inline]
fn pool_key(pid: &Pid) -> u64 {
    (pid.id() as u64) | ((pid.serial() as u64) << 32)
}

/// A run queue and resident execution tasks for scheduling policy `P`.
pub struct Pool<P: SchedulingPolicy> {
    /// Priority run queue. Contains PIDs of runnable processes in priority
    /// order. PIDs of processes that are waiting (blocked on receive) are
    /// NOT in this queue.
    run_queue: PriorityQueue,
    /// Membership set mirroring `run_queue`. Set on every enqueue,
    /// cleared on every dequeue / remove_task. `wake` and signal-driven
    /// re-enqueues consult this to skip pushing a PID that is already on
    /// the run queue, preventing double-enqueue under two-signal races.
    ///
    /// `PriorityQueue::enqueue` is `push_back` with no dedup, and two
    /// signals landing on the same Waiting process in quick succession
    /// (where each flips Waiting -> Runnable before the scheduler drains
    /// the wakeups list) would otherwise push the PID twice -- the
    /// second drain would see a Runnable process and dequeue something
    /// that is already in slot, breaking the run-queue/task-map
    /// invariant. With this set, the second wake is a no-op.
    in_queue: PidHashSet,
    /// All tasks this pool owns, keyed by the packed local-pid `u64` (see
    /// [`pool_key`]). Includes both runnable and waiting tasks. The `run_queue`
    /// holds a subset of these keys (the runnable ones).
    tasks: PidHashMap<Task<P>>,
    /// Physical wake-membership counters, absent from ordinary builds.
    #[cfg(feature = "test-observability")]
    wake_observation: crate::authority_observation::WakeMembershipCounters,
}

impl<P: SchedulingPolicy> Pool<P> {
    /// Create a new empty pool.
    pub fn new() -> Self {
        Self {
            run_queue: PriorityQueue::new(),
            in_queue: PidHashSet::default(),
            tasks: PidHashMap::default(),
            #[cfg(feature = "test-observability")]
            wake_observation: crate::authority_observation::WakeMembershipCounters::default(),
        }
    }

    /// Retain every fallible map allocation needed by one direct BEAM task.
    pub(crate) fn prepare_direct_task_admission(
        &mut self,
    ) -> Result<PreparedDirectTaskAdmission<'_, P>, DirectTaskReservationError> {
        self.tasks
            .try_reserve(1)
            .map_err(|_| DirectTaskReservationError)?;
        self.in_queue
            .try_reserve(1)
            .map_err(|_| DirectTaskReservationError)?;
        Ok(PreparedDirectTaskAdmission { pool: self })
    }

    /// Enqueue a task at the given priority.
    ///
    /// Inserts `task` into the task map and `pid` into the run queue. The
    /// matching lifecycle record must already be `Runnable`; `Pool` cannot
    /// enforce that cross-owner invariant.
    /// A PID already on the queue is a no-op on the queue side (the task
    /// map still gets the new task), preserving the run-queue-membership
    /// invariant.
    pub fn enqueue(&mut self, pid: Pid, task: Task<P>, priority: Priority) {
        self.tasks.insert(pool_key(&pid), task);
        if self.in_queue.insert(pool_key(&pid)) {
            self.run_queue.enqueue(pid, priority);
        }
    }

    /// Activate one `Created/PendingSpawn` BEAM child.
    ///
    /// This is the joined owner-local publication seam for the only lifecycle
    /// transition that creates a BEAM task after its process record is already
    /// observable. It preserves the cross-owner invariant at every statement:
    ///
    /// 1. install the task in the resident map while the process stays parked;
    /// 2. publish the process as `Runnable`;
    /// 3. publish its run-queue token at the front of the priority lane.
    ///
    /// Keeping the sequence in one narrow primitive prevents callers from
    /// exposing `Runnable` without a task or from seating a task before its
    /// lifecycle record is runnable. The spawn-intent payload must already have
    /// been consumed by the owner before this call.
    pub(crate) fn activate_pending_spawn_front(
        &mut self,
        process: &mut Process,
        task: Task<P>,
    ) {
        assert_eq!(
            process.status,
            ProcessStatus::Created,
            "pending-spawn activation requires a Created process"
        );
        assert!(
            process.spawn_intent.is_none(),
            "pending-spawn activation requires the owner to consume its intent"
        );
        assert_eq!(
            pool_key(&process.pid),
            pool_key(&task.pid),
            "pending-spawn process and task identities must agree"
        );

        let pid = process.pid.clone();
        let key = pool_key(&pid);
        let priority = task.priority;
        assert!(
            !self.tasks.contains_key(&key),
            "pending-spawn activation must not replace a resident task"
        );
        assert!(
            !self.in_queue.contains(&key),
            "pending-spawn activation must begin without a run-queue token"
        );

        // The order is the contract. Do not fold this back into ordinary
        // `enqueue`, whose callers publish lifecycle state before they arrive.
        self.tasks.insert(key, task);
        process.status = ProcessStatus::Runnable;
        self.in_queue.insert(key);
        self.run_queue.enqueue_front(pid, priority);
    }

    /// Install a task that begins its life parked.
    ///
    /// The task is retained in the task map so a later [`Self::wake`] can make
    /// it runnable, but no run-queue token is created. This is distinct from
    /// [`Self::park`], whose caller has already dequeued an existing task.
    pub fn insert_parked(&mut self, pid: &Pid, task: Task<P>) {
        debug_assert!(
            !self.in_queue.contains(&pool_key(pid)),
            "a newly parked task must not already have a run-queue token"
        );
        self.tasks.insert(pool_key(pid), task);
    }

    /// Dequeue the next runnable PID from the run queue.
    ///
    /// Returns `None` if no runnable processes exist. The task remains in
    /// `self.tasks`; the caller drives it via `get_task_mut` and then either
    /// re-enqueues it (yield) or removes it (exit).
    pub fn dequeue(&mut self) -> Option<Pid> {
        let pid = self.run_queue.dequeue()?;
        self.in_queue.remove(&pool_key(&pid));
        Some(pid)
    }

    /// Re-enqueue a yielded task.
    ///
    /// Called when a process used its reduction budget but has not exited.
    /// Re-adds the PID to the run queue at the task's stored priority.
    /// The task itself remains in `self.tasks` (no re-insert needed).
    /// If the PID is somehow already on the queue (defensive: a stray
    /// wake landed between dequeue and yield-cycle) the re-enqueue
    /// silently no-ops on the queue side.
    pub fn reenqueue(&mut self, pid: Pid) {
        if let Some(task) = self.tasks.get(&pool_key(&pid)) {
            let prio = task.priority;
            if self.in_queue.insert(pool_key(&pid)) {
                self.run_queue.enqueue(pid, prio);
            }
        }
    }

    /// Borrow a task mutably.
    ///
    /// Used by the scheduler to drive the task's interpreter state.
    pub fn get_task_mut(&mut self, pid: &Pid) -> Option<&mut Task<P>> {
        self.tasks.get_mut(&pool_key(pid))
    }

    /// Borrow a task through the process-GC owner seam.
    ///
    /// The exhaustive pool pattern proves that the resident wrapper contains
    /// no term-bearing storage beside its task map. The task then performs its
    /// own exhaustive split before exposing interpreter roots.
    pub(crate) fn split_task_gc_roots(
        &mut self,
        pid: &Pid,
    ) -> Option<TaskGcRootParts<'_, P>> {
        let Self {
            run_queue,
            in_queue,
            tasks,
            #[cfg(feature = "test-observability")]
            wake_observation,
        } = self;
        let _: &mut PriorityQueue = run_queue;
        let _: &mut PidHashSet = in_queue;
        let _: &mut PidHashMap<Task<P>> = tasks;
        #[cfg(feature = "test-observability")]
        let _: &mut crate::authority_observation::WakeMembershipCounters = wake_observation;
        tasks.get_mut(&pool_key(pid)).map(Task::split_gc_roots)
    }

    /// Borrow a task immutably for read-only runtime snapshots.
    pub fn get_task(&self, pid: &Pid) -> Option<&Task<P>> {
        self.tasks.get(&pool_key(pid))
    }

    /// Remove a task from the pool (process has exited or raised).
    ///
    /// Scrubs `pid` from both the queue and its membership mirror so an exit
    /// cannot leave a runnable token without a task.
    pub fn remove_task(&mut self, pid: &Pid) {
        self.tasks.remove(&pool_key(pid));
        // Avoid the O(n) lane rebuild when the process exited from its slot and
        // therefore has no queue token. A raw steal may leave `in_queue`
        // over-claiming until the migration decision is applied, but it never
        // under-claims, so absence here proves absence from the deque.
        if self.in_queue.remove(&pool_key(pid)) {
            self.run_queue.remove_by_pid(pid);
        }
    }

    /// Move a process from runnable to waiting (blocked on receive).
    ///
    /// The PID is NOT placed in the run queue; the task stays in `self.tasks`
    /// so it can be woken later by `wake`. The process's `status` is updated
    /// by the caller before calling this method.
    ///
    pub fn park(&mut self, _pid: &Pid) {
        // The caller dequeued the pid before its slot. Parking is therefore a
        // semantic marker: the task remains resident and no queue update is
        // required.
    }

    /// Wake a parked process back into the run queue.
    ///
    /// Called when a message is sent to a `Waiting` process (by the
    /// `ProcessTable::send` path). The process's `status` has already been
    /// set to `Runnable` by `ProcessTable::send`.
    ///
    /// Idempotent on a PID that is already on the run queue (two signals
    /// landing in quick succession on the same Waiting process):
    /// returns without re-pushing. Without this guard, the run queue
    /// could carry two entries for the same PID; the second dequeue
    /// would touch a task already in slot, breaking the
    /// run-queue/task-map invariant.
    pub fn wake(&mut self, pid: Pid) {
        let key = pool_key(&pid);
        if let Some(task) = self.tasks.get(&key) {
            let prio = task.priority;
            // Retain the task's VM-domain identity on the run queue. Wire
            // projection belongs at routing and distribution boundaries.
            let resident = task.pid.clone();
            if self.in_queue.insert(key) {
                #[cfg(feature = "test-observability")]
                self.wake_observation.record_enqueue();
                self.run_queue.enqueue(resident, prio);
            } else {
                #[cfg(feature = "test-observability")]
                self.wake_observation.record_coalesce();
            }
        } else {
            #[cfg(feature = "test-observability")]
            self.wake_observation.record_missing_task();
        }
    }

    /// Wake a process that the delivery path already made `Runnable`, syncing
    /// its scheduler priority in the same task-map lookup that enqueues it.
    ///
    /// The classified-wake fast path (`op_send`'s resident-local send to a
    /// parked receiver) flips the target `Waiting -> Runnable` and reads its
    /// authoritative priority off the `Process` while it holds that borrow, so
    /// the scheduler never re-enters the process table for this wake. `prio` is
    /// that already-read priority; this stores it on the task and enqueues in
    /// one map lookup.
    ///
    /// Idempotent on a PID already in the run queue, exactly like [`Self::wake`]: the
    /// `in_queue` guard skips the re-push (a second same-slot send to the same
    /// now-Runnable receiver classifies as a plain wake, but this keeps the
    /// invariant even if two preflips ever raced).
    ///
    /// Returns `true` if a task was found. A receiver that was `Waiting` must
    /// have a BEAM task, so `false` reports a lifecycle/pool invariant failure.
    pub fn wake_preflipped(&mut self, pid: Pid, prio: Priority) -> bool {
        let key = pool_key(&pid);
        let Some(task) = self.tasks.get_mut(&key) else {
            #[cfg(feature = "test-observability")]
            self.wake_observation.record_missing_task();
            return false;
        };
        task.priority = prio;
        let canonical = task.pid.clone();
        if self.in_queue.insert(key) {
            #[cfg(feature = "test-observability")]
            self.wake_observation.record_enqueue();
            self.run_queue.enqueue(canonical, prio);
        } else {
            #[cfg(feature = "test-observability")]
            self.wake_observation.record_coalesce();
        }
        true
    }

    #[cfg(feature = "test-observability")]
    pub(crate) const fn wake_observation(
        &self,
    ) -> crate::authority_observation::WakeMembershipSnapshot {
        self.wake_observation.snapshot()
    }

    #[cfg(feature = "test-observability")]
    pub(crate) fn take_wake_observation(
        &mut self,
    ) -> crate::authority_observation::WakeMembershipSnapshot {
        self.wake_observation.take()
    }

    /// Restore a run-queue token after declining a sibling's steal candidate.
    ///
    /// The steal-on-idle probe selects candidates by popping the victim's
    /// run-queue deque via the raw `crossbeam_deque::Stealer`. That pop removes the
    /// token from the deque but does not update this `Pool`'s `in_queue` membership
    /// mirror (the `Stealer` is a bare crossbeam handle with no back-reference to
    /// the mirror). So after a steal-then-decline, `in_queue` still claims the pid
    /// is queued while the deque no longer holds it -- a desync that makes the
    /// process invisible to both `dequeue` and the wedge sentinel (which trusts
    /// `is_in_queue`), stranding a Runnable process.
    ///
    /// This reconciles the desync: it clears the stale `in_queue` entry and then
    /// re-enqueues the pid (re-pushing onto the deque and re-marking `in_queue`),
    /// so a declined candidate is scheduled again here. The source scheduler
    /// calls this only after confirming that the records remain local. A granted
    /// migration instead removes the records through [`Self::pack_task`].
    pub fn reenqueue_stolen(&mut self, pid: &Pid) {
        if let Some(task) = self.tasks.get(&pool_key(pid)) {
            let prio = task.priority;
            // Clear the stale membership claim left by the raw Stealer pop, then
            // re-enqueue unconditionally so the deque regains the token.
            self.in_queue.remove(&pool_key(pid));
            self.in_queue.insert(pool_key(pid));
            self.run_queue.enqueue(pid.clone(), prio);
        }
    }

    /// Remove and return a task by value for cross-table migration.
    ///
    /// The source scheduler calls this under its `&mut` to lift the interpreter
    /// state out of its pool so the records can be packed into
    /// a migration handoff. Scrubs the pid from the run queue and the membership
    /// set, exactly as [`remove_task`] does, but returns the owned `Task` instead
    /// of dropping it.
    ///
    /// Returns `None` if the pid has no task here (already migrated, exited, or
    /// never local) -- the source then declines the migration request.
    ///
    /// [`remove_task`]: Self::remove_task
    pub fn pack_task(&mut self, pid: &Pid) -> Option<Task<P>> {
        let task = self.tasks.remove(&pool_key(pid))?;
        // As in `remove_task`, skip the O(n) lane rebuild when the membership
        // mirror proves that no queue token exists.
        if self.in_queue.remove(&pool_key(pid)) {
            self.run_queue.remove_by_pid(pid);
        }
        Some(task)
    }

    /// Install a migrated task into this pool.
    ///
    /// The destination scheduler calls this under its `&mut` to seat a `Task<P>` it
    /// received in a migration handoff. The task is inserted into the task map;
    /// the pid is enqueued on the run queue (at the task's stored priority) iff
    /// `runnable` -- a migrated runnable
    /// process resumes at the destination's next slot, while a parked one waits.
    ///
    /// `now_slot` is the destination's current slot-clock value; it is stamped onto the
    /// task's `migrated_at_slot` so the steal-cooldown guard
    /// (`STEAL_COOLDOWN_SLOTS`) keeps this freshly-arrived process pinned-by-
    /// recency for a short window, breaking the steal-back ping-pong.
    pub fn install_migrated(&mut self, pid: Pid, mut task: Task<P>, runnable: bool, now_slot: u64) {
        let prio = task.priority;
        task.migrated_at_slot = Some(now_slot);
        self.tasks.insert(pool_key(&pid), task);
        if runnable && self.in_queue.insert(pool_key(&pid)) {
            self.run_queue.enqueue(pid, prio);
        }
    }

    /// Clone the run queue's per-level handles for sibling load observation
    /// and steal candidate selection.
    pub fn stealers(&self) -> StealHandles {
        self.run_queue.stealers()
    }

    /// Number of tasks in this pool (runnable + waiting).
    pub fn task_count(&self) -> usize {
        self.tasks.len()
    }

    /// Whether any task is currently runnable (on the run queue), release-safe.
    ///
    /// `in_queue` mirrors run-queue membership (the runnable subset of
    /// `tasks`), so this is the cheap "does this scheduler still have work to
    /// pull" check the `schedulers_online` park-gate reads: an offline
    /// scheduler that has evacuated every migratable process reports `false`
    /// and parks, while pinned residue that could not migrate keeps it `true`
    /// so that work is serviced rather than stranded.
    pub fn has_runnable(&self) -> bool {
        !self.in_queue.is_empty()
    }

    /// Raw-pointer read of run-queue non-emptiness for the JIT native-resume
    /// probe. Reads only `in_queue`, which is disjoint from `tasks`,
    /// where the slot's `&mut Task` (from [`Self::get_task_mut`]) lives -- via a
    /// narrow `addr_of!` projection that never forms a `&Pool` overlapping that
    /// borrow. `in_queue` is mutated only by the owning scheduler thread
    /// (a sibling steals from the crossbeam deque, never this non-concurrent
    /// set), so a read on the owning thread races nothing.
    ///
    /// # Safety
    ///
    /// `this` must point at a live `Pool` owned by the current thread, and the
    /// call must happen while that thread is blocked inside a native region (no
    /// `&mut Pool` outstanding except the disjoint `&mut Task`). Upheld by
    /// [`dreamvm_interp::FastResumeProbe`]'s install contract.
    #[cfg(feature = "unsafe-jit")]
    #[allow(unsafe_code)]
    pub(crate) unsafe fn has_runnable_raw(this: *const Self) -> bool {
        // SAFETY: `in_queue` is disjoint from the only `&mut`-borrowed field
        // (`tasks`); the projection forms `&PidHashSet`, never `&Pool`.
        unsafe { !(*std::ptr::addr_of!((*this).in_queue)).is_empty() }
    }

    /// Number of processes currently on the run queue (the runnable set).
    ///
    /// `in_queue` mirrors run-queue membership, so this is O(1). The
    /// switch-to-receiver path uses it to run a freshly woken receiver inline
    /// only when no other runnable process is waiting.
    pub fn runnable_count(&self) -> usize {
        self.in_queue.len()
    }

    /// Snapshot the pids currently on the run queue (runnable), release-safe.
    ///
    /// Filters the task map by `in_queue` membership, so it returns exactly the
    /// runnable subset without popping the deque. Used by the offline-scheduler
    /// evacuation to enumerate the processes to push toward online schedulers.
    pub fn runnable_pids(&self) -> Vec<Pid> {
        self.tasks
            .values()
            .map(|t| &t.pid)
            .filter(|pid| self.in_queue.contains(&pool_key(pid)))
            .cloned()
            .collect()
    }

    /// Whether a PID has a Task in this pool.
    ///
    /// Used by the spawn-intent polling in `Scheduler::run_one`: a PID
    /// registered in `ProcessTable` with a `spawn_intent` but no Task here
    /// is a pending spawn that needs a new Task created.
    pub fn has_task(&self, pid: &Pid) -> bool {
        self.tasks.contains_key(&pool_key(pid))
    }

    /// Find a module already held by one of this pool's tasks.
    ///
    /// The shared module table is authoritative. This lookup supports low-level
    /// schedulers that create tasks directly without registering their modules.
    /// Matching by module name is required: using an arbitrary task's module can
    /// dispatch an unavailable `M:F/A` to an unrelated module with the same
    /// function name and arity.
    pub fn module_named(
        &self,
        name: &dreamvm_term::AtomIndex,
    ) -> Option<&std::sync::Arc<dreamvm_ir::DreamModule>> {
        self.tasks
            .values()
            .find(|task| &task.module.name == name)
            .map(|task| &task.module)
    }

    /// Whether the pool has no tasks at all.
    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    /// Whether `pid` is currently on the run queue (as opposed to parked
    /// waiting in `self.tasks` but not in `run_queue`).
    ///
    /// Used by the wedge-sentinel scan in `Scheduler::run_one` to detect the
    /// "Runnable but not in queue" invariant violation class.
    #[cfg(debug_assertions)]
    pub fn is_in_queue(&self, pid: &Pid) -> bool {
        self.in_queue.contains(&pool_key(pid))
    }

    /// Iterate over all PIDs that have tasks in this pool (runnable and parked).
    ///
    /// Used by the wedge-sentinel scan to enumerate all processes without
    /// requiring access to the `ProcessTable`.
    #[cfg(debug_assertions)]
    pub fn task_pids(&self) -> impl Iterator<Item = &Pid> {
        self.tasks.values().map(|t| &t.pid)
    }
}

impl<'pool, P: SchedulingPolicy> PreparedDirectTaskAdmission<'pool, P> {
    /// Seat the execution task without making it stealable or runnable.
    pub(crate) fn seat(
        self,
        pid: Pid,
        task: Task<P>,
    ) -> SeatedDirectTask<'pool, P> {
        let key = pool_key(&pid);
        assert_eq!(
            key,
            pool_key(&task.pid),
            "direct process and task identities must agree"
        );
        assert!(
            !self.pool.tasks.contains_key(&key),
            "a fresh direct pid cannot replace a resident task"
        );
        assert!(
            !self.pool.in_queue.contains(&key),
            "a fresh direct pid cannot already own a run-queue token"
        );
        let priority = task.priority;
        let replaced = self.pool.tasks.insert(key, task);
        assert!(replaced.is_none(), "a prepared direct task remains vacant");
        SeatedDirectTask {
            pool: self.pool,
            pid,
            priority,
            armed: true,
        }
    }
}

impl<P: SchedulingPolicy> SeatedDirectTask<'_, P> {
    /// Publish membership and then the stealable run-queue token.
    ///
    /// The membership insert uses retained capacity. Crossbeam's
    /// [`crossbeam_deque::Worker::push`] has no reserve API, so the final queue
    /// push is not allocation-free. It is operationally infallible under
    /// Rust's current allocator-abort semantics; proving a queue layout with a
    /// formally allocation-free publication flip remains later C3 work.
    pub(crate) fn publish(mut self) {
        let key = pool_key(&self.pid);
        let inserted = self.pool.in_queue.insert(key);
        assert!(inserted, "a fresh direct pid has no queue membership");
        self.pool
            .run_queue
            .enqueue(self.pid.clone(), self.priority);
        self.armed = false;
    }
}

impl<P: SchedulingPolicy> Drop for SeatedDirectTask<'_, P> {
    fn drop(&mut self) {
        if self.armed {
            let key = pool_key(&self.pid);
            self.pool.in_queue.remove(&key);
            self.pool.tasks.remove(&key);
        }
    }
}

impl<P: SchedulingPolicy> Default for Pool<P> {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_interp::{LatencyPolicy, Process};
    use dreamvm_ir::{DreamModule, Instruction, Label};
    use dreamvm_term::{AtomIndex, Pid, VmIdentityDomain};
    use std::sync::Arc;

    thread_local! {
        static DOMAIN: VmIdentityDomain = VmIdentityDomain::new();
    }

    fn make_pid(id: u32) -> Pid {
        DOMAIN.with(|domain| domain.mint_pid(id, 0).expect("test pid must fit"))
    }

    fn make_atom_idx(atom_table: &AtomTable, name: &str) -> AtomIndex {
        atom_table.intern(name).expect("intern must succeed")
    }

    fn make_interp(id: u32) -> Process {
        Process::new(make_pid(id))
    }

    fn empty_module(atom_table: &AtomTable) -> DreamModule {
        let name = make_atom_idx(atom_table, "test");
        DreamModule::with_defaults(
            name,
            vec![],
            vec![Instruction::Return],
            dreamvm_ir::LabelOffsets::from_iter([(Label(1), 0)]),
        )
    }

    fn make_task(id: u32, atom_table: &AtomTable, priority: Priority) -> Task<LatencyPolicy> {
        let pid = make_pid(id);
        let interp = make_interp(id);
        let module = Arc::new(empty_module(atom_table));
        Task::new(pid, interp, module, priority)
    }

    #[test]
    fn new_pool_is_empty() {
        let pool: Pool<LatencyPolicy> = Pool::new();
        assert_eq!(pool.task_count(), 0);
        assert!(pool.is_empty());
    }

    #[test]
    fn enqueue_and_dequeue_single_task() {
        let atom_table = AtomTable::default();
        let mut pool: Pool<LatencyPolicy> = Pool::new();
        let erl_pid = make_pid(1);
        let task = make_task(1, &atom_table, Priority::Normal);
        pool.enqueue(erl_pid.clone(), task, Priority::Normal);

        assert_eq!(pool.task_count(), 1);
        let dequeued = pool.dequeue();
        assert_eq!(dequeued, Some(erl_pid));
        // Task still in map after dequeue; only removed by remove_task.
        assert_eq!(pool.task_count(), 1);
    }

    #[test]
    fn direct_task_reservations_publish_only_at_the_queue_tail() {
        let atom_table = AtomTable::default();
        let mut pool: Pool<LatencyPolicy> = Pool::new();
        drop(
            pool.prepare_direct_task_admission()
                .expect("empty pool retains capacity"),
        );
        assert!(pool.is_empty());

        let pid = make_pid(21);
        let task = make_task(21, &atom_table, Priority::Normal);
        let seated = pool
            .prepare_direct_task_admission()
            .expect("dropped reservation retained no state")
            .seat(pid.clone(), task);
        drop(seated);
        assert_eq!(pool.task_count(), 0);
        assert!(!pool.has_runnable());
        assert!(pool.dequeue().is_none());

        let task = make_task(21, &atom_table, Priority::Normal);
        pool.prepare_direct_task_admission()
            .expect("rolled-back seating retained no state")
            .seat(pid.clone(), task)
            .publish();
        assert_eq!(pool.task_count(), 1);
        assert_eq!(pool.dequeue(), Some(pid));
    }

    #[test]
    fn remove_task_clears_task_map() {
        let atom_table = AtomTable::default();
        let mut pool: Pool<LatencyPolicy> = Pool::new();
        let erl_pid = make_pid(1);
        let task = make_task(1, &atom_table, Priority::Normal);
        pool.enqueue(erl_pid.clone(), task, Priority::Normal);
        pool.dequeue();
        pool.remove_task(&erl_pid);
        assert_eq!(pool.task_count(), 0);
        assert!(pool.is_empty());
    }

    #[test]
    fn reenqueue_puts_task_back_on_run_queue() {
        let atom_table = AtomTable::default();
        let mut pool: Pool<LatencyPolicy> = Pool::new();
        let erl_pid = make_pid(1);
        let task = make_task(1, &atom_table, Priority::Normal);
        pool.enqueue(erl_pid.clone(), task, Priority::Normal);
        pool.dequeue(); // remove from run queue
        pool.reenqueue(erl_pid.clone()); // put back
        let dequeued = pool.dequeue();
        assert_eq!(dequeued, Some(erl_pid));
    }

    #[test]
    fn parked_task_is_retained_without_becoming_runnable() {
        let atom_table = AtomTable::default();
        let mut pool: Pool<LatencyPolicy> = Pool::new();
        let erl_pid = make_pid(1);
        let task = make_task(1, &atom_table, Priority::Normal);

        pool.insert_parked(&erl_pid, task);

        assert_eq!(pool.task_count(), 1);
        assert!(pool.dequeue().is_none());
        pool.wake(erl_pid.clone());
        assert_eq!(pool.dequeue(), Some(erl_pid));
    }

    #[test]
    fn cloned_vm_identity_wakes_enqueue_the_resident_task_pid() {
        let atom_table = AtomTable::default();
        let mut pool: Pool<LatencyPolicy> = Pool::new();
        let canonical = make_pid(1);
        let task = make_task(1, &atom_table, Priority::Normal);
        pool.insert_parked(&canonical, task);
        let wake_pid = canonical.clone();

        pool.wake(wake_pid.clone());
        assert_eq!(pool.dequeue(), Some(canonical.clone()));

        pool.park(&canonical);
        assert!(pool.wake_preflipped(wake_pid, Priority::High));
        assert_eq!(
            pool.dequeue(),
            Some(canonical),
            "the queue must retain the resident VM identity"
        );
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn wake_observation_reports_membership_enqueue_coalesce_and_missing_task() {
        let atom_table = AtomTable::default();
        let mut pool: Pool<LatencyPolicy> = Pool::new();
        let pid = make_pid(1);
        let task = make_task(1, &atom_table, Priority::Normal);
        pool.insert_parked(&pid, task);

        pool.wake(pid.clone());
        pool.wake(pid);
        pool.wake(make_pid(2));

        let snapshot = pool.take_wake_observation();
        assert_eq!(snapshot.attempts, 3);
        assert_eq!(snapshot.enqueues, 1);
        assert_eq!(snapshot.coalesces, 1);
        assert_eq!(snapshot.missing_tasks, 1);
        assert_eq!(pool.wake_observation(), Default::default());
    }

    #[test]
    fn get_task_mut_returns_task() {
        let atom_table = AtomTable::default();
        let mut pool: Pool<LatencyPolicy> = Pool::new();
        let erl_pid = make_pid(1);
        let task = make_task(1, &atom_table, Priority::Normal);
        pool.enqueue(erl_pid.clone(), task, Priority::Normal);
        assert!(pool.get_task_mut(&erl_pid).is_some());
    }

    #[test]
    fn empty_dequeue_returns_none() {
        let mut pool: Pool<LatencyPolicy> = Pool::new();
        assert!(pool.dequeue().is_none());
    }
}
