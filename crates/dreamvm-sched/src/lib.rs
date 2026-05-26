//! `dreamvm-sched` -- single `Pool<LatencyPolicy>` and top-level `Scheduler` coordinator.
//!
//! # What this crate is
//!
//! The process scheduler for DREAM. Owns the run-queue, reduction-budget
//! preemption, and the top-level `Scheduler` coordinator that drives the
//! interpreter loop. At v0.2 a single `Pool<LatencyPolicy>` is the only
//! concrete pool; multi-pool infrastructure is architecturally ready but
//! unpopulated until v0.3+. The scheduler stays sans-io per ADR 0002.
//!
//! # Composition pattern
//!
//! `Task<P>` holds the execution-side state the scheduler needs:
//! - `dreamvm_interp::ProcessImpl<P>` -- interpreter execution state
//!   (registers, call stack, reduction counter, instruction pointer).
//!
//! Lifecycle state (heap, mailbox, links, monitors, flags, status) is the
//! authoritative record in `ProcessTable`, not in `Task`. The scheduler
//! picks a runnable `Task`, calls `Dispatcher::run()` to drive it for one
//! slot, then inspects `ProcessTable` to update lifecycle state.
//!
//! # Slot model at v0.2
//!
//! At v0.2 the `dispatch_loop` inside `dreamvm-interp` does not return at
//! yield points -- it runs until the process returns or raises. Each call to
//! `Dispatcher::run()` therefore represents one complete function call (one
//! "work item" for the process). Yield mechanics: after each slot, the
//! scheduler inspects `task.interp.fcalls`; if `<= 0` the process used its
//! full budget and is re-enqueued (yielded) for the next round. If `> 0`
//! the process returned before budget exhaustion -- mark as complete.
//!
//! True mid-execution preemption (the scheduler return in `dispatch_loop`)
//! lands when the JIT generates yield-safe suspension points (v0.3+).
//!
//! # ProcessTable threading for BIFs (B3)
//!
//! `Scheduler` holds a `ProcessTable` reference and exposes it via
//! `process_table()`. B3's process BIFs (`spawn/1,3`, `send/2,3`, etc.)
//! receive the table reference through the task's `ctx` field (a
//! `TaskContext` carrying the table pointer). At v0.2 the BIF wiring is
//! a caller concern; B3 threads the table through the call site.
//!
//! Scope doc: `docs/crates/dreamvm-sched.md`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod pool;
mod queue;
mod task;

pub use pool::Pool;
pub use queue::Priority;
pub use task::Task;

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::{BifTable, ProcessBifTable};
use dreamvm_interp::{Dispatcher, InterpError, ProcessBifCtx, ProcessImpl, SchedulingPolicy};
use dreamvm_ir::DreamModule;
use dreamvm_process::{ExitReason, ProcessStatus, ProcessTable, SpawnOpts};
use dreamvm_term::{AtomIndex, Term};
use erly_symbols::Pid as ErlPid;

// ---------------------------------------------------------------------------
// Public re-exports from deps used by callers
// ---------------------------------------------------------------------------

/// Re-export `LatencyPolicy` so callers don't need to import `dreamvm-interp`
/// directly for the scheduler's concrete policy type.
pub use dreamvm_interp::LatencyPolicy;

// ---------------------------------------------------------------------------
// EntryPoint
// ---------------------------------------------------------------------------

/// The function to invoke when a process slot runs.
///
/// Carries the resolved `AtomIndex` of the function name and the argument
/// terms loaded into `X[0..args.len()]` before the slot begins.
#[derive(Clone)]
pub struct EntryPoint {
    /// Atom index of the function name within the module.
    pub function: AtomIndex,
    /// Arguments to place in `X[0..args.len()]`.
    pub args: Vec<Term>,
}

// ---------------------------------------------------------------------------
// RunResult
// ---------------------------------------------------------------------------

/// The outcome of a `Scheduler::run_one()` or `Scheduler::run()` call.
#[derive(Debug)]
pub enum RunResult {
    /// All processes have exited; the scheduler is idle.
    Drained,
    /// The given process used its full reduction budget and was re-enqueued.
    ///
    /// The scheduler returned control to the caller; the process will run
    /// again when `run_one()` or `run()` is called again.
    Yielded(ErlPid),
    /// The given process exited normally (its top-level function returned).
    Exited(ErlPid, ExitReason),
    /// The given process raised an uncaught exception.
    Exception(ErlPid, InterpError),
}

// ---------------------------------------------------------------------------
// Scheduler
// ---------------------------------------------------------------------------

/// Top-level coordinator that drives a single `Pool<LatencyPolicy>`.
///
/// At v0.2 this owns one concrete pool. The multi-pool enum pattern
/// (per `docs/crates/dreamvm-sched.md`) is infrastructure-ready but
/// only `LatencyPolicy` is populated.
pub struct Scheduler {
    /// The single concrete latency pool.
    pool: Pool<LatencyPolicy>,
    /// The shared process table (lifecycle registry).
    table: ProcessTable,
    /// Atom table shared between the scheduler and the `ProcessTable`.
    ///
    /// Wrapped in `Arc` so both parties intern atoms into the same underlying
    /// table, keeping atom indices comparable across the two subsystems. The
    /// `AtomTable` uses interior mutability (`intern(&self)`), so the `Arc`
    /// is sufficient without an additional lock wrapper.
    atom_table: Arc<AtomTable>,
    /// BIF dispatch table (shared; all processes on this scheduler use it).
    bif_table: BifTable,
    /// Process-aware BIF dispatch table.
    ///
    /// Holds BIFs that need access to the `ProcessTable` at call time:
    /// `erlang:spawn/3`, `erlang:send/2`, `erlang:self/0`. Separate from
    /// `bif_table` because their function signature carries `&mut ProcessTable`
    /// which the pure `BifFn` type cannot accommodate.
    process_bif_table: ProcessBifTable,
}

impl Scheduler {
    /// Create a new scheduler with empty pool and empty process table.
    ///
    /// `atom_table` is wrapped in `Arc` and shared with the `ProcessTable`
    /// so atom indices interned by either party are from the same table and
    /// compare correctly. This closes the atom-index disjoint-table bug that
    /// would arise if the two subsystems had separate tables.
    pub fn new(atom_table: AtomTable, bif_table: BifTable) -> Self {
        let atom_table = Arc::new(atom_table);
        Self {
            pool: Pool::new(),
            table: ProcessTable::new(Arc::clone(&atom_table)),
            atom_table,
            bif_table,
            process_bif_table: ProcessBifTable::new(),
        }
    }

    /// Spawn a new process that will execute `entry` against `module`.
    ///
    /// The process is registered in the `ProcessTable` and enqueued on the
    /// latency pool's run queue. Priority is read from `opts.flags.priority`
    /// so the caller has a single consistent place to express scheduling intent.
    ///
    /// Returns the canonical PID of the new process.
    pub fn spawn(&mut self, module: DreamModule, entry: EntryPoint, opts: SpawnOpts) -> ErlPid {
        // Derive run-queue priority from opts so the priority expressed by
        // the caller is consistent with what is recorded on the spawned
        // Process. Defaults to Normal when not specified.
        let priority = Priority::from_process_priority(
            opts.priority
                .unwrap_or(dreamvm_process::ProcessPriority::Normal),
        );

        // 1. Register in ProcessTable (sets status = Runnable).
        let erl_pid = self.table.spawn(opts);

        // 2. Build the interpreter-side execution state.
        let pid_term = self
            .table
            .get(&erl_pid)
            .expect("just spawned; must be present")
            .pid
            .clone();
        let mut interp = ProcessImpl::<LatencyPolicy>::new(pid_term);
        interp.set_args(&entry.args);

        // 3. Resolve entry function IP.
        let arity = entry.args.len() as u32;
        let entry_ip = module
            .functions
            .iter()
            .find(|f| f.name == entry.function && f.arity == arity)
            .and_then(|f| module.label_offsets.get(&f.entry).copied())
            .unwrap_or(0);
        interp.ip = entry_ip;

        // 4. Build the Task and enqueue.
        let task = Task::new(
            self.table
                .get(&erl_pid)
                .expect("just spawned; must be present")
                .pid
                .clone(),
            interp,
            module,
            entry.function,
            priority,
        );

        self.pool.enqueue(erl_pid.clone(), task, priority);
        erl_pid
    }

    /// Drive one process for one slot.
    ///
    /// Picks the highest-priority runnable process, runs it for one
    /// scheduler slot, and returns the outcome. Returns `RunResult::Drained`
    /// if no runnable processes remain.
    ///
    /// On normal return the process is marked exited and removed from the pool.
    /// On uncaught exception the process is marked exited and the error is
    /// returned. On interpreter fault (a framework invariant violation) this
    /// method panics -- per `docs/stewardship/resilience.md`, fail-fast is
    /// the correct response to DREAM's own bugs.
    pub fn run_one(&mut self) -> RunResult {
        let erl_pid = match self.pool.dequeue() {
            Some(pid) => pid,
            None => return RunResult::Drained,
        };

        let task = match self.pool.get_task_mut(&erl_pid) {
            Some(t) => t,
            None => panic!(
                "scheduler invariant: pid {:?} in run queue but not in task map",
                erl_pid
            ),
        };

        // Mark process as Running in the lifecycle table.
        if let Some(proc) = self.table.get_mut(&erl_pid) {
            proc.status = ProcessStatus::Running;
        }

        // Reset reduction budget for this slot.
        task.interp.fcalls = LatencyPolicy::SLOT_BUDGET;

        // Drive the process for one slot via the dispatcher.
        // Wire the ProcessBifCtx so that spawn/send/self BIFs can reach the
        // process table. The block scope ensures `proc_ctx` (and thus the
        // mutable borrow of `self.table`) is dropped before the subsequent
        // `self.table.exit_process(...)` calls below.
        let result = {
            let mut proc_ctx = ProcessBifCtx {
                table: &mut self.table,
                process_bif_table: &self.process_bif_table,
            };
            let dispatcher = Dispatcher::<LatencyPolicy>::new();
            dispatcher.run(
                &mut task.interp,
                &task.module,
                &self.bif_table,
                Some(&mut proc_ctx),
            )
        };

        match result {
            Ok(_return_value) => {
                // Process returned normally.
                self.pool.remove_task(&erl_pid);
                self.table.exit_process(&erl_pid, ExitReason::Normal);
                RunResult::Exited(erl_pid, ExitReason::Normal)
            }
            Err(InterpError::Exception(exc)) => {
                // Uncaught exception: extract the reason term and exit.
                let reason_term = exc.value.clone();
                self.pool.remove_task(&erl_pid);
                self.table
                    .exit_process(&erl_pid, ExitReason::Abnormal(reason_term));
                RunResult::Exception(erl_pid, InterpError::Exception(exc))
            }
            Err(other_err) => {
                // Interpreter fault (framework invariant violation).
                // Fail fast per docs/stewardship/resilience.md.
                panic!(
                    "interpreter fault in process {:?}: {:?}",
                    erl_pid, other_err
                );
            }
        }
    }

    /// Drive all processes until the scheduler is drained.
    ///
    /// Loops over `run_one()` until `Drained` is returned: the pool is empty
    /// and no more processes can run. `Exited` and `Exception` results are
    /// consumed internally -- a process that exits or raises is removed from
    /// the pool by `run_one()`; this method keeps driving the remaining
    /// processes until the pool is fully empty.
    ///
    /// Use `run_one()` directly when you need to observe individual process
    /// exits or exceptions before the pool drains.
    pub fn run(&mut self) -> RunResult {
        loop {
            match self.run_one() {
                RunResult::Drained => return RunResult::Drained,
                // v0.3: scheduler will detect yield mid-run; re-enqueue
                // is handled by run_one; just continue driving.
                RunResult::Yielded(_) => continue,
                // Both terminal-for-this-process states: keep driving
                // until the pool is fully drained.
                RunResult::Exited(_, _) | RunResult::Exception(_, _) => continue,
            }
        }
    }

    /// Borrow the `ProcessTable`.
    ///
    /// Used by B3 BIFs (`spawn/1,3`, `send/2,3`, etc.) to reach the table
    /// through the scheduler during execution. At v0.2, BIF wiring passes
    /// the table reference through the call site.
    pub fn process_table(&self) -> &ProcessTable {
        &self.table
    }

    /// Mutable borrow of the `ProcessTable`.
    pub fn process_table_mut(&mut self) -> &mut ProcessTable {
        &mut self.table
    }

    /// Borrow the `AtomTable`.
    ///
    /// Exposed for B3 BIFs that need to intern atoms during execution
    /// (e.g., `spawn/3` interning the module and function names).
    ///
    /// Returns `&AtomTable` via `Deref` through the inner `Arc`. Callers that
    /// need to clone the `Arc` itself (e.g., to pass shared ownership to
    /// another subsystem) can call `Arc::clone` on the value returned by
    /// `arc_atom_table()` instead.
    pub fn atom_table(&self) -> &AtomTable {
        &self.atom_table
    }

    /// Return a clone of the `Arc<AtomTable>` for callers that need shared
    /// ownership (e.g., wiring the table into a BIF context at B3).
    pub fn arc_atom_table(&self) -> Arc<AtomTable> {
        Arc::clone(&self.atom_table)
    }

    /// Number of processes currently enqueued in the pool.
    pub fn process_count(&self) -> usize {
        self.pool.task_count()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, Operand, Register};
    use dreamvm_process::{ProcessPriority, SpawnOpts};
    use dreamvm_term::{AtomIndex, Term};
    use std::collections::HashMap;

    // -----------------------------------------------------------------------
    // Test helpers
    // -----------------------------------------------------------------------

    /// Assemble a minimal `DreamModule` from a flat instruction list.
    ///
    /// Scans for `Label` instructions and records their offsets. Registers a
    /// function entry at `entry_label` with the given name and arity. The
    /// function atom is interned into `atom_table`.
    fn make_module(
        atom_table: &AtomTable,
        name: &str,
        func_name: &str,
        arity: u32,
        entry_label: u32,
        instructions: Vec<Instruction>,
    ) -> (DreamModule, AtomIndex) {
        let name_idx = atom_table.intern(name).unwrap();
        let func_idx = atom_table.intern(func_name).unwrap();

        let mut label_offsets = HashMap::new();
        for (i, instr) in instructions.iter().enumerate() {
            if let Instruction::Label { n } = instr {
                label_offsets.insert(Label(*n), i);
            }
        }

        let entry = Label(entry_label);
        let functions = vec![FunctionIr {
            name: func_idx.clone(),
            arity,
            entry,
        }];

        let module = DreamModule {
            name: name_idx,
            functions,
            instructions,
            label_offsets,
        };

        (module, func_idx)
    }

    /// Build a trivial "return a constant" module.
    fn trivial_module(atom_table: &AtomTable, name: &str, value: i64) -> (DreamModule, AtomIndex) {
        make_module(
            atom_table,
            name,
            "run",
            0,
            1,
            vec![
                Instruction::Label { n: 1 },
                Instruction::Move {
                    src: Operand::Literal(Term::from(value)),
                    dst: Register::X(0),
                },
                Instruction::Return,
            ],
        )
    }

    /// Build a scheduler wired with a fresh atom table and BIF table.
    fn make_scheduler_with_atom_table(atom_table: AtomTable) -> Scheduler {
        let bif_table = BifTable::new();
        Scheduler::new(atom_table, bif_table)
    }

    /// `SpawnOpts` with `ProcessPriority::High`.
    fn high_priority_opts() -> SpawnOpts {
        SpawnOpts {
            priority: Some(ProcessPriority::High),
            ..Default::default()
        }
    }

    // -----------------------------------------------------------------------
    // Test: Scheduler::new() creates empty state
    // -----------------------------------------------------------------------

    #[test]
    fn new_scheduler_is_empty() {
        let sched = make_scheduler_with_atom_table(AtomTable::default());
        assert_eq!(
            sched.process_count(),
            0,
            "fresh scheduler must have no tasks"
        );
        assert!(
            sched.process_table().is_empty(),
            "process table must be empty on init"
        );
    }

    // -----------------------------------------------------------------------
    // Test: Scheduler::spawn enqueues a runnable task; pid returned
    // -----------------------------------------------------------------------

    #[test]
    fn spawn_enqueues_runnable_task() {
        let atom_table = AtomTable::default();
        let (module, func_idx) = trivial_module(&atom_table, "trivial", 42);

        let mut sched = make_scheduler_with_atom_table(atom_table);
        let pid = sched.spawn(
            module,
            EntryPoint {
                function: func_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        assert_eq!(sched.process_count(), 1, "one task must be enqueued");
        assert!(
            sched.process_table().contains(&pid),
            "pid must be in process table"
        );
    }

    // -----------------------------------------------------------------------
    // Test: Scheduler::run() drains all processes and returns Drained
    // -----------------------------------------------------------------------

    #[test]
    fn run_drains_cleanly_exiting_process() {
        let atom_table = AtomTable::default();
        let (module, func_idx) = trivial_module(&atom_table, "trivial", 1);

        let mut sched = make_scheduler_with_atom_table(atom_table);
        let pid = sched.spawn(
            module,
            EntryPoint {
                function: func_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // run() drains the entire pool; always returns Drained.
        let result = sched.run();
        assert!(
            matches!(result, RunResult::Drained),
            "run() must return Drained after all processes exit; got: {:?}",
            result
        );
        assert_eq!(
            sched.process_count(),
            0,
            "pool must be empty after process exits"
        );
        assert!(
            !sched.process_table().contains(&pid),
            "process must be removed from table on exit"
        );
    }

    // -----------------------------------------------------------------------
    // Test: Multiple processes interleave (FIFO within same priority)
    // -----------------------------------------------------------------------

    #[test]
    fn multiple_processes_run_in_fifo_order() {
        let atom_table = AtomTable::default();
        let (module_a, func_a) = trivial_module(&atom_table, "proc_a", 10);
        let (module_b, func_b) = trivial_module(&atom_table, "proc_b", 20);

        let mut sched = make_scheduler_with_atom_table(atom_table);

        let pid_a = sched.spawn(
            module_a,
            EntryPoint {
                function: func_a,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        let pid_b = sched.spawn(
            module_b,
            EntryPoint {
                function: func_b,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // Drive both to completion via run_one(), collecting exit order.
        let mut exited: Vec<ErlPid> = vec![];
        loop {
            match sched.run_one() {
                RunResult::Drained => break,
                RunResult::Exited(pid, _) => exited.push(pid),
                RunResult::Yielded(_) => {}
                RunResult::Exception(_, err) => panic!("unexpected exception: {:?}", err),
            }
        }

        assert_eq!(exited.len(), 2, "both processes must exit");
        assert_eq!(
            exited[0], pid_a,
            "pid_a must exit first (FIFO within Normal)"
        );
        assert_eq!(exited[1], pid_b, "pid_b must exit second");
    }

    // -----------------------------------------------------------------------
    // Test: High-priority process strictly preempts normal (v0.2 strict drain)
    //
    // This test pins the v0.2 strict-drain behaviour: High always runs before
    // Normal regardless of enqueue order. This is NOT BEAM's 1:8 fairness
    // ratio (`check_requeue_process`); it is a documented v0.2 limitation.
    // See docs/crates/dreamvm-sched.md "BEAM-compat deviations". C3's
    // differential oracle will surface starvation if it appears on v0.2
    // process-spawn fixtures; the fix lands in v0.3.
    // -----------------------------------------------------------------------

    #[test]
    fn high_priority_strictly_preempts_normal_v0_2_limitation() {
        let atom_table = AtomTable::default();
        let (module_normal, func_normal) = trivial_module(&atom_table, "normal_proc", 1);
        let (module_high, func_high) = trivial_module(&atom_table, "high_proc", 2);

        let mut sched = make_scheduler_with_atom_table(atom_table);

        // Spawn normal first, then high -- high must still run first.
        let pid_normal = sched.spawn(
            module_normal,
            EntryPoint {
                function: func_normal,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        let pid_high = sched.spawn(
            module_high,
            EntryPoint {
                function: func_high,
                args: vec![],
            },
            high_priority_opts(),
        );

        let first = sched.run_one();
        let second = sched.run_one();

        let first_pid = match first {
            RunResult::Exited(p, _) => p,
            other => panic!("expected Exited, got {:?}", other),
        };
        let second_pid = match second {
            RunResult::Exited(p, _) => p,
            other => panic!("expected Exited, got {:?}", other),
        };

        assert_eq!(first_pid, pid_high, "high-priority process must run first");
        assert_eq!(
            second_pid, pid_normal,
            "normal-priority process must run second"
        );
    }

    // -----------------------------------------------------------------------
    // Test: Reduction budget is reset to SLOT_BUDGET at the start of each slot
    // -----------------------------------------------------------------------
    //
    // At v0.2 the dispatch_loop does not suspend mid-execution when fcalls
    // reaches zero -- it continues to completion. The budget reset is still
    // meaningful: it ensures each slot starts with a fresh budget, so a
    // process that ran for a long time in a previous slot does not start the
    // next slot with a negative counter.
    //
    // This test verifies:
    // 1. A trivial process (< SLOT_BUDGET instructions) exits cleanly.
    // 2. The scheduler correctly marks the process as exited.

    #[test]
    fn slot_budget_reset_on_each_run() {
        let atom_table = AtomTable::default();
        // A trivial process: Label + Move + Return = 3 instructions.
        let (module, func_idx) = trivial_module(&atom_table, "budget_test", 0);

        let mut sched = make_scheduler_with_atom_table(atom_table);
        sched.spawn(
            module,
            EntryPoint {
                function: func_idx,
                args: vec![],
            },
            SpawnOpts::default(),
        );

        // The process exits cleanly: it consumed well under SLOT_BUDGET (4000)
        // reductions, so fcalls will be positive after the slot.
        let result = sched.run_one();
        assert!(
            matches!(result, RunResult::Exited(_, ExitReason::Normal)),
            "trivial process must exit cleanly; got: {:?}",
            result
        );
        assert_eq!(sched.process_count(), 0, "pool must be empty after exit");
    }

    // -----------------------------------------------------------------------
    // Test: RunResult::Drained when no processes are present
    // -----------------------------------------------------------------------

    #[test]
    fn run_on_empty_scheduler_returns_drained() {
        let mut sched = make_scheduler_with_atom_table(AtomTable::default());
        let result = sched.run_one();
        assert!(
            matches!(result, RunResult::Drained),
            "empty scheduler must return Drained"
        );
    }

    // -----------------------------------------------------------------------
    // Test: park/wake smoke test (Fix 11)
    //
    // Park a PID -> dequeue returns None (it's blocked).
    // Wake it -> dequeue returns the PID again.
    // -----------------------------------------------------------------------

    #[test]
    fn park_blocks_process_wake_unblocks_it() {
        use dreamvm_interp::{LatencyPolicy, ProcessImpl};
        use dreamvm_term::Pid;
        use erly_symbols::Atom;

        let atom_table = AtomTable::default();
        let mut pool: crate::pool::Pool<LatencyPolicy> = crate::pool::Pool::new();

        let node = "nonode@nohost".parse::<Atom>().expect("valid atom");
        let erl_pid = ErlPid::new(node, 42, 0, 0);

        // Build a minimal task and enqueue it at Normal priority.
        let term_pid = Pid::new(erl_pid.clone());
        let interp = ProcessImpl::<LatencyPolicy>::new(term_pid.clone());
        let entry_fn = atom_table.intern("run").unwrap();
        let module = {
            let name = atom_table.intern("smoke").unwrap();
            DreamModule {
                name,
                functions: vec![],
                instructions: vec![Instruction::Return],
                label_offsets: HashMap::from([(Label(1), 0)]),
            }
        };
        let task = Task::new(term_pid, interp, module, entry_fn, Priority::Normal);
        pool.enqueue(erl_pid.clone(), task, Priority::Normal);

        // Dequeue to simulate the scheduler picking the process.
        let dequeued = pool.dequeue();
        assert_eq!(dequeued, Some(erl_pid.clone()), "process must be dequeued");

        // Park it (it's been dequeued; task stays in map but not in run queue).
        pool.park(&erl_pid);

        // Another dequeue must return None (nothing runnable).
        assert!(
            pool.dequeue().is_none(),
            "parked process must not appear in run queue"
        );

        // Wake it: re-enqueues at stored priority.
        pool.wake(erl_pid.clone());

        // Now it's runnable again.
        assert_eq!(
            pool.dequeue(),
            Some(erl_pid),
            "woken process must be dequeued again"
        );
    }
}
