//! `Pool<P>` -- a run queue and task map for processes on scheduling policy `P`.
//!
//! `Pool<P>` is generic over `P: SchedulingPolicy` so the monomorphized
//! dispatcher inside each pool generates zero-cost, policy-specific code.
//! At v0.2 only `Pool<LatencyPolicy>` is instantiated; the generic shape
//! is infrastructure-ready for v0.3+ pools.
//!
//! # Structure
//!
//! - `run_queue`: a `PriorityQueue` of runnable PIDs, ordered by priority
//!   then enqueue order (FIFO within a level).
//! - `tasks`: a `HashMap<ErlPid, Task<P>>` holding the per-process
//!   composition of lifecycle state + execution state.
//!
//! The pool does NOT own the `ProcessTable` -- that lives in the `Scheduler`
//! and is threaded through to BIFs at v0.2 via the call site. This keeps
//! the pool focused on scheduling mechanics (queue management, task storage)
//! without coupling it to the lifecycle registry.

use std::collections::{HashMap, HashSet};

use dreamvm_interp::SchedulingPolicy;
use erly_symbols::Pid as ErlPid;

use crate::queue::{Priority, PriorityQueue, StealHandles};
use crate::task::Task;

/// Identity `Hasher` over a single `u64` -- the packed local-pid key. See the
/// `ProcessTable::LocalPidMap` twin in `dreamvm-process`: keying the pool's
/// per-process maps by the full `ErlPid` SipHashed the pid's node `Atom`
/// (`Arc<str>`) on every enqueue / wake / task lookup. The pool is
/// scheduler-internal -- it only ever holds and is queried about LOCAL processes
/// (foreign pids are routed to dist before they reach here, and sibling-owned
/// pids are still local-node with a node-unique `(id, serial)`), so a packed
/// `(id, serial)` key is a collision-free identity with no node gate needed.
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

/// Pack a local pid into its map key. `id` in the LOW bits (hashbrown buckets on
/// the low bits, and the identity hasher passes the key through verbatim); `serial`
/// is 0 for live pids, so id-high would collapse every pid into one bucket.
#[inline]
fn pool_key(pid: &ErlPid) -> u64 {
    (pid.id() as u64) | ((pid.serial() as u64) << 32)
}

/// A run queue and task storage for processes on policy `P`.
///
/// Generic over `P: SchedulingPolicy`. At v0.2 only
/// `Pool<LatencyPolicy>` is instantiated; the generic shape is
/// infrastructure-ready for additional pools in v0.3+.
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
}

impl<P: SchedulingPolicy> Pool<P> {
    /// Create a new empty pool.
    pub fn new() -> Self {
        Self {
            run_queue: PriorityQueue::new(),
            in_queue: PidHashSet::default(),
            tasks: PidHashMap::default(),
        }
    }

    /// Enqueue a task at the given priority.
    ///
    /// Inserts `task` into the task map and `pid` into the run queue.
    /// The task's `process.status` should be `Runnable` at this point;
    /// `Pool` does not enforce this -- it is the caller's responsibility.
    /// A PID already on the queue is a no-op on the queue side (the task
    /// map still gets the new task), preserving the run-queue-membership
    /// invariant.
    pub fn enqueue(&mut self, pid: ErlPid, task: Task<P>, priority: Priority) {
        self.tasks.insert(pool_key(&pid), task);
        if self.in_queue.insert(pool_key(&pid)) {
            self.run_queue.enqueue(pid, priority);
        }
    }

    /// Enqueue a task at the **front** of its priority sub-queue.
    ///
    /// Identical to [`Self::enqueue`] except the PID is placed at the front of
    /// its priority sub-queue so it runs before any process that was already
    /// queued at the same priority.  Used by `drain_spawn_intents` to give
    /// freshly spawned processes priority over already-runnable processes,
    /// matching OTP's effective behaviour where a spawned child can start
    /// executing before a single-threaded observer has a chance to call
    /// `whereis` on the name the child registers.
    ///
    /// See `PriorityQueue::enqueue_front` for the BEAM-compat rationale.
    pub fn enqueue_front(&mut self, pid: ErlPid, task: Task<P>, priority: Priority) {
        self.tasks.insert(pool_key(&pid), task);
        if self.in_queue.insert(pool_key(&pid)) {
            self.run_queue.enqueue_front(pid, priority);
        }
    }

    /// Install a task that begins its life parked.
    ///
    /// The task is retained in the task map so a later [`Self::wake`] can make
    /// it runnable, but no run-queue token is created. This is distinct from
    /// [`Self::park`], whose caller has already dequeued an existing task.
    pub fn insert_parked(&mut self, pid: &ErlPid, task: Task<P>) {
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
    pub fn dequeue(&mut self) -> Option<ErlPid> {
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
    pub fn reenqueue(&mut self, pid: ErlPid) {
        if let Some(task) = self.tasks.get(&pool_key(&pid)) {
            let prio = task.priority;
            if self.in_queue.insert(pool_key(&pid)) {
                self.run_queue.enqueue(pid, prio);
            }
        }
    }

    /// Borrow a task mutably.
    ///
    /// Used by the scheduler to access `task.interp` for `Dispatcher::run()`.
    pub fn get_task_mut(&mut self, pid: &ErlPid) -> Option<&mut Task<P>> {
        self.tasks.get_mut(&pool_key(pid))
    }

    /// Borrow a task immutably. Used by read-only snapshot paths
    /// (`Scheduler::render_process_snapshot` -- iter 36 wedge diagnostic).
    pub fn get_task(&self, pid: &ErlPid) -> Option<&Task<P>> {
        self.tasks.get(&pool_key(pid))
    }

    /// Remove a task from the pool (process has exited or raised).
    ///
    /// Scrubs `pid` from the run queue via `PriorityQueue::remove_by_pid` so
    /// that the entry does not linger as a ghost.  Also clears membership
    /// tracking so a stale wake that races with the remove cannot re-inject
    /// the pid via the membership set.
    ///
    /// The scheduler's ghost-pid skip loop (`Scheduler::run_one`) remains as
    /// a defensive fallback for any entry that races past this scrub (e.g. a
    /// `wake` call that arrives between `remove_task` and the next slot's
    /// `pool.dequeue`), but under normal operation the queue is clean after
    /// this call.
    pub fn remove_task(&mut self, pid: &ErlPid) {
        self.tasks.remove(&pool_key(pid));
        // Only scrub the run-queue deque if the pid was actually queued.
        // `remove_by_pid` drains+rebuilds all three priority lanes, so on the
        // common exit path -- a process that was just dequeued into slot and then
        // exited (so it is NOT on the queue) -- the unconditional scrub rebuilt
        // the whole run queue for nothing. `in_queue` is the O(1) membership
        // mirror; it only ever OVER-claims (a steal-pop removes the deque token
        // but leaves `in_queue` set until `reenqueue_stolen` reconciles), never
        // under-claims, so `in_queue` absent implies the deque token is absent
        // too -- skipping the scrub then is sound. (The stale-token case the
        // scrub guarded is the over-claim direction, where this still fires.)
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
    /// At v0.2 this method is present for API completeness; the receive path
    /// and wakeup path land with B3 process BIFs.
    pub fn park(&mut self, _pid: &ErlPid) {
        // The PID is no longer in the run_queue (it was dequeued before this
        // call). The task stays in self.tasks. No additional work needed at
        // v0.2.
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
    pub fn wake(&mut self, pid: ErlPid) {
        if let Some(task) = self.tasks.get(&pool_key(&pid)) {
            let prio = task.priority;
            if self.in_queue.insert(pool_key(&pid)) {
                self.run_queue.enqueue(pid, prio);
            }
        }
    }

    /// Wake a process the delivering path already flipped to `Runnable`, syncing
    /// its scheduler priority in the SAME task-map lookup that enqueues it.
    ///
    /// The classified-wake fast path (`op_send`'s resident-local send to a
    /// parked receiver) flips the target `Waiting -> Runnable` and reads its
    /// authoritative priority off the `Process` while it holds that borrow, so
    /// the scheduler never re-enters the process table for this wake. `prio` is
    /// that already-read priority; this seats it on the `Task` and enqueues in
    /// one `tasks` probe, versus [`Self::wake`]'s read-then-enqueue after a separate
    /// `sync_task_priority` lookup.
    ///
    /// Idempotent on a PID already in the run queue, exactly like [`Self::wake`]: the
    /// `in_queue` guard skips the re-push (a second same-slot send to the same
    /// now-Runnable receiver classifies as a plain wake, but this keeps the
    /// invariant even if two preflips ever raced).
    ///
    /// Returns `true` iff a task was found and seated. A was-`Waiting` receiver
    /// always has a BEAM `Task` (only a BEAM `receive` park reaches `Waiting`),
    /// so `false` is an invariant violation the caller treats as a stray.
    pub fn wake_preflipped(&mut self, pid: ErlPid, prio: Priority) -> bool {
        let Some(task) = self.tasks.get_mut(&pool_key(&pid)) else {
            return false;
        };
        task.priority = prio;
        if self.in_queue.insert(pool_key(&pid)) {
            self.run_queue.enqueue(pid, prio);
        }
        true
    }

    /// Restore a run-queue token a thief's `Stealer::steal()` removed from the
    /// deque on a DECLINED steal (multi-scheduler M2).
    ///
    /// The steal-on-idle probe selects candidates by popping the victim's
    /// run-queue deque via the raw `crossbeam_deque::Stealer`. That pop removes the
    /// token from the deque but does NOT update this `Pool`'s `in_queue` membership
    /// mirror (the `Stealer` is a bare crossbeam handle with no back-reference to
    /// the mirror). So after a steal-then-decline, `in_queue` still claims the pid
    /// is queued while the deque no longer holds it -- a desync that makes the
    /// process invisible to both `dequeue` and the wedge sentinel (which trusts
    /// `is_in_queue`), stranding a Runnable process.
    ///
    /// This reconciles the desync: it clears the stale `in_queue` entry and then
    /// re-enqueues the pid (re-pushing onto the deque and re-marking `in_queue`),
    /// so a declined candidate is scheduled again here. Called only by the victim's
    /// `grant_migration` decline paths, under its `&mut`, after the records were
    /// confirmed to remain local -- never on a granted migration (there the records
    /// leave entirely via `pack_task`, which clears `in_queue` correctly).
    pub fn reenqueue_stolen(&mut self, pid: &ErlPid) {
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
    /// The victim scheduler calls this under its `&mut` to lift the `Task<P>`
    /// (interp execution state) out of its pool so the records can be packed into
    /// a migration handoff. Scrubs the pid from the run queue and the membership
    /// set, exactly as [`remove_task`] does, but returns the owned `Task` instead
    /// of dropping it.
    ///
    /// Returns `None` if the pid has no task here (already migrated, exited, or
    /// never local) -- the victim then declines the migration request.
    ///
    /// [`remove_task`]: Self::remove_task
    pub fn pack_task(&mut self, pid: &ErlPid) -> Option<Task<P>> {
        let task = self.tasks.remove(&pool_key(pid))?;
        // Only scrub the O(n) run-queue deque if the pid was actually queued.
        // `in_queue` over-claims but never under-claims (see `remove_task`), so
        // an absent membership entry implies the deque token is absent too --
        // skipping the drain+rebuild then is sound. A migration of a process
        // currently executing in slot (not on the run queue, the common case)
        // no longer rebuilds all three lanes for nothing.
        if self.in_queue.remove(&pool_key(pid)) {
            self.run_queue.remove_by_pid(pid);
        }
        Some(task)
    }

    /// Install a migrated task into this pool.
    ///
    /// The thief scheduler calls this under its `&mut` to seat a `Task<P>` it
    /// received in a migration handoff. The task is inserted into the task map;
    /// the pid is enqueued on the run queue (at the task's stored priority) iff
    /// `runnable` -- a migrated runnable
    /// process resumes at the thief's next slot, a parked one waits to be woken.
    ///
    /// `now_slot` is the thief's current slot-clock value; it is stamped onto the
    /// task's `migrated_at_slot` so the steal-cooldown guard
    /// (`STEAL_COOLDOWN_SLOTS`) keeps this freshly-arrived process pinned-by-
    /// recency for a short window, breaking the steal-back ping-pong.
    pub fn install_migrated(
        &mut self,
        pid: ErlPid,
        mut task: Task<P>,
        runnable: bool,
        now_slot: u64,
    ) {
        let prio = task.priority;
        task.migrated_at_slot = Some(now_slot);
        self.tasks.insert(pool_key(&pid), task);
        if runnable && self.in_queue.insert(pool_key(&pid)) {
            self.run_queue.enqueue(pid, prio);
        }
    }

    /// Clone the run queue's per-level steal handles (multi-scheduler R3).
    ///
    /// At N=1 nothing steals; this is the seam R6 uses to hand a sibling
    /// scheduler the `Stealer` ends of this pool's run queue for
    /// steal-on-idle. Dormant in production today.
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
    /// probe (#25). Reads ONLY `in_queue` -- a plain set disjoint from `tasks`,
    /// where the slot's `&mut Task` (from [`Self::get_task_mut`]) lives -- via a
    /// narrow `addr_of!` projection that never forms a `&Pool` overlapping that
    /// borrow. `in_queue` is mutated only by the owning scheduler thread
    /// (a sibling steals from the crossbeam deque, never this non-concurrent
    /// set), so a read on the owning thread races nothing.
    ///
    /// # Safety
    /// `this` must point at a live `Pool` owned by the CURRENT thread, and the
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
    /// `in_queue` mirrors run-queue membership, so this is O(1). Used by the
    /// R2b switch-to-receiver decision to confirm a freshly-woken receiver is
    /// the SOLE runnable process before running it inline (no round-trip).
    pub fn runnable_count(&self) -> usize {
        self.in_queue.len()
    }

    /// Snapshot the pids currently on the run queue (runnable), release-safe.
    ///
    /// Filters the task map by `in_queue` membership, so it returns exactly the
    /// runnable subset without popping the deque. Used by the offline-scheduler
    /// evacuation to enumerate the processes to push toward online schedulers.
    pub fn runnable_pids(&self) -> Vec<ErlPid> {
        self.tasks
            .values()
            .map(|t| t.pid.inner())
            .filter(|pid| self.in_queue.contains(&pool_key(pid)))
            .cloned()
            .collect()
    }

    /// Whether a PID has a Task in this pool.
    ///
    /// Used by the spawn-intent polling in `Scheduler::run_one`: a PID
    /// registered in `ProcessTable` with a `spawn_intent` but no Task here
    /// is a pending spawn that needs a new Task created.
    pub fn has_task(&self, pid: &ErlPid) -> bool {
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
    pub fn is_in_queue(&self, pid: &ErlPid) -> bool {
        self.in_queue.contains(&pool_key(pid))
    }

    /// Iterate over all PIDs that have tasks in this pool (runnable and parked).
    ///
    /// Used by the wedge-sentinel scan to enumerate all processes without
    /// requiring access to the `ProcessTable`.
    #[cfg(debug_assertions)]
    pub fn task_pids(&self) -> impl Iterator<Item = &ErlPid> {
        self.tasks.values().map(|t| t.pid.inner())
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
    use dreamvm_term::{AtomIndex, Pid};
    use erly_symbols::Atom;
    use std::sync::Arc;

    fn make_pid(id: u32) -> ErlPid {
        let node = "nonode@nohost"
            .parse::<Atom>()
            .expect("static atom is valid");
        ErlPid::new(node, id, 0, 0)
    }

    fn make_term_pid(id: u32) -> Pid {
        Pid::new(make_pid(id))
    }

    fn make_atom_idx(atom_table: &AtomTable, name: &str) -> AtomIndex {
        atom_table.intern(name).expect("intern must succeed")
    }

    fn make_interp(id: u32) -> Process {
        Process::new(make_term_pid(id))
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
        let pid = make_term_pid(id);
        let interp = make_interp(id);
        let module = Arc::new(empty_module(atom_table));
        let entry_fn = make_atom_idx(atom_table, "run");
        Task::new(pid, interp, module, entry_fn, priority)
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
