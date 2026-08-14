//! Run-queue and execution-task storage for one scheduler.
//!
//! A [`Pool`] retains every [`Task`] resident on its scheduler and keeps the
//! runnable subset in priority order. Process lifecycle state remains canonical
//! in the scheduler's `ProcessTable`; the pool mutates only the matching
//! run-status edge inside its joined pending-spawn activation seam, where Task
//! installation and queue publication must bracket that transition. A child's
//! status is observable before it owns a Task, so that seam preserves a suspend
//! hold taken while the spawn was still pending rather than assuming `Created`.

use std::collections::{HashMap, HashSet};

use dreamvm_interp::SchedulingPolicy;
use dreamvm_process::{Process, ProcessStatus};
use dreamvm_term::Pid;

use crate::queue::{Priority, PriorityQueue, RunQueueObserver};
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

/// Failure to retain pending-spawn task or queue-membership capacity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PendingSpawnTaskReservationError;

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

/// Retained pool capacity for one scheduler-owned pending spawn.
///
/// This token does not alter task storage, process status, queue membership, or
/// the Chase-Lev deque. It lets the activation path complete every fallible
/// allocation before entering its private-seat and publication tail.
#[must_use = "dropping pending-spawn task capacity publishes nothing"]
pub(crate) struct PreparedPendingSpawnTaskAdmission<'pool, P: SchedulingPolicy> {
    pool: &'pool mut Pool<P>,
}

/// A pending spawn whose task and run status are still owner-private.
///
/// The exact directory cell remains `PendingSpawn` while this value is first
/// created. The scheduler publishes that cell as `Active`, then consumes this
/// token to publish `in_queue` and the Chase-Lev token last. Dropping before
/// that no-error tail removes the task and restores the status this seat found.
#[must_use = "a seated pending spawn must publish its run-queue token"]
pub(crate) struct SeatedPendingSpawnTask<'pool, 'process, P: SchedulingPolicy> {
    pool: &'pool mut Pool<P>,
    process: &'process mut Process,
    pid: Pid,
    priority: Priority,
    restored: ProcessStatus,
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

    /// Retain every map allocation needed by one pending-spawn activation.
    pub(crate) fn prepare_pending_spawn_task_admission(
        &mut self,
    ) -> Result<PreparedPendingSpawnTaskAdmission<'_, P>, PendingSpawnTaskReservationError> {
        self.tasks
            .try_reserve(1)
            .map_err(|_| PendingSpawnTaskReservationError)?;
        self.in_queue
            .try_reserve(1)
            .map_err(|_| PendingSpawnTaskReservationError)?;
        Ok(PreparedPendingSpawnTaskAdmission { pool: self })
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
    pub(crate) fn split_task_gc_roots(&mut self, pid: &Pid) -> Option<TaskGcRootParts<'_, P>> {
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
        // therefore has no queue token. Queue publication and membership change
        // together on the owner, so absence here proves absence from the deque.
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

    /// Clone the read-only run-queue observer used by VM statistics.
    pub(crate) fn run_queue_observer(&self) -> RunQueueObserver {
        self.run_queue.observer()
    }

    /// Number of tasks in this pool (runnable + waiting).
    pub fn task_count(&self) -> usize {
        self.tasks.len()
    }

    /// Whether any task is currently runnable (on the run queue), release-safe.
    ///
    /// `in_queue` mirrors run-queue membership (the runnable subset of
    /// `tasks`), so this is the cheap "does this scheduler still have work"
    /// check used by scheduler lifecycle gates.
    pub fn has_runnable(&self) -> bool {
        !self.in_queue.is_empty()
    }

    /// Raw-pointer read of run-queue non-emptiness for the JIT native-resume
    /// probe. Reads only `in_queue`, which is disjoint from `tasks`,
    /// where the slot's `&mut Task` (from [`Self::get_task_mut`]) lives -- via a
    /// narrow `addr_of!` projection that never forms a `&Pool` overlapping that
    /// borrow. `in_queue` is mutated only by the owning scheduler thread, so a
    /// read on that thread races nothing.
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

    /// Inject one queue token without a matching Task for defensive scheduler
    /// tests. Production publication always joins these records; this seam
    /// models an already-staged wake racing pending-spawn activation.
    #[cfg(test)]
    pub(crate) fn inject_stale_runnable_token(&mut self, pid: Pid, priority: Priority) {
        let key = pool_key(&pid);
        assert!(
            !self.tasks.contains_key(&key),
            "a stale-token probe requires a taskless resident"
        );
        assert!(
            self.in_queue.insert(key),
            "a stale-token probe starts outside the run queue"
        );
        self.run_queue.enqueue(pid, priority);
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
    ///
    /// Available under `test` as well as `debug_assertions` because the park
    /// and unpark tests assert on it directly. Gating it on
    /// `debug_assertions` alone made `cargo test --release -p dreamvm-sched
    /// --lib` fail to build, and gating the tests to match would have deleted
    /// them from release runs rather than fixed anything -- a silent loss of
    /// coverage in the profile where the scheduler actually ships.
    #[cfg(any(debug_assertions, test))]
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
    /// Seat the execution task without making it runnable.
    pub(crate) fn seat(self, pid: Pid, task: Task<P>) -> SeatedDirectTask<'pool, P> {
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

impl<'pool, P: SchedulingPolicy> PreparedPendingSpawnTaskAdmission<'pool, P> {
    /// Seat execution state and mark its process runnable without publishing a
    /// queue-membership claim or runnable token.
    ///
    /// `Runnable` is accepted alongside `Created` because a child suspended and
    /// resumed before this drain has no task yet but is already schedulable.
    /// A child under a live suspend hold uses [`Self::seat_suspended`] instead.
    pub(crate) fn seat<'process>(
        self,
        process: &'process mut Process,
        task: Task<P>,
    ) -> SeatedPendingSpawnTask<'pool, 'process, P> {
        assert!(
            matches!(
                process.status,
                ProcessStatus::Created | ProcessStatus::Runnable
            ),
            "pending-spawn activation requires an unheld process, found {:?}",
            process.status
        );
        assert!(
            process.spawn_intent.is_none(),
            "pending-spawn activation requires the owner to consume its intent"
        );
        let seat = self.seat_private(process, task);
        seat.process.status = ProcessStatus::Runnable;
        seat
    }

    /// Seat execution state for a child whose pre-activation suspend hold is
    /// still live, without making the child runnable.
    ///
    /// The resume path changes the process to `Runnable` and stages a wake. That
    /// wake can then find the task installed here and publish its queue token.
    pub(crate) fn seat_suspended<'process>(
        self,
        process: &'process mut Process,
        task: Task<P>,
    ) -> SeatedPendingSpawnTask<'pool, 'process, P> {
        assert_eq!(
            process.status,
            ProcessStatus::Suspended,
            "a suspended pending-spawn seat requires a held process"
        );
        assert!(
            process.spawn_intent.is_none(),
            "pending-spawn activation requires the owner to consume its intent"
        );
        self.seat_private(process, task)
    }

    /// Seat execution state for an activated child whose first drive remains
    /// gated by a receiver-owned activation claim.
    pub(crate) fn seat_parked<'process>(
        self,
        process: &'process mut Process,
        task: Task<P>,
    ) -> SeatedPendingSpawnTask<'pool, 'process, P> {
        assert_eq!(
            process.status,
            ProcessStatus::Created,
            "pending-spawn activation requires a Created process"
        );
        let seat = self.seat_private(process, task);
        seat.process.status = ProcessStatus::TrapWaiting;
        seat
    }

    /// Install a pending task privately and remember the exact status to
    /// restore if its publication tail is abandoned.
    fn seat_private<'process>(
        self,
        process: &'process mut Process,
        task: Task<P>,
    ) -> SeatedPendingSpawnTask<'pool, 'process, P> {
        assert_eq!(
            pool_key(&process.pid),
            pool_key(&task.pid),
            "pending-spawn process and task identities must agree"
        );
        let pid = process.pid.clone();
        let key = pool_key(&pid);
        assert!(
            !self.pool.tasks.contains_key(&key),
            "pending-spawn activation must not replace a resident task"
        );
        assert!(
            !self.pool.in_queue.contains(&key),
            "pending-spawn activation must begin without a run-queue token"
        );
        let priority = task.priority;
        let replaced = self.pool.tasks.insert(key, task);
        assert!(replaced.is_none(), "a prepared pending task remains vacant");
        let restored = process.status.clone();
        SeatedPendingSpawnTask {
            pool: self.pool,
            process,
            pid,
            priority,
            restored,
            armed: true,
        }
    }
}

impl<P: SchedulingPolicy> SeatedDirectTask<'_, P> {
    /// Publish membership and then the owner-visible run-queue token.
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
        self.pool.run_queue.enqueue(self.pid.clone(), self.priority);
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

impl<P: SchedulingPolicy> SeatedPendingSpawnTask<'_, '_, P> {
    /// Observe the private lifecycle state in deterministic ordering tests.
    #[cfg(test)]
    pub(crate) fn process_status(&self) -> ProcessStatus {
        self.process.status.clone()
    }

    /// Publish membership and then the front-positioned Chase-Lev token.
    ///
    /// The caller first consumes the exact directory activation capability.
    /// Both map capacities were retained before private seating, so this method
    /// is the final no-error tail and makes the process runnable only after its
    /// directory cell is `Active`.
    pub(crate) fn publish_front(mut self) {
        assert_eq!(
            self.process.status,
            ProcessStatus::Runnable,
            "a pending-spawn task becomes queued only while Runnable"
        );
        let key = pool_key(&self.pid);
        let inserted = self.pool.in_queue.insert(key);
        assert!(inserted, "an activating child has no queue membership");
        self.pool
            .run_queue
            .enqueue_front(self.pid.clone(), self.priority);
        self.armed = false;
    }

    /// Publish a parked task without creating queue membership.
    pub(crate) fn publish_parked(mut self) {
        assert_eq!(
            self.process.status,
            ProcessStatus::TrapWaiting,
            "a gated pending spawn activates as parked"
        );
        self.armed = false;
    }

    /// Publish a suspended task without creating queue membership.
    pub(crate) fn publish_suspended(mut self) {
        assert_eq!(
            self.process.status,
            ProcessStatus::Suspended,
            "a held pending spawn activates suspended"
        );
        self.armed = false;
    }
}

impl<P: SchedulingPolicy> Drop for SeatedPendingSpawnTask<'_, '_, P> {
    fn drop(&mut self) {
        if self.armed {
            let key = pool_key(&self.pid);
            self.pool.in_queue.remove(&key);
            self.pool.tasks.remove(&key);
            self.process.status = self.restored.clone();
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
    use dreamvm_process::{
        PidActivationError, ProcessPriority, ProcessTable, SpawnIntent, SpawnOpts,
    };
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
    fn pending_spawn_activates_before_queue_observation_sees_its_token() {
        let atom_table = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(Arc::clone(&atom_table));
        let module_name = atom_table.intern("pending_activation").unwrap();
        let function = atom_table.intern("run").unwrap();
        let child = table
            .try_spawn_beam(
                SpawnOpts {
                    priority: Some(ProcessPriority::Max),
                    ..SpawnOpts::default()
                },
                SpawnIntent::Mfa {
                    module: module_name,
                    function,
                    args: Vec::new(),
                },
            )
            .expect("pending child admission");
        let intent = table
            .take_spawn_intent(&child)
            .expect("the owner consumes the pending intent");
        drop(intent);

        let directory = table.pid_directory_handle();
        let generation = directory
            .directory_generation(&child)
            .expect("pending child generation");
        let activation = directory
            .prepare_pending_spawn_activation(&child, generation)
            .expect("exact pending activation");

        let module = Arc::new(empty_module(&atom_table));
        let interp = Process::new(child.clone());
        let task = Task::new(child.clone(), interp, module, Priority::Max);
        let mut pool: Pool<LatencyPolicy> = Pool::new();
        let observer = pool.run_queue_observer();
        let admission = pool
            .prepare_pending_spawn_task_admission()
            .expect("empty pool retains activation capacity");
        let process = table.get_mut(&child).expect("pending child resident");
        let seated = admission.seat(process, task);

        assert_eq!(seated.process_status(), ProcessStatus::Runnable);
        assert_eq!(
            observer.len(),
            0,
            "private task seating must not publish a Chase-Lev token"
        );

        activation.publish();
        assert_eq!(directory.directory_generation(&child), Some(generation));
        assert!(matches!(
            directory.prepare_pending_spawn_activation(&child, generation),
            Err(PidActivationError::NotPendingSpawn)
        ));
        assert_eq!(
            observer.len(),
            0,
            "Active publication must still precede queue publication"
        );

        seated.publish_front();
        assert_eq!(
            observer.len(),
            1,
            "the child becomes runnable only at the final queue tail"
        );
        assert_eq!(pool.dequeue(), Some(child));
    }

    #[test]
    fn abandoned_pending_spawn_seating_restores_created_without_queue_residue() {
        let atom_table = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(Arc::clone(&atom_table));
        let child = table
            .try_spawn_beam(
                SpawnOpts::default(),
                SpawnIntent::Mfa {
                    module: atom_table.intern("pending_rollback").unwrap(),
                    function: atom_table.intern("run").unwrap(),
                    args: Vec::new(),
                },
            )
            .expect("pending child admission");
        drop(
            table
                .take_spawn_intent(&child)
                .expect("the owner consumes the pending intent"),
        );
        let directory = table.pid_directory_handle();
        let generation = directory
            .directory_generation(&child)
            .expect("pending child generation");
        let activation = directory
            .prepare_pending_spawn_activation(&child, generation)
            .expect("exact pending activation");

        let mut pool: Pool<LatencyPolicy> = Pool::new();
        let task = Task::new(
            child.clone(),
            Process::new(child.clone()),
            Arc::new(empty_module(&atom_table)),
            Priority::Normal,
        );
        let seated = pool
            .prepare_pending_spawn_task_admission()
            .expect("empty pool retains activation capacity")
            .seat(table.get_mut(&child).expect("pending child resident"), task);
        drop(seated);
        drop(activation);

        assert_eq!(
            table.get(&child).expect("child remains pending").status,
            ProcessStatus::Created
        );
        assert!(!pool.has_task(&child));
        assert!(!pool.has_runnable());
        assert!(pool.dequeue().is_none());
        assert!(
            directory
                .prepare_pending_spawn_activation(&child, generation)
                .is_ok(),
            "abandonment leaves the exact directory cell PendingSpawn"
        );
    }

    #[test]
    fn a_suspended_pending_spawn_activates_held_and_off_the_run_queue() {
        let atom_table = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(Arc::clone(&atom_table));
        let child = table
            .try_spawn_beam(
                SpawnOpts::default(),
                SpawnIntent::Mfa {
                    module: atom_table.intern("pending_suspend").unwrap(),
                    function: atom_table.intern("run").unwrap(),
                    args: Vec::new(),
                },
            )
            .expect("pending child admission");
        drop(
            table
                .take_spawn_intent(&child)
                .expect("the owner consumes the pending intent"),
        );
        let suspender = table
            .try_spawn_beam(
                SpawnOpts::default(),
                SpawnIntent::Mfa {
                    module: atom_table.intern("pending_suspend").unwrap(),
                    function: atom_table.intern("hold").unwrap(),
                    args: Vec::new(),
                },
            )
            .expect("suspender admission");
        table.suspend_target(&suspender, &child);
        assert_eq!(
            table.get(&child).expect("child resident").status,
            ProcessStatus::Suspended,
            "the hold lands while the child is still pending"
        );

        let directory = table.pid_directory_handle();
        let generation = directory
            .directory_generation(&child)
            .expect("pending child generation");
        let activation = directory
            .prepare_pending_spawn_activation(&child, generation)
            .expect("exact pending activation");

        let mut pool: Pool<LatencyPolicy> = Pool::new();
        let new_task = || {
            Task::new(
                child.clone(),
                Process::new(child.clone()),
                Arc::new(empty_module(&atom_table)),
                Priority::Normal,
            )
        };
        let seated = pool
            .prepare_pending_spawn_task_admission()
            .expect("empty pool retains activation capacity")
            .seat_suspended(
                table.get_mut(&child).expect("pending child resident"),
                new_task(),
            );
        drop(seated);
        assert_eq!(
            table.get(&child).expect("child resident").status,
            ProcessStatus::Suspended,
            "rollback preserves the hold it found"
        );
        assert!(!pool.has_task(&child));

        let seated = pool
            .prepare_pending_spawn_task_admission()
            .expect("rolled-back seating retained no state")
            .seat_suspended(
                table.get_mut(&child).expect("pending child resident"),
                new_task(),
            );
        assert_eq!(seated.process_status(), ProcessStatus::Suspended);
        activation.publish();
        seated.publish_suspended();

        assert_eq!(
            table.get(&child).expect("child resident").status,
            ProcessStatus::Suspended
        );
        assert!(pool.has_task(&child));
        assert!(!pool.has_runnable());
        assert!(!pool.is_in_queue(&child));

        assert_eq!(table.resume_target(&suspender, &child), Some(0));
        assert_eq!(
            table.get(&child).expect("child resident").status,
            ProcessStatus::Runnable
        );
        pool.wake(child.clone());
        assert_eq!(pool.dequeue(), Some(child));
    }

    #[test]
    fn a_resumed_pending_spawn_still_activates() {
        let atom_table = Arc::new(AtomTable::default());
        let mut table = ProcessTable::new(Arc::clone(&atom_table));
        let child = table
            .try_spawn_beam(
                SpawnOpts::default(),
                SpawnIntent::Mfa {
                    module: atom_table.intern("pending_resume").unwrap(),
                    function: atom_table.intern("run").unwrap(),
                    args: Vec::new(),
                },
            )
            .expect("pending child admission");
        drop(
            table
                .take_spawn_intent(&child)
                .expect("the owner consumes the pending intent"),
        );
        let suspender = table
            .try_spawn_beam(
                SpawnOpts::default(),
                SpawnIntent::Mfa {
                    module: atom_table.intern("pending_resume").unwrap(),
                    function: atom_table.intern("hold").unwrap(),
                    args: Vec::new(),
                },
            )
            .expect("suspender admission");
        table.suspend_target(&suspender, &child);
        assert_eq!(table.resume_target(&suspender, &child), Some(0));
        assert_eq!(
            table.get(&child).expect("child resident").status,
            ProcessStatus::Runnable,
            "a resumed pending child is Runnable with no task"
        );

        let directory = table.pid_directory_handle();
        let generation = directory
            .directory_generation(&child)
            .expect("pending child generation");
        let activation = directory
            .prepare_pending_spawn_activation(&child, generation)
            .expect("exact pending activation");

        let mut pool: Pool<LatencyPolicy> = Pool::new();
        let new_task = || {
            Task::new(
                child.clone(),
                Process::new(child.clone()),
                Arc::new(empty_module(&atom_table)),
                Priority::Normal,
            )
        };
        let seated = pool
            .prepare_pending_spawn_task_admission()
            .expect("empty pool retains activation capacity")
            .seat(
                table.get_mut(&child).expect("pending child resident"),
                new_task(),
            );
        drop(seated);
        assert_eq!(
            table.get(&child).expect("child resident").status,
            ProcessStatus::Runnable,
            "rollback preserves the pre-seat Runnable status"
        );
        assert!(!pool.has_task(&child));

        let seated = pool
            .prepare_pending_spawn_task_admission()
            .expect("rolled-back seating retained no state")
            .seat(
                table.get_mut(&child).expect("pending child resident"),
                new_task(),
            );
        activation.publish();
        seated.publish_front();

        assert_eq!(
            table.get(&child).expect("child resident").status,
            ProcessStatus::Runnable
        );
        assert_eq!(pool.dequeue(), Some(child));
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
