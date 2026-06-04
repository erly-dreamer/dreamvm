# dreamvm-sched

Status: ready
Milestone: v0.2 (grew at v0.3 D2 GC trigger wireup, E2 signal wakeup path); v0.4 (A4-fixup BifCtx, A5 wiring, G2-main port-EOL, G1f link wakeups); v0.5 A4 (idle-process timer wakeup: park/unpark + receive-after timer); v0.5 K1 (blocking-I/O BIF trap/resume arm in run_one + per-BIF + ETS-scan reduction charging); v0.5 Phase 2 (`boot_executor::BootExecutor` -- live OTP-path `.boot`-script executor, unconditional since ADR 0012); ADR 0012 (Rust-AC sunset: `ApplicationController` + `AcDispatch` moved here from deleted `dreamvm-application`; `otp-interp-boot` feature gate removed); post-v0.5 #5 (DistInbox: dist-event queue threaded from DreamNode through Scheduler; `drain_dist_inbox` at slot entry; `dist_inbox_sender` accessor)
Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The process scheduler for DREAM. Owns the run-queue, reduction-budget
preemption, and the top-level `Scheduler` coordinator that drives the
interpreter loop. At v0.2 a single `Pool<LatencyPolicy>` is the only
concrete pool; the multi-pool infrastructure (`ThroughputPolicy`,
priority queues, work-stealing) is architecturally ready but
unpopulated until v0.3+. The scheduler stays sans-io per ADR 0002;
async I/O adapters are separate crates.

## Design background

BEAM's scheduler assigns each process a reduction budget (4000
reductions per v0.2; matches `CONTEXT_REDS` in OTP's `erl_vm.h:53`),
drives it through the interpreter until the budget is exhausted or the
process blocks, then picks the next runnable process. The
`SchedulingPolicy` generic (introduced in `dreamvm-interp` A1 reshape)
lets the scheduler inject per-pool reduction accounting without the
interpreter knowing which pool it is on. v0.2 ships a single
`Pool<LatencyPolicy>` (the latency-optimised shape from the A1 work)
and a `Scheduler` that owns the run queue and drives the `Dispatcher`.
Multi-pool coordination (a throughput pool, priority queues, work-
stealing across OS threads) is infrastructure-ready at v0.2 but only
one concrete pool runs.

### Slot model at v0.2

At v0.2 the `dispatch_loop` inside `dreamvm-interp` does not return at
yield points -- it runs until the process returns normally or raises an
uncaught exception. Each call to `Dispatcher::run()` therefore
represents one complete function call (one "work item" for the
process). The scheduler resets `task.interp.fcalls` to
`LatencyPolicy::SLOT_BUDGET` at the start of each slot.

True mid-execution preemption (the scheduler-return in `dispatch_loop`)
lands when the JIT generates yield-safe suspension points (v0.3+). The
hook site in `dispatch_loop` (`// v0.2: replace this stub...`) is the
integration target; adding it there without modifying B2 is
straightforward once the JIT machinery lands.

## Scope

### In scope

- `Pool<P: SchedulingPolicy>`: a run queue + pool of processes driven
  by policy `P`. Generic; only `Pool<LatencyPolicy>` is instantiated.
- `Pool<LatencyPolicy>`: the single concrete pool shipped at v0.2.
- `Scheduler`: top-level coordinator. Owns one `Pool<LatencyPolicy>`
  and a `ProcessTable`. Exposes `spawn`, `run_one`, `run`,
  `process_table`, `process_table_mut`, `atom_table`.
- `Task<P>`: the per-process composition type. Holds
  `dreamvm_process::Process` (lifecycle) and
  `dreamvm_interp::ProcessImpl<P>` (execution) in one slot.
- `PriorityQueue`: four-level run queue (max/high/normal/low, BEAM-
  compatible). Max and High are strict-priority FIFO queues; Normal and
  Low share one queue with C BEAM's 1:8 fairness ratio
  (`check_requeue_process`, `erl_process.c:4039-4054`).
- `Priority`: the four BEAM priority levels, plus `from_process_priority`
  to map `ProcessPriority` flags.
- `EntryPoint`: carries the function atom index and arguments for the
  initial scheduler-side function call.
- `RunResult`: outcome enum (`Drained`, `Yielded`, `Exited`, `Exception`).
- `DistInbox`: the bounded channel that carries `DistEvent` values from
  `DreamNode::poll_all` to the scheduler without handing a `&mut ProcessTable`
  across the crate boundary. `Scheduler` holds `dist_inbox_tx: DistInboxSender`
  and `dist_inbox_rx: DistInboxReceiver`, constructed at `Scheduler::build`.
  `Scheduler::dist_inbox_sender()` exposes a clone of the sender so the daemon
  (and future per-connection routing) can push events.
  `drain_dist_inbox()` (private) drains the receiver at each `run_one` slot
  entry and applies events via `apply_dist_events`, delivering NodeUp/NodeDown to
  subscribers and routing SEND/signal events to the process table.
  NodeUp/NodeDown delivery now flows through this inbox; the former
  `drain_pending_nodeups` path on `DreamNode` is deleted.
- Reduction-budget preemption: `fcalls` is reset to `SLOT_BUDGET` at
  the start of each slot; the result of `Dispatcher::run()` determines
  whether the process exits, raises, or (at v0.3+) yields mid-run.
- Process enqueue / dequeue: `Scheduler::spawn` enqueues a new process;
  `Pool::park` and `Pool::wake` manage blocked processes.
- `ProcessTable` threading: `Scheduler::process_table()` and
  `Scheduler::process_table_mut()` expose the table for B3 BIFs
  (`spawn/1,3`, `send/2,3`, link/monitor BIFs).

### Out of scope

#### Out of domain

- **Network I/O and timer polling.** Per ADR 0002, the scheduler is
  sans-io. Epoll / kqueue / timer-wheel adapters are separate crates
  and attach to the scheduler via a wakeup callback.
- **Distribution-aware process registry.** Remote PID lookup and
  cross-node run queues are `dreamvm-distribution` / `dreamvm-node`
  (v0.3). The scheduler owns local run queues only.
- **ETS / code-server interactions.** ETS table inheritance on process
  death and hot-reload pauses are v0.3+ concerns; the scheduler exposes
  hooks for them but does not implement them.

#### Deferred (with engineering reason)

- **Multi-pool scheduling (ThroughputPolicy, CooperativePolicy,
  OsThreadPolicy).** v0.3+. Engineering reason: monomorphizing a second
  pool before a second consumer exists (per ADR 0009's safe-by-default
  discipline) produces dead generic code with no correctness signal.
  `Pool<ThroughputPolicy>` lands when Phoenix LiveView's WebSocket
  workloads (v0.5 acceptance target) force the design; `Pool<Cooperative
  Policy>` lands when LiveBook's notebook-execution workload demands it.
  The `Pool<P>` generic is infrastructure-ready; the concrete
  instantiations wait for forcing consumers.
- **Multi-scheduler / threaded execution.** v0.3+. Engineering reason:
  multi-threaded scheduler coordination requires `erly-concurrency`
  Wave-2 primitives (`erly-erldist-tokio`, `erly-rpc-tokio`) which are
  not yet landed. The single-threaded v0.2 scheduler has no concurrency
  bugs to fix once Wave-2 lands; the change is additive.
- **Cross-pool migration.** v0.5+. Engineering reason: migration requires
  both the source and target pools to co-exist and be reachable. Until
  v0.3+ pools land, migration is definitionally impossible. The v0.5
  cross-pool BIF (`process_flag(scheduler_pool, latency)`) requires pool
  affinity data on `Process` (a B1 field gap) and a safe migration-at-
  slot-boundary protocol that cannot be designed until real multi-pool
  scheduling is in place.
- **Pool-aware spawn defaults (child inherits parent's pool).** v0.5+.
  Engineering reason: the pool-affinity rule ("child inherits parent's
  pool by default") requires `Process.pool_affinity` to be populated at
  spawn and consulted at `spawn_impl`; this field does not exist on
  `dreamvm-process::Process` at v0.2. The rule can be added atomically
  when the second pool ships without retroactive design debt.
- **Dirty schedulers (dirty CPU + dirty I/O pools).** v0.4+. Engineering
  reason: dirty schedulers exist to run blocking NIFs without starving
  the latency pool; DREAM has no NIF ABI until v0.4. The slot-budget
  model at v0.2 is correct for pure BEAM code.
- **Differential oracle for scheduling fairness.** C3 chunk. Engineering
  reason: scheduling fairness (interleaving of multiple processes across
  reduction boundaries) requires the `ring.beam` or `ping-pong.beam`
  fixture from C1 and the term-notation parser from C2 to express multi-
  process outputs in oracle form. Neither exists at B2 time.
- **Mid-run preemption (true yield from dispatch_loop).** v0.3+. Engineering
  reason: the hook site in `dispatch_loop` is a comment stub at v0.2
  (`// v0.2: replace this stub...`). Wiring it requires the JIT or a
  cooperative yield BIF; both are v0.3+ concerns. The scheduler's
  `Yielded` result variant is present so the API is stable when
  preemption lands.

## Public API

```rust
// --- Types ---

pub enum Priority { Max, High, Normal, Low }
impl Priority {
    pub fn from_process_priority(p: dreamvm_process::ProcessPriority) -> Self;
}

pub struct EntryPoint {
    pub function: AtomIndex,
    pub args: Vec<Term>,
}

pub enum RunResult {
    Drained,
    Yielded(ErlPid),
    Exited(ErlPid, ExitReason, Term),
    Exception(ErlPid, InterpError),
}
// The `Exited` `Term` field carries X[0] at normal exit; it is a
// DREAM-specific additive extension (C BEAM discards top-level return
// values per `beam_emu.c:505-514`). Pure-BEAM code observes no difference.

pub struct Task<P: SchedulingPolicy> {
    // pid, entry_fn: pub(crate); interp, module, priority: pub
    pub interp: ProcessImpl<P>,
    pub module: DreamModule,
    pub priority: Priority,
    // ...
}
impl<P: SchedulingPolicy> Task<P> {
    pub fn new(pid, interp, module, entry_fn, priority) -> Self;
}

pub struct Pool<P: SchedulingPolicy> { ... }
impl<P: SchedulingPolicy> Pool<P> {
    pub fn new() -> Self;
    pub fn enqueue(&mut self, pid: ErlPid, task: Task<P>, priority: Priority);
    pub fn dequeue(&mut self) -> Option<ErlPid>;
    pub fn reenqueue(&mut self, pid: ErlPid);
    pub fn get_task_mut(&mut self, pid: &ErlPid) -> Option<&mut Task<P>>;
    pub fn remove_task(&mut self, pid: &ErlPid);
    pub fn park(&mut self, pid: &ErlPid);
    pub fn wake(&mut self, pid: ErlPid);
    pub fn task_count(&self) -> usize;
    pub fn is_empty(&self) -> bool;
}

pub struct Scheduler { ... }
impl Scheduler {
    pub fn new(atom_table: AtomTable, bif_table: BifTable) -> Self;
    // Priority is derived from opts.priority; no separate priority parameter.
    pub fn spawn(&mut self, module: DreamModule, entry: EntryPoint, opts: SpawnOpts) -> ErlPid;
    pub fn run_one(&mut self) -> RunResult;
    pub fn run(&mut self) -> RunResult;  // drains the full pool; always returns Drained
    pub fn process_table(&self) -> &ProcessTable;
    pub fn process_table_mut(&mut self) -> &mut ProcessTable;
    pub fn atom_table(&self) -> &AtomTable;
    pub fn arc_atom_table(&self) -> Arc<AtomTable>;  // for B3 shared-ownership wiring
    pub fn process_count(&self) -> usize;
}
```

## Composition pattern

`Task<P>` holds the execution-side state for one scheduler slot:

```
Task<P>
├── pid: dreamvm_term::Pid          (fast identity access; v0.3+ resume)
├── interp: dreamvm_interp::ProcessImpl<P>  (execution: registers, call
│                                            stack, ip, fcalls)
├── module: dreamvm_ir::DreamModule  (the bytecode the process runs)
├── entry_fn: AtomIndex              (top-level function atom index)
└── priority: Priority               (run-queue placement)
```

Lifecycle state (heap, mailbox, links, monitors, flags, status) is the
canonical record in `ProcessTable`. `Task<P>` does NOT carry a
`dreamvm_process::Process` copy: the copy-vs-table dual-record problem
was a correctness risk (any mutation of the task copy would diverge from
the table), and the copy was never read within the crate -- only written
at construction with discarded `SpawnOpts::default()`. Removed in B2 fix
pass.

The scheduler picks a runnable `Task` from `Pool::dequeue()`, resets
`task.interp.fcalls`, calls `Dispatcher::<P>::run(&mut task.interp,
&task.module, ...)`, and reads `ProcessTable` to update status based on
the outcome.

`dreamvm-process` is layer 6 and `dreamvm-interp` is layer 7. Neither
can depend on the other without a layer violation. `Task<P>` at layer 7
is the correct composition point; it imports both without creating a
cycle.

## ProcessTable threading for BIFs (B3)

B3's process BIFs (`spawn/1,3`, `send/2,3`, `link/1`, `monitor/2,3`,
etc.) need to reach the `ProcessTable`. The threading path:

1. `Scheduler::process_table()` / `process_table_mut()` expose the
   table as a borrow.
2. At v0.2, B3 threads the table reference through the BIF call site
   (as a parameter to the BIF dispatch mechanism). The exact wiring
   depends on how `dreamvm-interp` exposes a context slot; B3 resolves
   this at B3 time without modifying B2.

Open question: whether `dreamvm-interp` will grow a context field on
`ProcessImpl<P>` or a parameter to `dispatch_loop` for the B3 BIFs.
This is a B3 concern; B2 exposes the table and leaves the threading
to B3.

## Dependencies

- `dreamvm-interp` (layer 7, same-layer allowed). Provides
  `SchedulingPolicy`, `LatencyPolicy`, `ProcessImpl<P>`,
  `Dispatcher<P>`, `AtomTableInterner`, `InterpError`.
- `dreamvm-process` (layer 6). Provides `ProcessTable`, `ProcessStatus`,
  `SpawnOpts`, `ExitReason`, `ProcessPriority`. `Process` is no longer
  directly held in `Task<P>`; `ProcessTable` is the canonical record.
- `dreamvm-atom-table` (layer 5). Provides `AtomTable`, wrapped in
  `Arc<AtomTable>` and shared between `Scheduler` and `ProcessTable`
  so atom indices compare correctly across both subsystems.
- `dreamvm-bif-erlang` (layer 6). Provides `BifTable` for BIF dispatch
  during `Dispatcher::run()`.
- `dreamvm-ir` (layer 6). Provides `DreamModule`, `Instruction`,
  `FunctionIr`, `Label` for module storage and entry-function resolution.
- `dreamvm-term` (layer 4). Provides `Term`, `AtomIndex`, `Pid`.
- `erly-symbols` (erly foundation). Provides `Pid as ErlPid` as the
  canonical process identity key.

Dev-dependencies (test only):
- `dreamvm-loader` -- loads `.beam` fixture bytes (reserved for future
  real-fixture tests).
- `dreamvm-test-fixtures` -- committed `.beam` bytes (reserved for
  future real-fixture tests; C1 chunk wires the `ring.beam` fixture).

## Tests

21 tests across 3 modules. All are constructed-input unit tests
(no `.beam` fixtures at B2; `ring.beam` fixture deferred to C1).

### `queue` (10 tests)

- `empty_queue_dequeues_none` -- dequeue on empty queue returns `None`.
- `single_enqueue_dequeues_same_pid` -- enqueue/dequeue round-trip.
- `fifo_within_same_priority` -- three `Normal` PIDs dequeue in order.
- `high_priority_before_normal` -- `High` dequeues before `Normal` even
  when enqueued after.
- `max_priority_before_high_and_normal` -- full priority ordering.
- `len_tracks_total_count` -- `len()` reflects enqueue/dequeue.
- `is_empty_reflects_state` -- `is_empty()` transitions correctly.
- `low_priority_not_starved_under_sustained_normal_load` -- a Low process
  runs within a bounded number of rounds despite continuous Normal load
  (the 1:8 fairness ratio).
- `normal_runs_before_low_when_both_present` -- a Normal process (count 1)
  runs before a Low process (count 8) queued ahead of it.
- `lone_low_priority_process_runs_immediately` -- an isolated Low process
  runs on the first dequeue (`p == rpq->last` short-circuit).

### `pool` (6 tests)

- `new_pool_is_empty` -- fresh pool has zero tasks.
- `enqueue_and_dequeue_single_task` -- enqueue inserts; dequeue removes
  from run queue but not task map.
- `remove_task_clears_task_map` -- `remove_task` clears the map.
- `reenqueue_puts_task_back_on_run_queue` -- yielded task is re-
  runnable.
- `get_task_mut_returns_task` -- mutable borrow access.
- `empty_dequeue_returns_none` -- dequeue on pool with no runnable
  processes.

### `lib` (12 tests, top-level `Scheduler`)

- `new_scheduler_is_empty` -- `process_count == 0`, empty process table.
- `spawn_enqueues_runnable_task` -- PID is in process table and pool
  after spawn.
- `run_drains_cleanly_exiting_process` -- `run()` on a trivially-
  returning process returns `Drained` and empties both pool and table.
- `multiple_processes_run_in_fifo_order` -- two `Normal` processes exit
  in spawn order (via `run_one()`).
- `high_priority_strictly_preempts_normal_v0_2_limitation` -- `High`
  process exits before `Normal` even when normal was spawned first.
  High strict-priority over Normal matches C BEAM (the test name's
  "limitation" suffix is historical; this ordering is correct).
- `spawn_undefined_function_exits_undef_not_offset_zero` -- spawning a
  missing function exits the process (`undef`) instead of enqueueing a
  task that runs at bytecode offset 0.
- `exit_normal_is_clean_exit_not_exception` -- `exit(normal)` surfaces as
  `RunResult::Exited(Normal)`, not `Exception`.
- `run_entry_returns_ok_when_entry_exits_normal` -- `run_entry` returns
  `Ok` when the entry process calls `exit(normal)`.
- `priority_change_reflected_on_next_reenqueue` -- a priority raised via
  `set_process_priority` takes effect at the process's next re-enqueue.
- `slot_budget_reset_on_each_run` -- trivial process exits cleanly,
  confirming the slot budget reset doesn't prevent normal termination.
- `run_on_empty_scheduler_returns_drained` -- `run_one()` on empty
  scheduler returns `Drained`.
- `park_blocks_process_wake_unblocks_it` -- park removes PID from run
  queue; wake re-enqueues at stored priority.

Real `.beam` fixture integration deferred to C1 (`ring.beam` multi-
process correctness fixture with C BEAM differential).

## Open questions

1. **ProcessImpl<P> context slot for B3 BIFs.** B3 needs to pass the
   `ProcessTable` into BIF call sites so process BIFs (`spawn/3`,
   `send/2,3`, etc.) can mutate the table. The threading mechanism --
   whether a parameter to `dispatch_loop`, a field on `ProcessImpl<P>`,
   or an out-of-band context passed through the `BifTable::dispatch`
   call -- is a B3 design decision. B2 does not expose the mechanism;
   it exposes the table via `Scheduler::process_table_mut()` and leaves
   the wiring to B3. For shared `AtomTable` access, B3 can call
   `Scheduler::arc_atom_table()` to obtain an `Arc<AtomTable>` clone.

2. **GC trigger -- RESOLVED at v0.3 D2.** `Scheduler::run_one`
   calls `process.heap.gc_minor(roots, None)` at every slot boundary
   (after the wakeup drain, before the spawn-intent drain). The
   `gc_minor` impl auto-escalates to `gc_major` per the same logic
   as `~/github/erlang/otp/erts/emulator/beam/erl_gc.c:800` --
   `if (GEN_GCS(p) < MAX_GEN_GCS(p) && !(FLAGS(p) & F_NEED_FULLSWEEP))`.
   The `ResourceDropHook` parameter slot is in place (`Option<&dyn
   ResourceDropHook>` on `gc_minor`'s signature) and passed as `None`
   pending the `Term::Resource` variant addition at A6+. The
   GC-stress differential oracle ships at `crates/dreamvm-sched/
   tests/oracle_gc.rs` with 4 entries from `gc_stress.beam`.

3. **Task::process copy -- RESOLVED.** The `Task<P>` struct no longer
   carries a `dreamvm_process::Process` field. Lifecycle state is the
   canonical record in `ProcessTable`. The field was removed in the B2
   fix pass because it was (a) never read in the crate, only written at
   construction with discarded `SpawnOpts::default()`; (b) a dual-record
   correctness risk if any code ever mutated the copy without updating
   the table. No sync concern remains.

## BEAM-compat deviations

- **Node-down teardown sweep (task #54).** When an application master exit takes
  the node down, `apply_app_master_exit_policy` drives a controller teardown
  pass before the verdict is surfaced: `deliver_node_teardown` `exit(Master,
  shutdown)`s every remaining running master (newest-started first), and
  `run`/`run_entry` keep draining the pool so each app tree tears down (orderly
  `terminate/1`) before `NodeTerminated` is reported. Mirrors OTP
  `application_controller:terminate/2` (`application_controller.erl:1263`).
  `run`/`run_entry` no longer return on the *first* `NodeTerminated`; they record
  the first reason, drain, then surface it. See `docs/crates/dreamvm-application.md`
  (the "Teardown" section) for the full path and the minor residual divergence
  (shutdown-func / shutdown-timeout hooks not modelled).

- **Normal/Low fairness ratio (fixed).** `PriorityQueue` now merges Low
  into the Normal queue with a per-entry `schedule_count` and follows C
  BEAM's `check_requeue_process` 1:8 rotation (`erl_process.c:3953-3971`,
  `:4039-4054`): a low-priority process gets `schedule_count =
  RESCHEDULE_LOW` (8), a normal-priority process gets 1, and the front of
  the queue rotates to the back until its count reaches 0 (or it is the
  sole entry). Max and High remain strict-priority in both DREAM and C
  BEAM (`pick_next_process` dequeues `MAX_BIT`/`HIGH_BIT` without the
  fairness check, `erl_process.c:9993-10019`); the earlier note here
  claimed sustained High-priority load starves Normal, which was wrong --
  the only fairness ratio is between Normal and Low, and that is the one
  now implemented.

- **GC trigger fires every slot regardless of heap pressure** (D2
  v0.3 interim shape). C BEAM triggers GC from allocation-pressure
  sites (`test_heap`, list cons, map alloc, etc. via
  `HeapWordsLeft(p) < sz` checks at the call-sites named in
  `~/github/erlang/otp/erts/emulator/beam/beam_common.c` around
  lines 1325, 1386, 1654; the entry point is `erts_garbage_collect`
  at `erl_gc.c:953`), plus `erlang:garbage_collect/0,1` and
  hibernate. D2 ships an interim slot-boundary trigger so the GC
  path is actually exercised; the need-driven trigger lands when
  `dreamvm-gc.md` Open Q #4 (`gc_with_need(roots, hook, need: usize)`
  API) resolves and dispatch threads through allocation sites.
  Observable: more GC work than BEAM on a comparable workload, plus
  `process_info(P, garbage_collection)` minor-GC counters that will
  not match BEAM until the migration. v0.3 single-process oracles
  (factorial, ring, gc_stress) return integer values that are
  unaffected.

- **Root set passes the full `x_regs` array** (D2 v0.3 interim
  shape). The trigger collects all 1024 X-register slots into the
  GC root set, plus the full Y-stack. C BEAM passes only the
  `live`-tagged subset (the `live` operand from the next bytecode
  op; `objv = reg, nobj = live` at the call sites cited above).
  Observable: more clones + more old-gen survival pressure than
  BEAM. v0.3 oracles return integer values that are unaffected;
  the root set narrows to the live-tagged subset when
  `dreamvm-interp` threads the `live` operand through (a v0.3+
  interp grow item; see TODO at `crates/dreamvm-sched/src/lib.rs`
  in the GC trigger block).

- **Idle-process timer wakeup (park/unpark) -- RESOLVED at A4.** `run()` /
  `run_entry()` no longer return `Drained` the moment the run queue empties:
  when a timer is still pending they call `park_until_next_timer`, which
  sleeps the (single, v0.4) scheduler thread until `next_timer_deadline()`
  and then loops so the next `run_one` expires the timer and wakes whatever
  it fired. A `receive ... after T` now arms a real
  `dreamvm_timer::DeliveryKind::ReceiveTimeout` timer (via the new
  `InterpError::WaitingForTimeout` park path): `wait_timeout` returns it for a
  finite positive `T`, the scheduler arms it at `now_ms() + T` and parks; on
  expiry `expire_timers` flips the process `Waiting -> Runnable` and records
  the post-receive resume IP (`receive_timed_out`) so the scheduler resumes at
  the `timeout` opcode and runs the `after` clause. A message arriving first
  wakes the process at the `LoopRec` (the existing message-wakeup path) and
  `RemoveMessage` cancels the timer on a successful match -- no double-wake.
  `infinity` parks with no timer (as before); `after 0` runs the after-clause
  immediately without parking; a negative/non-integer `T` raises
  `error:timeout_value` (`EXC_TIMEOUT_VALUE`). OTP: `wait.src`/`wait.int` +
  `wait.execute` (`emu/msg_instrs.tab`), the proc timer set by
  `erts_set_proc_timer_*`, and a run-queue-empty scheduler blocking in
  `erts_sys_schedule` bounded by the timer wheel (`erl_process.c`,
  `time.c`/`erl_time_sup.c`). The `dreamvm-port` idle-poll gap shares the same
  root and remains open; this loop parks on the timer deadline only. A real
  wall-clock `thread::sleep` is acceptable at v0.4 (single scheduler, nothing
  else runnable while idle); multi-scheduler idle coordination is a v0.6
  deferral. See `docs/crates/dreamvm-timer.md`.

- **Owner-EOL socket/listener sweep (task #63).** `close_owned_ports` (the
  scheduler's process-exit cleanup helper in `crates/dreamvm-sched/src/lib.rs`)
  now calls both `dreamvm_bif_inet::close_owned_sockets_for_owner` and
  `dreamvm_bif_ssl::close_owned_sockets_for_owner` under the same
  `tokio::runtime::Handle::try_current()` guard that already protects the
  `PortTable::close_ports_for_owner` call. All three sweeps run inside the same
  guard, so the tokio `Handle` is obtained exactly once per exit. The inet sweep
  covers `SOCKET_TABLE` + `LISTENER_TABLE` (TCP); the ssl sweep covers
  `TLS_SOCKET_TABLE` + `TLS_LISTENER_TABLE`. Both are called on the same
  `dreamvm_term::Pid` wrapper of the dying process's `ErlPid`.

  These calls are what make the sched crate depend on `dreamvm-bif-inet`
  (layer 6) and `dreamvm-bif-ssl` (layer 7, same-layer DAG, no cycle):
  both were added to `crates/dreamvm-sched/Cargo.toml` as direct path deps
  at task #63. A `PortTable::close_ports_for_owner` call existed from
  post-mortem #4; the socket sweeps are the same pattern extended to inet
  and ssl resources.

- **Async socket + port message delivery (A7).** `Scheduler::run_one` now calls
  `deliver_async_io_messages()` at the top of each slot (after the signal-wakeup
  drain, before `pool.dequeue`, so a freshly-woken owner is on the run queue
  before the Drained check). It drains two reader-task -> mpsc -> mailbox pumps:
  - **Sockets**: `dreamvm_resources::socket_delivery::drain()` applies the
    active-mode state machine and returns deliveries; each becomes
    `{tcp|ssl, S, Data}` / `{tcp|ssl_closed, S}` / `{tcp|ssl_error, S, R}`
    (+ `{tcp|ssl_passive, S}` for active:N), via `socket_delivery::message_term`
    / `passive_term`. The reader tasks live in `dreamvm-bif-inet` (L6) and
    `dreamvm-bif-ssl` (L7); the registry is in `dreamvm-resources` (L5), the
    layer-correct shared home (sched depends on it downward, no inverted edge).
  - **Ports**: `PortTable::drain_port_messages` -- which existed since v0.3 but
    was **never called** in `run_one`, so port stdout never reached a mailbox
    (the long-standing `dreamvm-port` idle-poll / delivery gap noted above) --
    is now wired here. Each `PortMessage` becomes `{Port, {data, B}}` /
    `{Port, eof}` / `{Port, {exit_status, N}}` / `{Port, closed}`.

  Delivery uses `ProcessTable::send` (append-only; no status change) plus an
  explicit Waiting -> Runnable wake of a parked owner (the A4 park/unpark
  contract; a delivered message must unpark a parked owner). A message to an
  exited owner is dropped (OTP semantics). The port-owner pid is resolved from
  the recorded numeric id by scanning `iter_pids` (no by-id index at v0.4).
  Covered by `dreamvm-sched/tests/async_io_delivery.rs`.

- **Blocking-I/O BIF trap/resume (K1).** `run_one` gains an
  `InterpError::Trapped { resume_ip }` arm: a process that called a blocking
  I/O BIF (`gen_tcp:accept/recv/send`, `ssl:*`) is parked in the **distinct
  `ProcessStatus::TrapWaiting` state** (NOT `Waiting`) with its IP set to
  `resume_ip` -- it does NOT `block_on` and wedge the scheduler thread.
  `TrapWaiting` is load-bearing: trap-park and receive-park have OPPOSITE wakeup
  semantics. A receive-parked process must wake on any message; a trap-parked
  process must NOT (its IP is past the call, X[0] is a placeholder, so a
  message/signal/DOWN arriving mid-trap would resume it with the placeholder
  `trap` atom instead of the real `{ok, _}` -- a silent corruption squarely on
  the G1b path). Every Waiting -> Runnable wake (the message/signal-wakeup
  drains, `drain_table_signal_wakeups`, `deliver_to_mailbox`, and the
  `dreamvm-process` link/monitor/exit paths) gates on `== Waiting`, so
  `TrapWaiting` is skipped structurally -- the message is still DELIVERED to the
  mailbox, only the premature wake is suppressed. The SOLE exit is
  `resume_completed_traps()`, run at the top of each slot (beside
  `deliver_async_io_messages`): it first **reaps** traps whose owner is no
  longer `TrapWaiting` (`async_bif::retain`) -- a process that exited via any
  path (signal kill, table exit, node sweep) whose driver task may never
  complete, so no phantom pending trap lingers (which would keep the node loop
  active-yielding) -- then drains `async_bif::drain()` and, for every trap whose
  driver task finished AND owner is still `TrapWaiting`, writes the result into
  `X[0]` and transitions it Runnable (the A4 contract). `set_current_pid` /
  `clear_current_pid` bracket the per-slot dispatch so a trapping BIF body can
  recover its own pid to arm its trap. An abnormal kill still terminates a
  trap-parked process (the kill path sets `Exiting`; the dispatch's reduction-
  boundary signal drain fires the kill at resume before the placeholder matters)
  and `close_owned_ports` cancels its trap; the `retain` reap is the robust
  backstop for any exit path. `has_pending_traps()` lets the node drive loop
  tell an idle node from one awaiting async I/O. Full convention:
  `docs/design/03-concurrency-run-loop.md`. The `NodeTerminated` early returns +
  `apply_app_master_exit_policy` calls (B1b) are preserved in every exit
  sub-branch. Covered by `dreamvm-sched/tests/async_bif_trap.rs` (real localhost
  sockets: accept/recv/send/connect trap + resume; an unrelated message and a
  monitor DOWN do NOT wake a trap-parked recv -- it stays parked + resumes with
  the real `{ok, Data}`, message buffered; `{error, closed}` resume; exit-while-
  parked cancels the trap; 100 parked acceptors do not wedge).

- **Reduction accounting (K3).** Per-instruction cost (uniform 1 under
  `LatencyPolicy`) was already charged; K1 adds **per-BIF** charging at the
  interp dispatch sites (the BIF's declared `cost`, policy-scaled via the same
  `COST_MULTIPLIER` formula the `#[bif]` macro uses) and **ETS-scan** charging
  proportional to table size for the `select`/`match` family (B5; the scan does
  O(n) work ignoring `Limit`). See the design doc for the model and the JIT
  `fcalls`-decrement deferral.

- **Signal wakeup path** (E2, v0.3). `Scheduler::run_one` now drains
  `proc_ctx.signal_wakeups` after the message-wakeup drain. Any Waiting
  process that received a signal (pushed via `Process::push_signal` by
  an F1 BIF during a slot) is transitioned Waiting -> Runnable and
  re-enqueued. OTP: `erts_proc_notify_new_sig` in `erl_proc_sig_queue.c`
  transitions receiving processes on signal enqueue; DREAM mirrors this
  at slot boundary. The `atom_table: &AtomTable` field added to
  `ProcessBifCtx` enables the signal drain loop in `dispatch_loop` to
  construct EXIT/DOWN message terms without a separate parameter.

- **`fcalls` reset every slot instead of carried forward** (deferred to
  the reduction-accounting sub-project). `Scheduler::run_one` resets
  `task.interp.fcalls = SLOT_BUDGET` at the top of every slot. C BEAM
  sets `c_p->fcalls = CONTEXT_REDS` once at process init
  (`beam_common.c:196-198`) and carries the remaining count forward on
  scheduler re-entry; it does not refill the budget each slot. Engineering
  reason: this is one half of the same reduction-accounting mechanism as
  GC reduction charging (`dreamvm-gc` reduction-cost defer). With the
  current run-to-yield slot model the difference is only observable once
  GC and BIF work actually debit `fcalls` mid-slot and the budget is
  carried across a preemption; charging cost while still refilling the
  budget each slot would diverge from C BEAM in a different way than
  today. Both land together so the reduction-count oracle validates the
  whole path at once. OTP ref: `erl_vm.h:53` (`CONTEXT_REDS 4000`),
  `beam_common.c:196-198`.

- **No differential oracle for signal propagation** (deferred to the
  oracle chunk). `signal_drain.rs` now asserts on the exit-reason term
  (not just `Exception(pid, _)`), so the F-0004 "hardcoded killed" class
  of bug is caught at the unit level. A full ADR-0008 differential oracle
  -- `exit(Pid, die)` / `exit(Pid, kill)` / `exit(Pid, normal)` against
  `erl -noshell`, checking the reason reaching monitors -- needs a new
  `cargo xtask gen-signal-oracle` subcommand plus a committed
  `signal_oracle.toml` and `.beam` fixture. That is oracle-chunk scope
  (the same chunk that adds reduction-count coverage), not a cheap
  add-on to this fix pass. OTP ref: `erl_proc_sig_queue.c:4768-4779`,
  `erl_process.c:14265`.

## Definition of done

- `Pool<LatencyPolicy>` and `Scheduler` types defined and building.
- Run queue: enqueue, dequeue, reenqueue, park, wake.
- Reduction-budget reset: `fcalls` set to `SLOT_BUDGET` at slot start.
- Status updated in `ProcessTable` after each slot; GC trigger wired at
  v0.3 D2 (per Open Q #2 above: slot-boundary call to
  `proc.heap.gc_minor(&roots, None)` with auto-escalation to major).
- `AtomTable` shared via `Arc<AtomTable>` between `Scheduler` and
  `ProcessTable` -- no disjoint-table bug.
- `Task<P>` holds execution-side state only; lifecycle state is the
  canonical record in `ProcessTable`.
- Signal wakeup drain: `signal_wakeups` from `ProcessBifCtx` processed
  after message-wakeup drain; Waiting processes woken by signal. (E2)
- `Scheduler::run()` drains the full pool (returns `Drained`).
- `Scheduler::spawn` derives priority from `opts.priority`.
- Framework invariant violations in `run_one` (task missing from map
  after dequeue) panic immediately per resilience.md.
- 28 constructed-input unit tests passing.
- Gates: `cargo fmt -p dreamvm-sched -p dreamvm-process`,
  `cargo build -p dreamvm-sched`,
  `cargo clippy -p dreamvm-sched --all-targets -- -D warnings`,
  `cargo test -p dreamvm-sched`, `cargo test -p dreamvm-process`,
  `cargo xtask check-layers` -- all green.
- [x] ADR 0005 7-item release-readiness checklist (Z3 walk: clean).

## Performance budget

- Scheduler overhead per reduction slot: under 500ns (run queue
  dequeue + dispatcher drive + re-enqueue). Baseline measurements land
  in C4 criterion harness.
- Spawn throughput: criterion harness (C4 chunk); target from the
  `ring.beam` C1 acceptance workload.
- GC trigger latency: see `dreamvm-gc` performance budget.

## Runtime stance

Sans-io. The scheduler loop is synchronous; it drives the interpreter
without async. No `tokio` in this crate. Per ADR 0002, async adapters
(timer, epoll) attach via the wakeup hook interface (`Pool::wake`).
