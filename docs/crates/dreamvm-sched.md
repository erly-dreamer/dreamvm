# dreamvm-sched

Status: ready
Milestone: v0.2 (grew at v0.3 D2 GC trigger wireup, E2 signal wakeup path); v0.4 (A4-fixup BifCtx, A5 wiring, G2-main port-EOL, G1f link wakeups); v0.5 A4 (idle-process timer wakeup: park/unpark + receive-after timer); v0.5 K1 (blocking-I/O BIF trap/resume arm in run_one + per-BIF + ETS-scan reduction charging); v0.5 Phase 2 (`boot_executor::BootExecutor` -- live OTP-path `.boot`-script executor, unconditional since ADR 0012); ADR 0012 (the interpreted OTP application controller is the only production controller; scheduler-side application state remains for lifecycle bookkeeping and host validation); post-v0.5 #5 (DistInbox: dist-event queue threaded from DreamNode through Scheduler; `drain_dist_inbox` at slot entry; `dist_inbox_sender` accessor); v0.6 Chain S Phase 1 (per-VM isolation: `PersistentTermTable` on `Scheduler`, threaded via `ProcessBifCtx`; `SchedulerInfo` config for `system_info`); ADR 0015 C2 (`HostOp` drain: `host_op_tx`/`host_op_rx` on `SchedulerIo`, `host_op_sender` accessor, `drain_host_ops` at slot entry applying each `HostOp` under `&mut ProcessTable` -- the scheduler-side half of the in-process erly-host `NodeSubstrate` seam); ADR 0014 R1 (`routing::home_scheduler` + re-exported `CrossSchedSignal`/`Channel`; `bif_send` consults `ProcessTable::home_is_local`); ADR 0014 R2 (per-scheduler cross-scheduler inbox: `sched_inbox_tx`/`sched_inbox_rx`/`sched_inbox_notify` on `SchedulerIo`, `cross_sched_inbox_sender`/`cross_sched_inbox_notify` accessors, `drain_scheduler_inbox` at slot entry applying each `CrossSchedSignal` under `&mut ProcessTable`; `ProcessTable::install_cross_sched_outbox` + `try_route_cross_sched` route the `bif_send` non-self arm onto a sibling's inbox -- N=1 byte-identical since no outbox is installed); ADR 0014 R3 (work-stealing
deque backing: `PriorityQueue`'s per-level store swapped from `VecDeque` to
`crossbeam_deque::Worker` (`new_fifo`, owner-byte-identical), per-level
`Stealer` handles exposed via `PriorityQueue::stealers` / `Pool::stealers`,
dormant until R6); ADR 0014 R6 (the N>1 cardinality flip: `SchedulerSet` +
`Scheduler::new_sibling` spawn N scheduler threads over one `Arc<Environment>`;
cross-scheduler outbox install + home resolver + `system_info` / `smp_support`
OTP-truth flip; the daemon spawns `+S` threads, default 1 -- multi-scheduler
runtime COMPLETE)
Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## Compile-time capabilities

The default `beam` feature builds the complete scheduler. The additive
`native-processes` feature can be selected alone to build `ProcessKernel`, the
local native-process driver used by Rust-only embedding. That normal dependency
graph omits the VM, interpreter, IR, loader, code server, ETS, distribution,
ports, and BIF implementation crates.

The feature boundary is live, but the common-owner refactor is not finished:
the BEAM `Scheduler` still carries parallel process-table and native-host drive
state rather than delegating it to `ProcessKernel`. Completing that extraction
is tracked in `docs/design/native-process-capability-boundary.md` and the
backlog.

## Shared init boot gate

`Environment` owns one `Arc<InitStartedGate>` per VM. Every scheduler slot
clones it into `ProcessBifCtx`, and `Scheduler::init_started_gate` exposes the
same typed handle to boot drivers. Sibling schedulers therefore share boot
status without allowing independent VMs with overlapping pid spaces to share
subscribers.

## Shared code-load epoch

`Environment` owns one `Arc<CodeLoadEpoch>` per VM. Sibling schedulers clone the
same handle into `ProcessBifCtx`; independent and recreated environments start
with distinct epochs at zero. `register_module` and `unregister_module` advance
the epoch after swapping the authoritative dispatch snapshot. In-slot loading
uses the same handle, so interpreter caches and generated JIT guards observe one
VM-local invalidation stream.

## R6 parallel scaling -- v0.7 headline (co-equal with the JIT)

> **v0.7 LANDED (2026-07-01) -- COMPUTE-parallel half done; SERVING half remains.**
> `steal_enabled` is now DEFAULT ON (merged to `main`). Steal-on-idle migration
> scales compute-bound parallel workloads: a 16-worker CPU-bound bench went from a
> FLAT +S curve (steal off: +S1 == +S2 == 12.3s) to 2.3x at +S4 (steal on). The two
> defects that had forced steal OFF were NOT the migration-FIFO reorder the ADR 0022
> analysis assumed -- they were two migration-COMPLETENESS bugs (a `receive...after`
> timer stranded on the origin scheduler's wheel across migration; a message dropped
> to a migrated-away pid whose static pure-home still pointed here), both fixed +
> regression-tested. Validated green with steal ON: mnesia 48/48 at S=2 AND S=4,
> workspace 632/0, real multi-node serving/LiveView acceptance. See ADR 0022's
> ROOT-CAUSE CORRECTION + `experiments/scheduler-decoupled-delivery.md`.
>
> SERVING now CORE-SCALES -- steal-ON FLIPPED (2026-07-05). The socket-pin relax made
> handlers migratable, which unmasked a chain of cross-scheduler-under-migration bugs
> (a stolen handler's socket I/O + gen_call reply misroute; an ETS tid_term UAF -- both
> fixed 2026-07-03); the LAST one, found via 15 hops of reproduce-and-instrument, was a
> spurious `noproc` DOWN for a LIVE migrated `{alias,demonitor}` monitor target -- monitor
> routing trusted the pure `id%N` resolver over the inbox directory (the same directory
> fix that landed for alias REPLY routing, never applied to the monitor SIGNAL). Fixed by
> `ProcessTable::route_delivery_via_directory` (2026-07-05). `serving_steal_enabled()`
> now defaults ON (`DREAM_SERVING_STEAL=off` escape hatch); the saturation gate is a
> permanent regression guard (5/5). Measured scale-out: 1584 -> 7562 rt/s at +S4 (4.77x
> off the +S1 floor), 0 errors +S{1,4,8}; validated full-workspace 727/0 + acceptance
> 23/0. The remaining serving PERF gap is the per-thread dispatch cliff (channel
> `handle_in` interpreter vs BeamAsm, 14-24x) = the DEFAULT-ON JIT (ADR 0024) +
> `dreamvm-jit-cranelift.md`, NOT a scaling gap. Also open: steal cadence/cooldown tuning
> at high +S. Full narrative: `experiments/serving-multisched-stall.md`.

DREAM currently does NOT scale with cores on the serving workload: BEAM
spawn is local (child runs on the spawning scheduler) and inbound
connections all accept on one scheduler, so per-connection work piles
there while siblings idle. Matched-scheduler measurement: `+S1`-vs-`+S1`
saturation ~26x C BEAM, `+S32`-vs-`+S32` WIDENS to ~56x (DREAM flat while
C BEAM scales). Multi-sched WS serving is correct (0 errors at +S1/4/32
after the IO-registry/cross-sched-signal/teardown fixes), but the
placement is static.

**Honest framing: R6 is scaling-hygiene, NOT a Gate-2 closer.** Even
perfect parallelism only recovers DREAM toward the ~26x *per-thread*
dispatch floor (parallelism does not close a per-thread gap; C BEAM
itself only scales ~2.2x on the pipeline-saturation shape). It matters so
a loaded node does not get *worse* with cores, and it is required before
any "app workloads pass under parallel load" claim is honest.

**The R6 increments (the path):**
1. Spawn-time placement (round-robin / least-loaded at first enqueue) --
   the mechanism is landed (`spawn_placement_enabled`, default-OFF) but
   HELD OFF for serving: ThousandIsland hands the accepted **socket** to
   the freshly-spawned handler, so re-homing severs the socket (its
   reactor registration is bound to the acceptor's scheduler). Proven to
   re-break serving when enabled.
2. **Socket-resource migration** (the real blocker) -- make the socket
   future re-pollable from any scheduler (a scheduler-agnostic reactor)
   so a process owning in-flight async I/O can move cores without losing
   it. This unblocks both spawn-placement and mid-flight steal for
   serving. Deep R6 work.
3. Mid-flight `TrapWaiting` migration (same primitive as 2) + re-enabling
   steal in the daemon.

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
is STILL ABSENT. Tier 1 JIT (v0.4) does not generate yield-safe suspension
points; the hook site exists in `dispatch_loop` but is not wired. This is
a v0.6-IN item: a JIT'd function with a backward branch can spin without
yielding, which is a scheduler-fairness and, for the JIT, a correctness
concern (see `dreamvm-jit-cranelift.md` JIT reduction accounting).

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
- `routing` (multi-scheduler R1): the pid-home routing surface. The
  `home_scheduler(&Pid) -> SchedulerId` function resolves a pid to its
  owning scheduler (returns `SchedulerId::FIRST` at N=1; the home-from-pid
  encoding + migration override are reserved for R6). The
  `CrossSchedSignal` enum (the transport envelope for a send/signal to a
  process owned by another scheduler) + the `Channel<T>` MPSC transport are
  re-exported from `dreamvm-resources` (their sans-io layer-5 home, the same
  as `DistEvent`/`DistInbox`); they live there rather than in this crate
  because `dreamvm-sched` transitively depends on `tokio::net`
  (`#![cfg(not(loom))]`) and so cannot compile under `--cfg loom`, while the
  cross-scheduler-inbox loom harness must. `bif_send` consults the routing
  rule via `ProcessTable::home_is_local` (the layer-6 face of
  `home_scheduler`): a self-owned target falls through to the existing
  `deliver_send` fast path; a sibling-owned target takes the cross-scheduler
  arm (R2, below). N=1 behaviour is byte-identical. See ADR 0014 /
  `docs/design/multi-scheduler-runtime.md` (R1/R2).
- Cross-scheduler inbox (multi-scheduler R2): the per-scheduler MPSC inbox
  that carries `CrossSchedSignal` values to the scheduler that owns the
  target pid, drained at slot boundaries. `SchedulerIo` holds
  `sched_inbox_tx`/`sched_inbox_rx` (a `Channel<CrossSchedSignal>` pair) +
  `sched_inbox_notify`; `Scheduler::cross_sched_inbox_sender()` /
  `cross_sched_inbox_notify()` expose the producer half + wake signal (a
  sibling clones the sender, pushes a signal, and signals the notify --
  mirroring `dist_inbox_sender`/`dist_inbox_notify`). `drain_scheduler_inbox`
  runs in the `run_one` prologue ordered alongside `drain_dist_inbox` /
  `drain_host_ops` and before `pool.dequeue`; `apply_cross_sched_signal`
  maps each variant onto the same `ProcessTable` primitive its in-scheduler
  `Signal` / cross-node `DistEvent` analogue uses (`Send` -> `send` + wakeup;
  `Link`/`Unlink`/`Monitor`/`Demonitor`/`MonitorDown`/`Exit`/`GroupLeader`
  -> the matching `Signal::*` push + wakeup, with the raw-`Term` `Exit`
  reason converted to `ExitReason` at the drain site via
  `term_to_exit_reason_sched`). Observability O4a (ADR 0016) added the
  `IntrospectRequest` arm -- the one *park-not-apply* arm: it does not answer
  the request (the snapshot value lives in the target's layer-7 `ProcessImpl`)
  but parks a `PendingIntrospect` onto the target's `pending_introspect` field
  + wakes it, for the interpreter to self-serve at the target's next slot. This
  arm lies dormant at N=1 (the interp elides the inbox hop and parks directly
  onto the local target); it carries the request cross-scheduler at R6. The
  routing fast path lives on
  `ProcessTable`: `install_cross_sched_outbox` wires the sibling-sender
  vector + the pid-home resolver, and `try_route_cross_sched` enqueues onto
  the owning sibling's inbox (returning `true` when it routed, so the caller
  does not also deliver locally). At N=1 the VM installs no outbox, so the
  inbox is always empty and `drain_scheduler_inbox` is a no-op --
  byte-identical. The non-self routing arm is exercised by a constructed
  two-table unit test (`dreamvm-process`). R6 installs the outbox across N
  threads + wires stealing. See ADR 0014 /
  `docs/design/multi-scheduler-runtime.md` (R2).
- Wake-eligibility is single-sourced (NIF-1). Every scheduler wake path
  (`wake_for_signal`, `drain_table_signal_wakeups`, the message/signal-wakeups
  loops, `deliver_to_mailbox`, the system_monitor/GC monitor-proc wakes, the
  app-master shutdown wake, the boot `stuck_waiters` recovery) routes its
  `Waiting -> Runnable` flip through `Process::wake_eligible()` instead of a
  hand-rolled `status == Waiting`. The predicate is `Waiting || (TrapWaiting &&
  trap_wants_mailbox)`. A `NativeOutcome::AwaitMailbox` park sets the bit, so
  message, DOWN, and deadline arrivals wake it; ordinary I/O traps leave the bit
  clear and resume only through trap completion.
- Slot-boundary wakeup discipline (the wakeup-loss-wedge fix, backlog §7).
  `run_one` drains `ProcessTable::pending_wakeups` TWICE in its prologue: once
  after `expire_timers` (for timer wakeups, which also carry a resume-IP the
  drain consumes), and a SECOND time after every inbound-event drain
  (`drain_dist_inbox` / `drain_host_ops` / `drain_substrate_queries` /
  `drain_scheduler_inbox`) and before `pool.dequeue`. Those inbound drains are
  Category-B producers -- they `deliver_external` / `push_signal` + push the
  target onto `pending_wakeups` but do NOT call `pool.wake` (the enqueue is the
  scheduler's job). Without the second drain a process woken by an inbound dist
  event (e.g. `global_name_server` on a nodeup / RegSend at each peer connect)
  sat `Runnable` but un-enqueued until the NEXT slot's first drain; if it was
  the only runnable process, `pool.dequeue` returned `Drained` and the daemon
  parked, stranding it on `pending_wakeups` until the idle safety-net timeout --
  the silent wakeup loss a release build cannot detect (the debug-only
  `check_wedge_invariant` sentinel only papered over it). The sentinel stays
  debug-only as defense-in-depth; the real fix is not losing the wakeup. At N=1
  with no inbound traffic the second drain is a `take` of an empty Vec --
  byte-identical.
- Receive-after timer idle-wake (`schedule_receive_timer_wake`, the OTP `global`
  locker latency fix, backlog §7). The daemon's idle run-loop parks on a flat
  multi-second backstop that does NOT consult `next_timer_deadline`; the idle
  select also wakes on `dist_inbox_notify`. When `run_one` parks a process on a
  finite `receive ... after T` (the `WaitingForTimeout` arm), the scheduler now
  spawns a tokio task that fires `dist_inbox_notify` at the deadline, so the
  daemon re-enters `run_one` (and `expire_timers`) on time instead of waiting
  the backstop. Without it, a parked `receive ... after T` that is the only
  runnable-blocker was not re-driven until the backstop fired -- OTP `global`'s
  locker runs `select_node` off a ~200ms `after` timeout, so the whole nodeup
  resolver/locker exchange crawled at backstop cadence (~5s/step; ~5ms/step
  after). No-op without an active tokio runtime (bare-unit schedulers have no
  idle select). `Notify` coalesces, so overlapping wakes are harmless; a
  spurious wake costs one idle `run_one` trip that finds nothing due and re-parks.
- Slot-boundary GC roots the table-global outbound-dist queues (the dist-churn
  SIGSEGV fix, backlog §7). The rootset folds in
  `ProcessTable::pending_dist_term_roots_mut()` (the `msg` / `reason` / `args`
  terms parked on `pending_dist_sends` / `pending_dist_exits` /
  `pending_dist_link_exits` / `pending_dist_spawn_requests`) alongside
  `pending_apply_fun` / `pending_pdict_writes`. A `RemotePid ! Msg` (etc.)
  builds its payload in the sending process's slot -- arena-resident under the
  flip -- and parks it for the daemon loop, which ETF-encodes it AFTER the
  slot's boundary GC. Without rooting, the GC reclaimed the payload's arena
  cells and the daemon encoded freed memory (an ASan-confirmed
  heap-use-after-free: `Slab::drop` frees, the daemon reads). `ProcessTable`
  ALSO detaches the payload off-heap at the park site (`detach_remote_msg`, +
  the link-exit reason at `exit_process`), so the term survives the producing
  process's EXIT (which drops its heap, including the old gen the GC promoted
  into). Both mechanisms compose; rooting alone is insufficient because exit
  drops the heap regardless of rooting. Cheap when no dist traffic is parked
  (empty iterators), and the off-heap detach mirrors the local-send escape
  (`Process::push_with_token` copies into the receiver's arena) and the
  message / ETS / exception escape boundaries (C4 design section 3).
- Work-stealing run-queue backing (multi-scheduler R3): `PriorityQueue`'s
  per-priority-level backing swaps from `VecDeque` to
  `crossbeam_deque::Worker` (a Chase-Lev work-stealing deque). Each lane is a
  `Worker::new_fifo`, which gives the **owner** exactly the prior `VecDeque`
  semantics: `Worker::push` appends to the back (= `push_back`) and the owner's
  `Worker::pop` takes from the front (= `pop_front`); the Normal/Low fairness
  rotation is `pop` + `push` (front entry to the back), identical to the prior
  `pop_front` + `push_back`. So owner-side dequeue order is byte-identical at
  N=1 -- the 16 existing `queue` unit tests pass unchanged, plus an explicit
  FIFO-rotation order-equivalence test pins the `new_fifo` (not `new_lifo`)
  choice. The two owner-side operations a Chase-Lev `Worker` cannot express
  natively -- front-insertion (`enqueue_front`, used by the spawn-intent drain)
  and predicate-removal (`remove_by_pid`, used at process exit) -- drain the
  lane into a scratch `Vec` on the owner's end, rewrite it, and re-push in
  order (both are off the hot scheduling path; the rebuild preserves exact
  order and runs entirely under the owner's `&mut self`, so the steal end never
  sees a partial state). Per-level `Stealer` handles (`StealHandles { max, high,
  normal }`, each `Send + Sync + Clone`) are held by the `PriorityQueue` and
  cloned out via `PriorityQueue::stealers()` / `Pool::stealers()`. **They are
  dormant at N=1** -- created and held but never consulted; R6 hands them to
  sibling schedulers for steal-on-idle (the R6 policy prefers stealing the
  victim's lower-priority work first, expressible because the lanes are
  per-priority `Stealer`s). `crossbeam-deque` is a new direct dependency of
  this crate, promoted from a transitive one; it is a leaf external crate (no
  layer edge -- `cargo xtask check-layers` green) and the audited upstream owns
  the `unsafe` + its concurrency-test evidence, satisfying ADR 0009 (no
  `unsafe` lands in DREAM). The `Worker`/`Stealer` integration (no-loss /
  no-duplication across concurrent owner-pop vs sibling-steal) is exercised by
  a real-thread test in the `queue` module -- not a loom harness, because
  `dreamvm-sched` transitively depends on `tokio::net` (`#![cfg(not(loom))]`)
  and so cannot build under `--cfg loom`; crossbeam-deque ships its own loom
  suite for the deque internals. R6 installs the cross-scheduler outbox across
  N threads + wires the steal-on-idle probe. See ADR 0014 /
  `docs/design/multi-scheduler-runtime.md` (R3).
- Shared halt cell + runtime scheduler count (multi-scheduler R5):
  `Environment::halt_cell` is a `SharedHaltCell` (an `AtomicI64` with `i64::MIN`
  = unset; halt codes are `i32`, so reboot `-1` and the full `i32` range round-
  trip without colliding the sentinel). Whichever scheduler observes a local
  halt request (`init:stop` / `init:reboot` / `erlang:halt` -> `pending_halt`)
  publishes the code into the cell first-writer-wins (OTP's first-`init:stop`
  wins); every scheduler polls the cell in a minimal slot-entry prologue
  (distinct from O4a's `drain_scheduler_inbox` arm and from the post-slot
  `pending_halt` arming) and arms a local `HaltDrain` if it has no halt activity
  of its own -- so at N>1 a sibling's halt winds the whole VM down. **N=1
  byte-identical:** the publishing scheduler already armed its drain via the
  existing `pending_halt` path before its poll runs next slot, so the poll is a
  strict no-op; the existing real-`.beam` halt-drain tests pass unchanged.
  `Scheduler::request_global_halt(code)` is the public face (callable on a
  shared `Arc<Environment>` from any thread). `Environment::scheduler_count` is
  an `AtomicU32` (=1 at v0.6), the single source for
  `erlang:system_info(schedulers / schedulers_online)`: each slot copies it into
  `ProcessBifCtx::scheduler_info` so the `system_info` reader returns the live
  value, not a literal. `Scheduler::set_scheduler_count(n)` is the one place R6
  flips. `smp_support` derives `scheduler_count > 1` (false at N=1, true at R6).
  **OTP divergence flagged, not silent:** OTP's `system_info(smp_support)`
  returns `am_true` UNCONDITIONALLY (even at `+S 1`) since SMP became mandatory
  in OTP 21 (`erl_bif_info.c:3249`); DREAM keeps it count-derived through R5 to
  preserve N=1 byte-identical behaviour, and the OTP-truth flip (always-true,
  alongside `multi_scheduling -> enabled`) lands with the R6 cardinality change.
  See ADR 0014 / `docs/design/multi-scheduler-runtime.md` (R5).
- N-scheduler runtime (multi-scheduler R6 -- the cardinality flip;
  multi-scheduler-runtime.md is now COMPLETE): `SchedulerSet`
  (`src/scheduler_set.rs`) + `Scheduler::new_sibling` construct `N` sibling
  schedulers over the **one** `Arc<Environment>` the primary holds (atoms,
  frozen BIF tables, ETS, code server, persistent terms, VM registries, the
  halt cell, the scheduler-count -- all shared by `Arc::clone`), sharing the one
  `Arc<PidGenerator>` so every minted pid is globally unique across the N
  tables. Each sibling owns a distinct `ProcessTable` / `Pool` / `SchedulerIo`
  and `SchedulerId(1..=N)`. `SchedulerSet::build(primary, N)` (i) calls
  `set_scheduler_count(N)` so `system_info(schedulers / schedulers_online)`
  reports N, (ii) collects every scheduler's `cross_sched_inbox_sender()` +
  `cross_sched_inbox_notify()` + `Pool::stealers()` (R3) into a routing
  registry, and (iii) installs the cross-scheduler outbox (R2) on every table
  with the home resolver. **N=1 installs no outbox** (no sibling), so
  `home_is_local` stays the pure node check, the inbox stays empty, and the
  runtime is byte-identical to the pre-R6 single scheduler -- the deterministic
  real-`.beam`-fixture suite is unchanged. **Default N = `+S`, defaulting to 1**
  (OTP defaults `+S` to logical-core count; DREAM defaults to 1 for suite
  determinism and honors explicit `+S`). The non-distributed daemon
  (`drive_scheduler_until_signal(scheduler, N, ...)`) spawns one OS thread per
  sibling (`dreamvm-scheduler-{2..N}`, `BEAM_INTERP_STACK_SIZE` stack,
  `Handle::enter()`d), each running a minimal `run_one` loop that drains its
  cross-scheduler inbox every slot and parks on `park_for_io` (which now also
  wakes on the cross-scheduler inbox notify) when idle; the primary (index 0,
  AC + boot fixtures) stays the authoritative shutdown/halt coordinator, and
  siblings wind down via the shared halt cell (R5) + the stop flag (detached,
  not joined, so a wedged sibling cannot hang shutdown). The distributed path
  stays N=1 (the `DistInboxRouter` N-shard cross-node fan-out is a documented
  follow-on -- the cross-*scheduler* send uses the table outbox, a separate
  mechanism). **Runtime facts flipped at R6 (OTP-cited):** `smp_support` is now
  OTP-truth -- unconditionally `true` even at `+S 1` (`erl_bif_info.c:3249`,
  `BIF_RET(am_true)`, SMP mandatory since OTP 21), replacing R5's
  count-derived value; `multi_scheduling` already returned `enabled`
  unconditionally (`erl_bif_info.c:2790`). `statistics(reductions)` sums the
  existing slot/GC reduction charges through the siblings' shared typed VM
  metrics owner. `exact_reductions` additionally sees its caller's in-flight
  slot; a stop-the-world sibling in-flight gather remains deferred. **Cross-thread delivery
  proven:** `tests/multi_scheduler_stress.rs` (4 schedulers, 4 OS threads, 24
  receivers, 3600 cross-thread messages) asserts no-loss / no-dup / per-sender
  FIFO / no-deadlock across real threads; the transport is also loom-proven
  (`dreamvm-resources/tests/loom_cross_sched_inbox.rs`: harness #1 + an R6
  concurrent-drain-vs-routers model). **The migration series is COMPLETE: the
  cross-table migration HANDOFF MECHANISM (M1), the steal-on-idle TRIGGER (M2),
  spawn-placement RE-HOMING (M3), the deterministic fairness ORACLE (M4), and the
  periodic PUSH-REBALANCE (M5) are all LANDED**, so the multicore runtime now
  redistributes work under imbalance via BOTH pull (steal-on-idle) and push
  (periodic rebalance) AND places spawn bursts coherently -- a backlog drains even
  when no sibling ever idles to steal it. R6
  distributes by placement (independent trees across schedulers);
  the home resolver is `pid.id() % N` (the production default, `build`) or an
  explicit closure (`build_with_home_of`, for callers that place by an explicit
  policy), now wrapped by the M1 override directory (see below).
  See ADR 0014 / `docs/design/multi-scheduler-runtime.md` (R6) +
  `docs/design/scheduler-migration.md` (M1).
- **Cross-table process migration handoff (multi-scheduler M1).** The move-via-
  inbox record transfer the R3 `Stealer` seam was wired-but-dormant for. A
  migration moves a live process `P` from a victim scheduler `V` to a thief `T`
  as one heavier `CrossSchedSignal` variant over the R2 inbox -- no new
  concurrency primitive (ADR 0014's keystone: "the migration *is* a signal whose
  payload happens to be a process"). The surface:
  - `CrossSchedSignal::MigrateRequest { pid, requester_home }` (the thief asks)
    and `CrossSchedSignal::Migrate(MigratePayload)` (the victim hands off). The
    handoff payload is `Box<dyn MigrationPayload + Send>` (layer-5 marker trait in
    `dreamvm-resources`, implemented by the concrete `MigratableProcess` here that
    owns the layer-6 `Process` + layer-7 `Task`); the transport carries the trait
    object opaquely, the drain downcasts back. The `dyn` route reuses the one
    inbox notify/drain seam (the design's decided default over a separate typed
    channel).
  - **Protocol** (`grant_migration` / `install_migration` in `run_loop/drain.rs`):
    `V` packs under its `&mut` at a slot boundary -- `ProcessTable::pack_for_migration`
    (eligibility-checked: `Process::is_migratable` + the scheduler's port-pin via
    `PortTable::any_owned_by`) removes the `Process`, `Pool::pack_task` removes the
    `Task` -- publishes the override (`P -> T`) BEFORE releasing the `&mut`, and
    routes the `Migrate` onto `T`'s inbox (`ProcessTable::route_migration_to`). `T`
    installs under *its* `&mut` (`install_migrated` on table + pool) and enqueues
    `P` iff runnable. Everything `P` is -- mailbox, signal queue, links, monitors
    -- lives IN the `Process` record, so it all follows the move; identities are
    location-independent, so nothing is rewritten.
  - **Override directory** (`MigrationOverride` on `Environment`, `Arc`-shared):
    `home_of(pid) = override.get(pid).unwrap_or(pid.id() % N)`. A sharded
    `RwLock<HashMap>` (no new dep), **empty until the first migration** -- the
    `is_empty()` fast-path guard short-circuits every lookup at N=1, so routing
    stays byte-identical. Written when `V` packs, scrubbed at process exit
    (`close_owned_ports`, the universal exit cleanup path).
  - **FIFO-across-migration + forward-on-miss** (invariant #2): the slot-boundary-
    pack discipline (`P` is packed only between slots, never mid-slot) + the
    single-receiver-inbox FIFO keep per-sender order across the move. A signal that
    races the migration to the old home is forwarded one hop `V -> T` rather than
    dropped (the guard atop `apply_cross_sched_signal`: `!home_is_local(target)
    && try_route_cross_sched(signal)`), the migration analogue of OTP's proxy-
    process forward (`erl_process.c:6460`) without a standing proxy.
  - **N=1 byte-identical:** no outbox, no steal trigger, the override never gets an
    entry, the migration variants are never enqueued. Proven green by the
    real-`.beam`-fixture suite + `tests/migration_handoff.rs` (the constructed two-
    scheduler DoD: migrate `P` with a non-empty mailbox + link + monitor `V -> T`,
    assert state follows + a mid-migration send forwards in order + the override is
    scrubbed at exit) + loom harnesses #1/#6/#override
    (`dreamvm-resources/tests/loom_migration.rs`). The steal-on-idle trigger that
    fires these requests is M2 (LANDED, below).
- **Steal-on-idle trigger + anti-thrash guards (multi-scheduler M2).** What FIRES
  the M1 handoff: the trigger that makes the multicore runtime actually load-
  balance (independent trees seeded across schedulers now REDISTRIBUTE under
  imbalance, not just at placement time). At the `None`-from-`pool.dequeue` arm in
  `run_one` -- before the scheduler parks -- `try_steal_on_idle` (`run_loop/drain.rs`)
  probes siblings for backlog and issues `MigrateRequest`s for the selected
  candidates; the M1 grant/install does the record move.
  - **Steal-select + batch policy** (`StealState` + `select_candidates` in
    `migration.rs`): probe siblings round-robin from a per-scheduler cursor (seeded
    from the home index so N idle schedulers stagger, not thunder on scheduler 0),
    bounded to one `N-1` sweep. Candidate selection prefers the victim's *lower*-
    priority lane (`normal` before `high` before `max`) -- take a busy sibling's
    background work, not the foreground work it is about to run -- and pulls a
    `ceil(len/2)` batch capped at `STEAL_BATCH_CAP` (8; OTP steals half-capped-at-100,
    DREAM caps tighter because its handoff is a record *move*, not a pointer swap).
    The `Stealer::steal()` pop selects the candidate (the records still live in the
    victim's `Pool.tasks` + `ProcessTable`, not the deque token, so the victim packs
    them at grant time); a declined candidate's stolen deque token is restored by
    `Pool::reenqueue_stolen` (the raw `Stealer` pop desyncs the `Pool.in_queue`
    mirror from the deque -- this reconciles it so the process is not stranded).
  - **Three anti-thrash guards** (the design's M2): (1) `STEAL_MIN_VICTIM_LEN` (2) --
    a lane at or below the watermark is not stolen from, so the *last* runnable
    process on a barely-busy sibling stays put (the classic ping-pong seed); (2)
    `STEAL_COOLDOWN_SLOTS` (16) -- a freshly-migrated `Task` carries a
    `migrated_at_slot` stamp (set by `Pool::install_migrated` from the thief's
    `slot_clock`), and the victim's `grant_migration` refuses a request for a task
    inside its cooldown window, breaking the A-steals-then-B-steals-back loop; (3) a
    bounded probe budget -- one `N-1` sibling sweep per idle tick, then park.
  - **Wakeup poke:** `StealState::notify_home` pokes a destination scheduler's inbox
    `Notify` after routing a `MigrateRequest` to a victim (in `try_steal_on_idle`) or
    a `Migrate` handoff to a thief (in `grant_migration`), so a parked destination
    wakes and services it within one loop trip instead of the full park interval --
    the poke M1 left a documented stub. A missed poke costs one park interval, never
    a hang (the bounded-latency posture; `park_for_io` already wakes on the inbox
    notify).
  - **Wiring:** `SchedulerSet::build_with_home_of` installs the `StealState` (sibling
    stealers + notifies + home) on every scheduler at N>1 alongside the outbox;
    `build_with_home_of_no_steal` opts out (for the transport-isolation stress test,
    which relies on fixed placement). `Scheduler::set_steal_enabled` pauses the probe
    (used by deterministic settle-to-fixpoint code that must not introduce fresh
    churn). A shared `Environment::migration_count` (`AtomicU64`) counts installed
    handoffs for the bounded-migration assertion.
  - **N>1 redistribution proven:** `tests/steal_on_idle.rs` seeds all `M=24` CPU-bound
    busy loops on scheduler 0 with `N=4` idle siblings, drives 4 OS threads, and
    asserts the idle siblings STEAL the backlog so it redistributes across multiple
    schedulers, every process makes progress (reductions advance, no starvation), no
    process is lost or duplicated across the migration, no deadlock, and the
    migration count stays under a `K * M` ceiling (no ping-pong livelock). The R6
    stress test additionally proves cross-thread delivery integrity is preserved
    when migration is active.
  - **N=1 byte-identical:** `StealState` is `None` (no sibling), so the idle-arm
    probe is inert, `migration_count` stays 0, the override stays empty -- the
    real-`.beam`-fixture suite is unperturbed (`n1_no_steal_state_and_no_migrations`).
    No new loom harness: the steal policy is over the deterministic single-owner
    queue, not a lock-free race (the design's loom-DoD division); the M1 transport
    harnesses cover the inbox.
- **Spawn-placement re-homing (multi-scheduler M3).** The PROACTIVE placement
  complement to M2's reactive steal: a BEAM-initiated `spawn/1,3` creates its
  child on the *spawning* scheduler, and M3 re-homes a child whose `pid.id() % N`
  resolves to a sibling to that home immediately, over the M1 handoff -- the
  cheapest empty-state migration (the child has run no slot, so its `Process` /
  `Task` carry no accumulated stack/heap). This restores R6's home-by-pid-id
  placement coherence for spawn BURSTS without waiting for steal-on-idle.
  - **Hook:** `drain_spawn_intents` (`run_loop/drain.rs`) collects the child pids
    it freshly enqueues this pass and, after every child has its `Task`, calls
    `Scheduler::rehome_spawned_child` on each. The re-home resolves the child's
    home via `ProcessTable::resolve_home` (the override-wrapped pure `pid.id() % N`;
    a fresh child has no override, so this is the pure home) and pushes the child
    there iff the home is a sibling (`!= cross_sched_home()`).
  - **No override published.** The re-home reuses the M1 handoff core
    (`pack_and_route_migration`, factored out of `grant_migration`) with
    `publish_override = false`: the child moves TO its pure-resolver home, so the
    pure resolver already routes there -- an override entry would be redundant. The
    override directory therefore stays EMPTY for spawn placement, tracking only
    GENUINE (steal / M5-push) migrations and keeping the `is_empty()` fast path
    hot. (M2's steal moves a pid AWAY from its pure home, so it DOES publish.)
  - **Inert at N=1 / when paused.** `resolve_home` / `cross_sched_home` are `None`
    at N=1 (no sibling), and the re-home is gated on `steal_enabled` so the
    deterministic settle-to-fixpoint code initiates no fresh placement churn. A
    fresh child owns no port and carries no cooldown stamp, so it is always
    eligible when sibling-homed.
  - **DoD:** `tests/spawn_placement_rehoming.rs` -- the real `fairness_spawn_burst.beam`
    fixture (one parent spawning `K=32` CPU-bound children) over a real
    `SchedulerSet` with the production `pid.id() % N` resolver and steal DISABLED
    (M3-in-isolation; M2 off so a re-homed child is not stolen back). Asserts every
    child lives on its `pid.id() % N` home (`home_is_local` agrees), the children
    spread across multiple schedulers, and the override directory stays EMPTY. N=1
    byte-identical.
- **MFA-not-found spawn child exits `undef` and wakes the monitoring parent.**
  A `SpawnIntent::Mfa` whose function does not resolve in `drain_spawn_intents`
  exits the child with `{undef, [{M, F, Args, []}]}` -- NOT `noproc`. The child
  process WAS created (it holds a pid); OTP runs it through
  `erts_internal:spawn_init({M,F,A})` -> `apply(M, F, A)`, and an absent
  `M:F/arity` raises `undef` whose single stacktrace frame is `{M, F, Args, []}`
  (the actual argument list in the third slot, the location info `[]` in the
  fourth). `noproc` is wrong: that reason means the pid never existed. Verified
  live against OTP 29.0.1 for `spawn_monitor(M,F,A)`, `spawn(M,F,A)`, and
  `erts_internal:spawn_request/4`; OTP source `beam_common.c` `EXC_UNDEF` /
  `erts_internal.erl:1011`. Built by `Scheduler::build_undef_reason`.
  - **The lost-wake fix.** When the child crashes inside `drain_spawn_intents`
    (which runs at the slot tail), `exit_process` enqueues the
    `{'DOWN', Ref, process, Pid, Reason}` into a monitoring parent's signal
    queue. But the parent that did `spawn_monitor` / `spawn_request [monitor]`
    and then parked on `receive` is still `Running` at that instant (its slot
    has not yet returned `WaitingForMessage`), so the exit path -- which only
    re-enqueues `Waiting` observers -- cannot wake it; it then parks with the
    DOWN undrained and hangs (a lost-message resilience bug). The
    `WaitingForMessage` / `WaitingForTimeout` park arms now call
    `Scheduler::unpark_if_pending_signals` right after `pool.park`: if a signal
    landed in the process's queue during the slot it ran, the process is flipped
    back `Runnable` and re-enqueued (it drains the signal at its next LoopRec).
    This is the `erts_proc_notify_new_sig` signal-arrived-while-running race,
    handled generally (any signal, not just spawn) at the park boundary. Both
    `spawn_opt/4` (spawn_monitor) and `spawn_request/4` are covered: the same
    `drain_spawn_intents` MFA-resolution path backs both.
  - **DoD:** `tests/local_spawn_request.rs` --
    `spawn_opt_monitor_absent_mfa_wakes_parent_with_undef_down` and
    `local_spawn_request_arity_mismatch_reply_then_undef_down` drive the real
    scheduler spawn path with OTP-compiled `.beam` callers, PARK the parent on
    the DOWN receive, and assert the parent UNBLOCKS with the exact OTP
    `{undef, [{M, F, Args, []}]}` shape (the 20_000-slot drive cap turns a
    regression's hang into a `Drained` panic).
    `spawn_opt_monitor_present_mfa_delivers_normal_down` guards the normal-exit
    path against the wake change.
- **Closure-spawn children schedule and run via the MFA path.** A
  `spawn(fun() -> ... end)` / `spawn_link/1` / `spawn_opt/2` over a fun is NOT a
  distinct spawn-intent variant: the layer-6 BIF decomposes the `FunClosure`
  `(module, function, fun_arity, env)` and records a `SpawnIntent::mfa(module,
  function, env)` -- the closure's compiler-generated function as the entry, its
  captured environment as the args. `drain_spawn_intents` then resolves and
  enqueues it exactly like an `spawn(M, F, A)` child (front-insertion, the
  process's priority, `initial_call` recorded), so the closure body runs under
  reductions on the child's first slot. (An arity != 0 fun is the one exception:
  it becomes `SpawnIntent::BadArityFun` and crashes `{badarity, {Fun, []}}` on
  its first slot, matching OTP's `spawn_opt(F, O) -> spawn_opt(erlang, apply,
  [F, []], O)` lowering.) Because the closure child rides the same MFA drain, the
  lost-wake fix above covers it too.
  - **DoD:** `tests/process_model_flags.rs::closure_spawned_child_runs_its_body`
    drives the real scheduler over the `closure_spawn_runs` `.beam`: the parent
    captures `self()` in a fun, `spawn`s (then `spawn_link`s) it, and the child
    sends a reply back. The parent's `receive` has NO `after` clause, so a
    regression that fails to schedule the child turns into a `Drained` panic
    rather than a silent pass. `unlink_ack_protocol_passes` (closure-spawned B)
    and the MFA-spawn tests in `local_spawn_request.rs` pin the path from the
    other directions.
- **Scheduler fairness oracle (multi-scheduler M4).** The deterministic
  redistribution / no-starvation / bounded-migration oracle over a real
  `SchedulerSet`, the real-`.beam` restatement that makes the multicore
  load-balance VERIFIABLE against committed bytecode (ADR 0008's real-fixture
  spine; M2's `steal_on_idle.rs` is the trigger's own integration proof).
  - `tests/fairness_redistribution_oracle.rs` drives `N=4` real schedulers on 4 OS
    threads; both fixtures are genuine compiled `.beam` (`spin/1` countdown stays
    runnable across slots so reductions advance every slot it runs). Assertions are
    over slot / reduction COUNTS (never wall-clock), read post-join after a
    quiescence barrier + bounded settle -- deterministic in conclusion.
  - **`fairness_balanced.beam`** (`balanced_workload_redistributes`, GREEN):
    `M=24` identical `spin` processes seeded all on scheduler 0, the rest idle.
    Asserts redistribution (work spreads + no loss / no dup), no starvation (every
    seeded process's reductions advanced), and bounded migrations
    (`Environment::migration_count` `<= K * M`, `K=8`). The M2 redistribution +
    no-starvation gate, restated against real bytecode.
  - **`fairness_producer_consumer.beam`**
    (`producer_consumer_redistributes_under_push_rebalance`, GREEN): every
    sibling `1..N` runs an always-busy consumer (a co-located producer feeds it so
    its mailbox never drains -> it never blocks -> its scheduler never idles ->
    never steals), while scheduler 0 holds a CPU-bound backlog. Steal-only leaves
    the backlog stuck on scheduler 0 (`0` moved off); M5's periodic push-rebalance
    drains it (the over-full scheduler proactively pushes its tail toward the
    idle-starved siblings on the balance cadence), so the redistribution assertion
    PASSES. This was the named M5 trigger; it is now the M5 correctness gate.
- **Periodic push-rebalance (multi-scheduler M5).** The OTP `check_balance`
  (`erl_process.c:4894`) PUSH half -- the complement to M2's idle-arm steal PULL,
  closing the migration series. Steal fires only from the idle arm, so a scheduler
  whose siblings never idle (a fast consumer always fed by a co-located producer)
  never has its backlog pulled away; M5 drains it by having the over-full scheduler
  PUSH.
  - **Trigger site + cadence.** `Scheduler::try_push_rebalance` fires from
    `run_one`'s pre-dispatch region (after `drain_scheduler_inbox`, before
    `pool.dequeue`), gated on `slot_clock % REBALANCE_INTERVAL_SLOTS == 0` (512, the
    slot-count analogue of OTP's `2000 * CONTEXT_REDS` reduction cadence). Running
    it there -- not the idle arm -- is the point: a never-idle scheduler still hits
    it once per cadence on every active slot.
  - **Reuses the M1 handoff, one fewer hop than pull.**
    `migration::StealState::probe_for_push_target` compares this scheduler's
    run-queue depth (`stealers[home]`) against its shortest sibling's and, when the
    gap exceeds `PUSH_IMBALANCE_WATERMARK` (4), sheds a `PUSH_BATCH_CAP`-capped (8)
    batch from its own lower-priority lane. The over-full scheduler OWNS the records,
    so -- unlike steal's `MigrateRequest` round-trip -- it packs DIRECTLY and routes
    the `Migrate` handoff via `pack_and_route_migration(pid, target_home,
    publish_override = true)` (the same core `grant_migration` calls; override
    published because the pid moves AWAY from its pure home).
  - **Anti-thrash.** The cadence (don't rebalance every slot) + the watermark (only
    a wide, persistent imbalance) + the shared `STEAL_COOLDOWN_SLOTS` recency pin
    (a just-arrived process is re-enqueued, not pushed back out) + `PUSH_BATCH_CAP`
    + the `migration_count` ceiling.
  - **Inert at N=1 / when paused.** `self.steal` is `None` at N=1 (no sibling) and
    the trigger is gated on `steal_enabled` (so the deterministic settle-to-fixpoint
    initiates no fresh churn). N=1 byte-identical; the M1 loom harnesses cover the
    reused transport (no new lock-free primitive, so no new harness).
  - **DoD:** `fairness_producer_consumer.beam`
    (`producer_consumer_redistributes_under_push_rebalance`) un-ignored + GREEN; the
    balanced fixture + the M2/M3 regressions stay green; `loom_migration.rs`
    #1/#6/#override still pass.
- **Spawn-placement balancing (multi-scheduler M6) -- mechanism LANDED, daemon
  OFF (the async-I/O hazard, measured).** The cross-core load-distribution
  increment for the SERVING workload, where M2/M5 do not help: a
  Phoenix/ThousandIsland endpoint accepts every connection on one scheduler and
  spawns a handler process per connection, so static placement (M3) piles all
  per-connection work onto the acceptor's scheduler while the other N-1 sit idle.
  (UPDATE 2026-07-05: the steal-ON flip now makes serving scale via MIGRATION --
  1584 -> 7562 rt/s at +S4, 4.77x; M6 spawn-placement is the COMPLEMENTARY lever,
  mechanism landed but daemon-off pending the async-I/O hazard below.) M6 distributes a
  freshly-spawned child round-robin across the N schedulers at its FIRST enqueue,
  which is exactly where OTP balances: `select_enqueue_run_queue` calls
  `erts_check_emigration_need` on every enqueue (incl. a new process's first),
  emigrating an unbound process toward a less-loaded run queue
  (`erl_process.c:6660`; the initial placement in `erl_create_process` is the
  parent's run queue via `erts_get_runq_proc`, `erl_process.c:12527`, then
  balanced at enqueue).
  - **Mechanism.** `Scheduler::spawn_placement_enabled` (default `false`) +
    `spawn_placement_cursor` (seeded from home). In `drain_spawn_intents`, after
    every fresh child has its `Task`, each child's target home is chosen
    round-robin (`cursor % N`); a child whose target is a sibling is packed +
    routed via the M1 `pack_and_route_migration(child, target, publish_override =
    true)` (a fresh child has run no slot, so the record-move is the cheapest
    empty-state migration); a child that stays local gets the `child -> my_home`
    override (M3 residency coherence). `Scheduler::set_spawn_placement_enabled`
    is the control. Inert at N=1 (no outbox -> `cross_sched_home` is `None`).
  - **Proven to spread.** `tests/spawn_placement_balancing.rs` drives the real
    `fairness_spawn_burst.beam` (one parent spawning `K=32` children) through a
    real `SchedulerSet` with M6 ON and steal OFF, asserting the children land on
    MULTIPLE schedulers, every resident child resolves to its real home via the
    override directory (routing coherent, no drop), and no child is lost.
  - **DAEMON KEEPS IT OFF -- M6-ON breaks serving (measured 2026-06-14).**
    Measured at `+S 32` on the Phoenix load rig: **placement-ON => every client
    errors, 0 roundtrips; placement-OFF => 0 errors, serves correctly.** So
    `drive_scheduler_until_signal` calls `set_spawn_placement_enabled(false)`
    alongside `set_steal_enabled(false)`: the daemon keeps static placement (a
    child stays where it spawned, routing coherent via the spawn-time override),
    which serves at every `+S`. A `DREAM_SPAWN_PLACEMENT=1` env gate
    (default-OFF, byte-identical to before) flips M6 ON for measurement.
  - **R6 increment #2 -- root cause CORRECTED + no-win verdict (2026-06-14).**
    The break above was previously attributed to "the inherited socket's reactor
    registration is bound to the acceptor's scheduler; re-homing severs it." That
    is **WRONG** -- there is no per-scheduler reactor binding to sever:
    - ONE shared `Builder::new_multi_thread()` tokio runtime; every scheduler
      thread only `Handle::enter()`s it. No scheduler owns an I/O driver.
    - Every socket reader / accept / recv future is `handle.spawn`ed onto that
      shared runtime (`spawn_socket_reader`, `bif_prim_inet_async_accept_2`,
      `trap_io`) and runs on tokio's IO pool, independent of any scheduler.
    - Active-mode delivery (`socket_delivery_registry`, on the shared
      `Arc<Environment>`), async-accept completion (`inet_async_inbox`), and the
      passive-recv trap (`Process.pending_trap`) all live on VM-wide shared
      state and are drained by each scheduler filtered on
      `ProcessTable::contains(owner)`. They FOLLOW the process by residency
      across a re-home. The only scheduler-bound socket state is an in-flight
      trap on a `TrapWaiting` process, which `is_migratable()` already PINS.

    So the sockets already migrate fine. **What actually breaks is a spawn-time
    migration RACE, not a sever.** The error count tracks concurrency
    deterministically (3 @ +S4, 7 @ +S8 every run, 32 @ +S32 = collapse) -- a
    sever would fail 100% deterministically; instead 4759 trap resumes succeeded
    @ +S4 with only 3 failures. The crash is an Elixir `gen_server` report that
    fails in `Inspect.Reference.inspect/2` -- a monitor/ref in a bad state during
    the handoff, i.e. a race in link/monitor/signal forwarding around the M6
    override-publish window (`apply_cross_sched_signal` forward-on-miss), NOT a
    missing socket-migration primitive. **And M6-ON gave NO throughput** (291
    rt/s @ +S8 < 838 baseline @ +S32): re-homing buys no parallelism because the
    workload is dispatch/copy-bound, not run-queue-bound. **Verdict: no-win,
    reverted to no shipped change** (daemon stays static, M6 OFF). The genuine
    next step (de-prioritised, because it yields no throughput) is the
    migration-race hunt, not socket-resource migration.
  - **The honest ceiling (unchanged).** Even perfect cross-core parallelism
    recovers DREAM only toward the ~26x-per-thread dispatch floor under
    saturation, NOT to 1.5x, because C BEAM itself scales only ~2.2x on this
    workload. This lane is scaling-hygiene + not-widening, not Gate-2 closure
    (the dispatch cliff + per-proc footprint are the dominant levers, escalated
    separately). Steal-on-idle for serving (re-homing a `TrapWaiting` process)
    remains genuinely blocked by ADR 0014 invariant #5 ("trap futures never cross
    schedulers" -- a `handle.spawn`ed trap is polled only by its current
    scheduler), but is moot for the same no-throughput reason.
- `RunResult`: outcome enum (`Drained`, `Yielded`, `Exited`, `Exception`,
  `Waiting`, `NodeTerminated`, `HaltRequested`).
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
  **`monitor_nodes` Info shapes** (`apply_nodeup_to_subscribers` /
  `apply_nodedown_subscriber_messages`): three subscriber shapes are
  honoured to match OTP's emitter (`dist.c::send_nodes_mon_msgs`).
  Bare subscribers (`monitor_nodes(true)`) get `{nodeup, Node}`;
  legacy LIST-option subscribers get the proplist `{nodeup, Node,
  [{node_type, visible}]}`; MAP-option subscribers
  (`monitor_nodes(true, #{connection_id => true})`, which OTP 29's
  `global_name_server` uses) get the flat-map `{nodeup, Node,
  #{connection_id => CId, node_type => visible}}`. The map shape is
  load-bearing: `global.erl:1433` matches `#{connection_id := CId}`
  and rejects the proplist, so without it the cross-node `global`
  registry never converges. The `connection_id` is threaded from the
  node coordinator's per-peer id via `DistEvent::NodeUp { connection_id
  }`; nodedown emits `connection_id => undefined` (the connection is
  already gone, matching the emulator's `~0 -> am_undefined`).
  The `DistEvent::SpawnRequest` arm applies the request via the shared
  `ProcessTable::apply_dist_spawn_request` (the same transport-neutral entry the
  distribution single-peer `apply_events_to_table` path uses) and parks a
  `PendingDistSpawnReply` for the daemon to flush. **Remote-parent link arm
  (BEAM-compat fix):** the arm no longer calls `try_spawn_link(remote_parent, ...)`
  (which returns `Ok(None)` for a remote pid and rejected every cross-node
  `spawn_link`); `apply_dist_spawn_request` spawns the child unconditionally,
  records the remote parent in the child's link set, and reports `link_setup`.
  The reverse `DOP_EXIT` on the child's death is wired in the daemon's
  `send_spawn_reply`, which inserts the `(child, remote_parent)` pair into the
  peer's `dist_links` when `link_setup` is true. This also closed the prior
  divergence where this arm replied `system_limit` and the router arm replied
  `badarg` for the same `Ok(None)` rejection.
  **Remote-watcher monitor arm:** the parallel of the link arm. The arm now
  passes the spawn ref + `monitor` flag to `apply_dist_spawn_request`, which
  records the requester in the child's `monitors_in` (keyed on the spawn ref) and
  reports `monitor_setup`; the arm carries it to
  `PendingDistSpawnReply.monitor_setup`. The daemon-side wiring that turns this
  into the per-connection `dist_monitors` entry + reply bit 1
  (`ERTS_DIST_SPAWN_FLAG_MONITOR`) -- the exact mirror of the `link_setup` ->
  `dist_links` insert already in `send_spawn_reply` -- lives in `dreamvm-node` +
  `dreamvm-cli` and is the backlog follow-up. The in-scope single-peer
  `route_events` path (in `dreamvm-distribution`) is fully wired and tested.
  **Live-path name/alias resolution (v0.6):** `apply_dist_events` gained three
  arms that resolve a registered-name / alias target the collect path cannot
  (it has no `ProcessTable`): `DistEvent::RegExit` (op-37 ALTACT exit to a name
  -> `whereis_name` -> direct `Signal::Exit`, drop if unresolved -- no noproc
  reply, matching OTP `dist.c:2658-2666`); `DistEvent::AliasExit` (op-37 ALTACT
  exit to an alias -> `alias_table` -> direct `Signal::Exit`, no-op if
  deregistered); `DistEvent::DemonitorPName` (`DOP_DEMONITOR_P` to a name ->
  `whereis_name` -> remove the `monitors_in` entry). The `MonitorPName` noproc
  reply now carries the watched NAME: `NoprocReply` gained
  `watched_name: Option<String>` so the daemon's wire reply names the monitored
  name in the `Watched` slot (`{Name, Node}` DOWN), matching OTP `dist.c:2407`.

  **Demonitor / alias ref-creation round-trip (v0.6):** the `DemonitorP`,
  `DemonitorPName`, `AliasExit`, and `AliasSend` drain arms key on the ref
  carried in the `DistEvent` (`monitors_in.remove(ref)` / `alias_table.get(ref)`).
  DREAM mints those refs creation-0; a peer bounces them back stamped with the
  EPMD creation. The drain arms trust an already-normalized ref because
  `dreamvm-distribution::collect_dist_events` runs every inbound demonitor /
  alias ref through `normalize_inbound_ref` (the ref sibling of the inbound-pid
  strip) before the `DistEvent` is pushed, so the lookup sees the creation-0 key
  shape the entry was registered under. No ref normalization lives in the drain
  itself -- it is upstream at the collect boundary, the same place inbound pids
  are stripped. See `docs/crates/dreamvm-distribution.md` (the
  "Cross-node demonitor / alias ref-creation round-trip" entry) for the OTP
  `dec_is_this_node` / `NEWER_REFERENCE_EXT` decode reference.
- Reduction-budget preemption: `fcalls` is reset to `SLOT_BUDGET` at
  the start of each slot; the result of `Dispatcher::run()` determines
  whether the process exits, raises, or (at v0.3+) yields mid-run.
- Process enqueue / dequeue: `Scheduler::spawn` enqueues a new process;
  `Pool::park` and `Pool::wake` manage blocked processes.
- `ProcessTable` threading: `Scheduler::process_table()` and
  `Scheduler::process_table_mut()` expose the table for B3 BIFs
  (`spawn/1,3`, `send/2,3`, link/monitor BIFs).
- **`HostOp` drain (ADR 0015 C2).** The scheduler-side half of the
  in-process erly-host `NodeSubstrate` seam. `SchedulerIo` holds
  `host_op_tx: Sender<HostOp>` / `host_op_rx: Receiver<HostOp>` (a
  `std::sync::mpsc` pair, constructed in `SchedulerIo::new`).
  `Scheduler::host_op_sender()` wraps a clone of the sender with the shared
  host-op idle notify so off-slot callbacks wake the scheduler after queueing
  an effect. The erly
  host drive task (C3, in `dreamvm-host-runtime`) can build a
  `dreamvm_node_substrate::DreamSubstrateTx` around it -- mirroring how
  `dist_inbox_sender()` exposes the dist producer half. `drain_host_ops()`
  (private) drains the receiver at each `run_one` slot entry, ordered
  alongside `drain_dist_inbox`, and applies each `HostOp` under
  `&mut ProcessTable` via `apply_host_op`. The mapping (each op -> an
  existing primitive): `Reply` -> `send` + `pending_wakeups` (the crux: a
  parked `gen_server:call` caller resumes -- the local analogue of erly's
  peer-transport reply); `Send` -> local `send` / remote `pending_dist_sends`;
  `Register`/`Unregister` -> `register_name`/`unregister_name` (closing the
  disjoint-name-table gap so a DREAM caller's `whereis(file_server_2)`
  resolves the host); `TerminateLocal` -> `exit_process(_, Normal)`;
  `Monitor`/`Demonitor` -> the local monitor primitives / the remote
  dist-monitor queues; `Link`/`Unlink` -> `link`/`unlink`; `Exit` -> a
  `Signal::Exit` into the target's queue + wakeup; `SpawnReply` ->
  `pending_dist_spawn_req_replies`. No new `ProcessTable` method was needed.
  The notify coalesces concurrent effects; the channel remains the ordered
  effect wire. **N>1 seam:** at N>1 a
  `HostOp::Reply` whose caller lives on another scheduler routes to that
  caller's cross-scheduler inbox (ADR 0014 §3); the routing point is
  `apply_host_op`'s `Reply` arm (and the local-`Send` arm), marked in the
  `drain_host_ops` doc-comment as the single place the multi-scheduler
  series widens.

- **Native-callback-into-BEAM (`docs/design/native-callback-into-beam.md`).**
  A native Rust op (a rustls TLS hook, the dist coordinator's custom
  `epmd_module` dispatch, a socket resolver) applies an Erlang fun/MFA on the
  VM and resumes with the result. A thin native-facing layer over the KA-3
  VM-apply trampoline: `HostOp::ApplyMfaNative { token, module, function, args }`
  reuses the same transient applier the file device's `HostOp::ApplyMfa` uses,
  but routes the outcome to a NATIVE sink -- a `tokio::sync::oneshot` channel
  the caller awaits off the scheduler thread -- instead of a device mailbox.
  `ApplyResultRoute` is now an enum (`Device` mailbox / `Native` one-shot);
  `SchedulerIo::native_apply_pending` is the token->sender handoff (a one-shot
  sender cannot ride the `Clone + Eq` `HostOp` wire). `Scheduler::native_callback_handle()`
  hands out a cloneable `NativeCallbackHandle` (`native_callback.rs`);
  `handle.request/apply(module, function, args)` queues `catch
  module:function(args)` and returns/awaits the ETF outcome (value, `{'EXIT',
  Reason}` on a raise, `{'EXIT', undef}` for an unresolvable target -- OTP
  `catch`). No `block_on`; no change to the KA-3 file-device path's observable
  behaviour. Proven end-to-end in `tests/native_callback_into_beam.rs`.

- **Microstate accounting (msacc) slot-state instrumentation (observability).**
  `Scheduler::run_one` accumulates per-scheduler per-state nanoseconds into a
  `dreamvm_bif_erlang::msacc::SlotAccumulator` field (`msacc_acc`) buffered
  across one run-loop cycle, then flushes into the shared per-VM registry at
  the next cycle boundary (charging the unattributed remainder to `other`).
  The states map onto the slot phases: `aux` = the pre-dispatch drains span,
  `emulator` = the `Dispatcher::run` span (`slot_elapsed`), `gc` = the GC sweep
  span (`gc_elapsed`), `sleep` = the `park_until_next_timer` / `park_for_io`
  span, `other` = the cycle remainder. Gated on
  `dreamvm_bif_erlang::msacc::is_enabled_on(&self.env.vm_registries)` -- the
  scheduler reads its own `Arc<VmRegistries>` directly (the run-loop boundary is
  outside the per-slot `set_current_vm` window, same as `wall_time_enabled`).
  **Disabled is byte-identical to pre-msacc:** one `Relaxed` bool load per slot
  and park, no accumulation, no lock. The BIF surface (the enable/reset switch +
  the `statistics(microstate_accounting)` result builder + the OTP state-mapping
  rationale) lives in `dreamvm-bif-erlang::msacc`; this crate owns only the
  slot-phase timing. See `docs/design/beam-observability-surface.md` section 4.
- **C4 copying-collector arena lifecycle in `run_one` (the `current_arena`
  thread-local bracket).** Under the now-DEFAULT-ON `unsafe-arena` flip, `run_one`
  installs the running process's young `Region` as the scheduler thread's
  `current_arena` at context-IN (`ProcessHeap::install_arena`) so every in-slot
  `Term::cons` bumps that arena, and clears it at context-OUT
  (`dreamvm_gc::exit_arena`). **There are TWO clears, not one** (C15, design
  9.11.18): the first runs after the dispatch block (before the slot-boundary GC);
  the second runs AFTER the GC block. The second is load-bearing because the GC
  RE-INSTALLS `current_arena` after every collection (SE-3,
  `gc_minor_arena -> install_arena`), so without it a process that exits after a
  slot-boundary GC leaves `current_arena` dangling at the `Region` `exit_process`
  is about to free -- an ASan-proven use-after-free the next out-of-slot
  `Term::cons` trips. The second clear makes the slot ALWAYS end arena-null. Both
  clears are inert with the feature OFF (`exit_arena` is an empty body), one
  thread-local store each, zero measured perf impact. This was the sole remaining
  default-ON gate (the `dialyzer_debug_info_probe` intermittent crash).
- **Mailbox OOM resilience policy (M1-M3).** This crate owns the two mailbox
  growth bounds; the `dreamvm-mailbox` FIFO stays cap-free (OTP's
  `erl_message.c`-enqueue / `erl_gc.c`-kill separation).
  - **M1 (BEAM-compat):** the `max_heap_size` block in `run_one` folds the
    ON-HEAP message queue into the limit by each message's structural
    word-size (`Term::heap_word_size` summed over `Mailbox::iter`), matching
    OTP `erl_gc.c:616-625` -- not the old 1-word-per-message placeholder. Kill
    reason stays the OTP atom `killed`. `off_heap` mailboxes contribute zero
    (faithfully matching OTP -- no `max_heap_size` backstop;
    `erl_message.c:667-686`).
  - **M3 (additive cap):** the `max_message_queue_len` hard cap
    (`Environment::max_message_queue_len`, set via
    `Scheduler::set_max_message_queue_len`; 0 = OFF, the default) is checked at
    the O3-colocated slot boundary (next to `check_long_msgq`). On breach the
    owning process is terminated with the trappable `{message_queue_overflow,
    N}` via the normal exit cascade -- never dropping or reordering a message.
    Default OFF keeps the mailbox path byte-for-byte C BEAM. See
    `docs/design/mailbox-oom-resilience.md` (incl. the two implementation
    deviations: structural-word-size fold + VM-wide atomic vs per-process flag).
  - **M5 (additive cap -- off-heap signal queue):** the `max_signal_queue_len`
    hard cap (`Environment::max_signal_queue_len`, set via
    `Scheduler::set_max_signal_queue_len`; 0 = OFF, the default) bounds the
    OUTER (in-transit) signal queue -- the typed `Process::signal_queue` of
    Exit / Down / Monitor / Link / Unlink signals not yet folded into the
    mailbox. OTP places NO length bound on this queue (`sig_inq` is an unbounded
    linked list; `erl_message.h`'s `ErtsSignalInQueue` carries no length field
    and `erl_proc_sig_queue.c` never rejects an enqueue), so this is an
    additive DREAM correctness bound, NOT an OTP-mirrored one. Unlike M3 it is
    checked at SLOT ENTRY (before the dispatcher drains the queue at LoopRec /
    the reduction-yield boundary), because that is the only moment the peak
    in-transit backlog is observable -- a post-dispatch check would always see a
    near-empty queue. On breach the owning process is terminated with the
    trappable `{signal_queue_overflow, N}` (distinct from M3's
    `{message_queue_overflow, N}` and OTP's `killed` so a crash report names the
    bound that tripped) via the normal exit cascade -- never dropping or
    reordering a signal. The two caps compose: a process can breach either
    independently. Default OFF keeps the signal path byte-for-byte C BEAM. Tests:
    `tests/signal_queue_cap.rs`.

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
  OsThreadPolicy).** **v0.7 -- part of the R6 parallel-scaling headline**
  (see the "R6 parallel scaling" section above + the lever seeds in
  `docs/perf/`). Multi-scheduler execution is required for parity-or-better
  perf vs C BEAM on multi-core (ADR 0023). Engineering reason: monomorphizing
  a second pool before a second consumer exists produces dead generic code.
  The `Pool<P>` generic is infrastructure-ready; the concrete
  instantiations wait for forcing consumers. `Pool<ThroughputPolicy>`
  lands when the performance bar requires it.
- **Multi-scheduler / threaded execution.** v0.6-IN. Engineering reason:
  multi-threaded scheduler coordination requires wave-2 erly concurrency
  primitives. The single-threaded scheduler has no concurrency bugs to
  fix once those land; the change is additive.
- **Cross-pool migration.** v0.6-IN. Engineering reason: migration
  requires both the source and target pools to co-exist and be reachable.
  The cross-pool BIF (`process_flag(scheduler_pool, latency)`) requires
  pool affinity data on `Process` and a safe migration-at-slot-boundary
  protocol.
- **Pool-aware spawn defaults (child inherits parent's pool).** v0.6-IN.
  Engineering reason: the pool-affinity rule requires `Process.pool_affinity`
  to be populated at spawn; this field does not exist yet. Added atomically
  when the second pool ships.
- **Dirty schedulers (dirty CPU + dirty I/O pools).** v0.6-IN. Engineering
  reason: dirty schedulers run blocking NIFs without starving the latency
  pool; needed once NIF ABI lands. The slot-budget model is correct for
  pure BEAM code today.
- **Differential oracle for scheduling fairness.** v0.6-IN. Engineering
  reason: scheduling fairness (interleaving of multiple processes across
  reduction boundaries) requires the `ring.beam` fixture and an oracle
  harness that can express multi-process outputs and reduction counts.
- **Mid-run preemption (true yield from dispatch_loop).** v0.6-IN.
  Engineering reason: the hook site in `dispatch_loop` is present but not
  wired. Wiring requires the JIT to generate yield-safe suspension points;
  Tier 1 JIT does not. The scheduler's `Yielded` result variant is present;
  the API is stable when preemption lands.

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

// --- routing (multi-scheduler R1) ---
//
// The cross-scheduler payload + transport are re-exported from
// dreamvm-resources (their loom-buildable, sans-io home); home_scheduler is
// the scheduler-layer routing function.
pub mod routing {
    // Resolve a pid to its owning scheduler. SchedulerId::FIRST at N=1.
    pub fn home_scheduler(pid: &Pid) -> SchedulerId;
    // Re-exported from dreamvm_resources::cross_sched:
    pub use dreamvm_resources::cross_sched::{Channel, CrossSchedSignal, Receiver, Sender};
}
// CrossSchedSignal variants: Send, Link, Unlink, Monitor, Demonitor,
// MonitorDown, Exit, GroupLeader (each carries a `target: Pid`).

pub enum RunResult {
    Drained,
    Yielded(ErlPid),
    Exited(ErlPid, ExitReason, Term),
    Exception(ErlPid, InterpError),
    Waiting(ErlPid),         // blocked on receive with no matching message; parked
    NodeTerminated(Term),    // application lifecycle failure took the node down
    HaltRequested(i32),      // init:stop(N)/init:reboot(); payload is the OS exit code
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

### `Scheduler` field set + lock ordering (decomposition chunks 1-8)

The `Scheduler` struct splits into five sub-structs plus an identity:

```
Scheduler
├── pool: Pool<LatencyPolicy>   (PS: run queues)
├── table: ProcessTable          (PS: process registry)
├── env: Arc<Environment>        (SV: VM-wide shared state -- shareable)
├── controllers: Mutex<ControllerSet>  (CTL: OTP services, e.g. the AC)
├── io: SchedulerIo              (PS: per-scheduler I/O glue)
└── id: SchedulerId              (per-scheduler identity, 1-based; 1 today)
```

`Environment` is `Arc<Environment>` and provably `Send + Sync` (a
compile-gate in `environment.rs` asserts it), so it can be cloned into N
scheduler threads. Its mutable interior is locked per-operation, never
per-slot: `ets_registry: Arc<RwLock<EtsRegistry>>` (directory lock; data
ops use per-table locks), `code_server: Arc<Mutex<CodeServer>>` (load/purge
serialised), `code_path: Arc<RwLock<CodePath>>` (read-mostly),
`modules: RwLock<ModuleRegistry>` (snapshot-clone the dispatch `Arc<HashMap>`),
and `spawn_defaults: Arc<SpawnDefaultsStore>` (shared by every process-table
shard and the slot-scoped VM registries), with the frozen BIF tables behind
`bifs: Arc<BifDispatch>` (no lock). Independently built schedulers receive
different spawn-default stores; `new_sibling` shares its parent's store.

**Global lock ordering** (deadlock-avoidance invariant):

```
controllers -> ets_registry -> code_server -> code_path -> modules
```

`controllers` is the outermost lock; never acquire it while holding any
`Environment` lock. At N=1 every lock is uncontended, so the behaviour is
byte-identical to the prior borrow-based scheduler. The N>1 runtime (spawning
the scheduler threads, cross-scheduler send/migration, shared halt) is the
multi-scheduler runtime program (ADR 0014), which depends on this decomposition
but is separate from it. See
`docs/design/scheduler-environment-decomposition.md`.

## ProcessTable threading for BIFs (B3)

B3's process BIFs (`spawn/1,3`, `send/2,3`, `link/1`, `monitor/2,3`,
etc.) need to reach the `ProcessTable`. The threading path:

1. `Scheduler::process_table()` / `process_table_mut()` expose the
   table as a borrow.
2. At v0.2, B3 threads the table reference through the BIF call site
   (as a parameter to the BIF dispatch mechanism). The exact wiring
   depends on how `dreamvm-interp` exposes a context slot; B3 resolves
   this at B3 time without modifying B2.

Resolved at v0.3 B3: `ProcessBifCtx` is the per-slot context
passed through the BIF dispatch path, carrying `&mut ProcessTable`
and other scheduler state.

## Dependencies

The scheduler grew from a core-only run-queue (v0.2) into the runtime hub
that owns code loading, ports, sockets, logging, timers, and ETF boot
execution (v0.5/v0.6). The shipped non-dev dependency set:

Core execution + identity:
- `dreamvm-interp` (layer 7, same-layer allowed). Provides
  `SchedulingPolicy`, `LatencyPolicy`, `ProcessImpl<P>`,
  `Dispatcher<P>`, `InterpError`.
- `dreamvm-process` (layer 6). Provides `ProcessTable`, `ProcessStatus`,
  `SpawnOpts`, `ExitReason`, `ProcessPriority`. `Process` is no longer
  directly held in `Task<P>`; `ProcessTable` is the canonical record.
- `dreamvm-atom-table` (layer 5). Provides `AtomTable`, wrapped in
  `Arc<AtomTable>` and shared between `Scheduler` and `ProcessTable`.
- `dreamvm-ir` (layer 6). Provides `DreamModule` and bytecode types for
  module storage and entry-function resolution.
- `dreamvm-term` (layer 4). Provides `Term`, `Repr`, `AtomIndex`, `Pid`.
- `dreamvm-gc`. Provides `ForceCloseResourceDropHook` only -- the resource
  drop hook passed into `gc_minor`/`hibernate` at the slot-boundary GC
  path. (`gc_minor`/`gc_major`/`hibernate` themselves are methods on
  `ProcessHeap` from `dreamvm-process`, not symbols exported by
  `dreamvm-gc`.)
- `erly-symbols`, `erly-etf`, `erly-app-resource` (erly foundation).
  `Pid as ErlPid` is the canonical process identity key.

BIF + runtime surface dispatched through `ProcessBifCtx`:
- `dreamvm-bif-erlang` (layer 6). `BifTable` and the process-BIF registry.
- `dreamvm-bif-lists`, `dreamvm-bif-maps`. Higher-order BIF tables.
- `dreamvm-ets`. ETS registry + ETS BIF dispatch.
- `dreamvm-persistent-term`. Per-VM `PersistentTermTable` on `Scheduler`.

Boot, code loading, and I/O hub:
- `dreamvm-code-server`, `dreamvm-loader`. On-demand code loading on a
  cross-module dispatch miss (the `error_handler` auto-load hook).
- `dreamvm-port`. `PortTable` for `open_port`/`port_command`/etc. Each sibling
  table is constructed with the owning environment's shared typed
  `IoAccounting` and `EnvStore`; separate scheduler environments receive
  separate handles. `Scheduler::with_environment` is the internal typed seam
  for a curated initial environment; ordinary construction samples the host.
- `dreamvm-resources`. Resource table for `Repr::Resource` terms.
- `dreamvm-bif-inet`, `dreamvm-bif-ssl`. Owner-EOL socket/listener
  cleanup and the `gen_tcp`/`ssl` BIF surface.
- `dreamvm-logging`. Preloads `dreamvm_log_handler.beam` for the OTP logger.
- `dreamvm-timer`. Receive-after / timer wakeups.
- `dreamvm-etf`. Decodes `.boot` apply/kernelProcess ETF directives into
  Terms before spawning (unconditional since ADR 0012).
- `dreamvm-config`, `dreamvm-error`. `SchedulerInfo` config and the
  shared error type.

Async substrate:
- `tokio`, `futures-util`. See **Runtime stance** below for the precise
  shape of the async dependency.
- `thiserror`, `tracing`.

Dev-dependencies (test only):
- `dreamvm-loader`, `dreamvm-test-fixtures`, `dreamvm-test-harness`,
  `serde`, `toml` -- `.beam` fixtures, oracle loading, and TOML parsing
  for the integration + oracle suites.

## Tests

Two layers. **In-source unit tests** (114): constructed-input
invariants over the run-queue, pool, scheduler, and application
controller -- `queue` (16), `pool` (6), `lib` (50), and
`controllers/application` (42). **Integration tests** (30 binaries
under `tests/`): real-`.beam`-fixture and oracle-driven suites
exercising the scheduler end-to-end -- including `oracle_gc.rs`,
`fairness_oracle.rs`, `signal_propagation_oracle.rs`,
`system_monitor_hooks.rs`, `async_bif_trap.rs`, `port_bif_wiring.rs`,
and `autoload_code_path.rs`. The observability trace oracles live here
too: the per-chunk `trace_matchspec_oracle.rs` (O1),
`trace_o2_oracle.rs` (O2), `dbg_trace_smoke_oracle.rs` (O5), and the
consolidated `trace_oracle.rs` (O7) -- the latter reads the committed
`tests/oracles/trace_oracle.toml` (captured from OTP 29.0.1 by
`cargo xtask gen-trace-oracle`) and replays every scenario through DREAM,
asserting the normalized tracer-message sequence message-for-message.

The unit-test enumeration below covers the core run-queue/pool/scheduler
modules; the `controllers/application` and integration suites are listed
by file, not test-by-test.

### `queue` (16 tests)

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
- `remove_by_pid_scrubs_middle_entry` -- `remove_by_pid` deletes a PID
  from the middle of a priority lane.
- `remove_by_pid_absent_returns_false` -- removing a PID not in the queue
  returns `false`.
- `remove_by_pid_works_across_priority_lanes` -- removal targets the
  correct lane regardless of priority.
- `enqueue_front_places_pid_ahead_of_existing_normal_entry` -- front
  enqueue jumps the PID ahead of queued Normal entries.
- `enqueue_front_multiple_children_precede_existing_entry` -- multiple
  front enqueues use LIFO order among the front-enqueued children, and all
  precede the existing entry.
- `enqueue_front_works_for_high_priority` -- front enqueue is honoured
  in the High lane.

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

### `lib` (50 tests, top-level `Scheduler`)

The core scheduler invariants are listed below; the full set also covers
GC root-extent, autoload dispatch, halt/teardown, and signal-drain paths.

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

### `controllers/application` (42 tests)

Scheduler-side application-state tests: start-type policy, application-master
exit verdicts, environment bookkeeping, and node-teardown ordering. Production
BEAM application calls run through OTP's interpreted application controller.
Listed by suite rather than test-by-test.

Real `.beam` fixture integration ships in the `tests/` tree (29 binaries,
including the `gc_stress` and signal-propagation oracles). The `ring.beam`
multi-process reduction-count oracle remains deferred pending the K3
reduction-accounting cluster (see the K3 deferral below).

## Open questions

1. **ProcessImpl<P> context slot for B3 BIFs -- RESOLVED at v0.3.**
   `ProcessBifCtx` is a per-slot context struct passed through
   `BifTable::dispatch` carrying `&mut ProcessTable`, signal wakeups,
   and scheduler info. B3 BIFs mutate the table through the ctx.
   `Scheduler::arc_atom_table()` is still available for shared
   ownership use cases.

2. **GC trigger -- RESOLVED at v0.3 D2.** `Scheduler::run_one`
   calls `proc.heap.gc_minor(&roots, Some(&hook))` at every slot boundary
   (after the wakeup drain, before the spawn-intent drain). The
   `gc_minor` impl auto-escalates to `gc_major` per the same logic
   as `~/github/erlang/otp/erts/emulator/beam/erl_gc.c:800` --
   `if (GEN_GCS(p) < MAX_GEN_GCS(p) && !(FLAGS(p) & F_NEED_FULLSWEEP))`.
   The `ResourceDropHook` slot is wired to `ForceCloseResourceDropHook`
   (imported from `dreamvm-gc`), which closes any `Repr::Resource` term
   the GC collects so the wrapped Rust value drops deterministically. The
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

- **Node-down teardown sweep.** When an application master exit takes
  the node down, `apply_app_master_exit_policy` drives a controller teardown
  pass before the verdict is surfaced: `deliver_node_teardown` `exit(Master,
  shutdown)`s every remaining running master (newest-started first), and
  `run`/`run_entry` keep draining the pool so each app tree tears down (orderly
  `terminate/1`) before `NodeTerminated` is reported. Mirrors OTP
  `application_controller:terminate/2` (`application_controller.erl:1263`).
  `run`/`run_entry` no longer return on the *first* `NodeTerminated`; they record
  the first reason, drain, then surface it. Kernel `shutdown_func` and
  `shutdown_timeout` are applied by the scheduler's shutdown path before that
  drain.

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
  interim shape). v0.6-IN. C BEAM triggers GC from allocation-pressure
  sites (`test_heap`, list cons, map alloc, etc. via
  `HeapWordsLeft(p) < sz` checks at `beam_common.c` lines 1325, 1386,
  1654; entry point `erts_garbage_collect` at `erl_gc.c:953`), plus
  `erlang:garbage_collect/0,1` and hibernate. The slot-boundary trigger
  is an interim shape; the need-driven trigger lands when
  `dreamvm-gc.md` Open Q #4 (`gc_with_need(roots, hook, need: usize)`)
  resolves. Observable: more GC work than BEAM, plus
  `process_info(P, garbage_collection)` minor-GC counters that will
  not match BEAM until the K3 migration. Single-process oracles
  (factorial, ring, gc_stress) return integer values that are unaffected.

- **Root set passes the full `x_regs` array** (D2 interim shape).
  v0.6-IN. The trigger collects all 1024 X-register slots into the GC
  root set, plus the full Y-stack. C BEAM passes only the `live`-tagged
  subset (`objv = reg, nobj = live` at the call sites cited above).
  Observable: more clones + more old-gen survival pressure than BEAM.
  The root set narrows to the live-tagged subset when `dreamvm-interp`
  threads the `live` operand through (K3 work).

- **`erlang:garbage_collect/0` on self runs at the next slot boundary, not
  synchronously** (RESOLVED). OTP performs the collection "at once" in
  the BIF body via `erts_garbage_collect(BIF_P, 0, NULL, 0)` (`bif.c`
  `erts_internal_garbage_collect_1`; `erlang.erl`), with the caller's
  current live stack/registers as the root set. DREAM now reproduces this:
  `erlang:garbage_collect/{0,1}` (self) and `erts_internal:garbage_collect/1`
  set the caller's `ProcessFlags::gc_requested` (consumed by the
  slot-boundary GC) AND arm the table-level `pending_self_gc` one-shot. The
  interpreter's dispatch loop drains that flag after each instruction (a
  single bool read on `ctx.table`, no per-pid lookup) and yields the slot
  IMMEDIATELY -- before the trailing `deallocate`/`return` drop the caller's
  Y-stack frame -- via the already-wired `DispatchStep::Yield` suspension
  path. The slot-boundary GC then collects with the caller's live X-registers
  and Y-stack intact as roots, so frame-rooted data survives and a
  GC-triggered `large_heap` monitor fires correctly. The
  `system_monitor_large_heap_fires` integration test is un-`#[ignore]`'d and
  green. (The yield used explicit suspension, not budget-based preemption,
  so it did not depend on the `erlang:yield/0` preemption-wiring stub.)
  Residual: if the process *exits* in the same slot before the yield (it
  cannot -- the yield fires on the instruction after the GC call, before any
  `return`), the self-GC would not run; this case does not arise for the
  self path. OTP ref: `bif.c::erts_internal_garbage_collect_1`,
  `erl_gc.c:953`.

- **`system_monitor` `large_heap`/`long_gc` payload fields are partly
  approximate** (v0.6-IN). OTP's monitor message carries the full heap
  proplist (`old_heap_block_size, heap_block_size, mbuf_size, stack_size,
  old_heap_size, heap_size`, `erl_trace.c:1611-1618`). DREAM emits the
  correct *trigger* (the message fires exactly when OTP's
  `size >= erts_system_monitor_large_heap` check fires, `erl_gc.c:884-888`),
  and `mbuf_size = 0` is exact (no off-heap message buffers). But
  `heap_block_size`/`old_heap_block_size` collapse to the live size --
  DREAM's `Vec`-backed `ProcessHeap` has no separate allocated block size
  with free headroom -- and `stack_size = 0` because no Y-stack-depth
  accessor is exposed at the emit callsite. A process that receives the
  message and reads those fields sees under-reported values. Exact block/
  stack sizes need accessors on `dreamvm-process`/`dreamvm-gc`
  (cross-crate). See `run_loop/helpers.rs` `emit_gc_monitor_messages`.

- **`system_monitor` `busy_port`/`busy_dist_port` have no live trigger**
  (observability O3). DREAM has no port output-queue back-pressure: ports
  neither carry a busy-queue high/low watermark nor suspend a sending
  process (`dreamvm-port` writes are async-trap or blocking, never
  busy-suspending), so OTP's trigger condition -- a process *suspended* on
  a busy port (`erl_port.c::set_busy_port` -> `erts_suspend` ->
  `monitor_busy_port`) -- cannot arise. The observable surface IS landed:
  the options parse + round-trip through `system_monitor/2` (no badarg) and
  `run_loop/helpers.rs::build_busy_port_monitor_msg` builds the
  OTP-29.0.1-probed `{monitor, SusPid, busy_port|busy_dist_port, Port}`
  shape (pinned by `busy_port_monitor_message_shape_matches_otp`). A future
  port-back-pressure mechanism wires the call site; no message-shape work is
  then owed. Not a deferred TODO -- a principled "no mechanism to observe"
  gap (see `docs/design/beam-observability-surface.md` O3).

- **`system_monitor` `long_message_queue` is checked post-slot, not
  per-signal** (observability O3; behaviourally edge-equivalent). OTP
  checks the mailbox-length watermark at each enqueue / dequeue
  (`erts_chk_sys_mon_long_msgq_on`/`_off`,
  `erl_proc_sig_queue.h:1979-1993`). DREAM's `check_long_msgq`
  (`run_loop/helpers.rs`) checks the just-run process at the slot boundary,
  toggling the `ProcessFlags::msgq_mon_high`/`msgq_mon_low` armed flags so
  each edge fires exactly once. This catches the same crossings -- every
  mailbox-length change for a process happens while it runs (own receives)
  or wakes it (external send -> Waiting->Runnable + wakeup), so the next
  reduction slot observes the cross -- but the `{monitor, Pid,
  long_message_queue, true|false}` message is delivered at the next slot
  rather than the exact signal. The message *shape*, *edge semantics*, and
  *ordering* match OTP (fixture `system_monitor_long_message_queue`,
  OTP-29.0.1-probed `[true, false]`).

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

- **Owner-EOL socket/listener sweep.** `close_owned_ports` (the
  scheduler's process-exit cleanup helper) calls the TCP, UDP, and TLS owner
  sweeps under the same
  `tokio::runtime::Handle::try_current()` guard that already protects the
  `PortTable::close_ports_for_owner` call. All three sweeps run inside the same
  guard, so the tokio `Handle` is obtained exactly once per exit. The inet sweep
  passes the VM's `TcpRegistry`, `UdpRegistry`, and `TlsRegistry` explicitly;
  the TLS registry also owns that VM's client session caches. All use the same
  `dreamvm_term::Pid` wrapper of the
  dying process's `ErlPid`.

  The VM-owned `PrimSocketRegistry` sweep runs after that guarded block because
  raw `prim_socket` resources may exist without a tokio runtime. Its owner
  lookup and closure therefore cannot depend on `Handle::try_current()`.

  These calls are what make the sched crate depend on `dreamvm-bif-inet`
  (layer 6) and `dreamvm-bif-ssl` (layer 7, same-layer DAG, no cycle):
  both were added to `crates/dreamvm-sched/Cargo.toml` as direct path deps
  for this sweep. A `PortTable::close_ports_for_owner` call existed from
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
    is now wired here. Each mailbox `PortMessage` becomes `{Port, {data, B}}` /
    `{Port, eof}` / `{Port, {exit_status, N}}` / `{Port, closed}`. The
    `PortMessage::Exit(reason)` variant (natural child EOF without the `eof`
    option) is **not** a mailbox tuple: `deliver_port_exit_signal` routes it as
    a port-exit *signal*, reusing the process exit-signal trap/consume rule --
    `{'EXIT', Port, normal}` to a trapping owner (note `From` is the Port, not a
    Pid), silently consumed for a non-trapping owner on reason `normal`. The
    terminated port is then removed via `PortTable::remove_port` (OTP
    `terminate_port`). OTP: `erts/emulator/beam/io.c` `erts_deliver_port_exit`.

  Delivery uses `ProcessTable::send` (append-only; no status change) plus an
  explicit Waiting -> Runnable wake of a parked owner (the A4 park/unpark
  contract; a delivered message must unpark a parked owner). A message to an
  exited owner is dropped (OTP semantics). The port-owner pid is resolved from
  the recorded numeric id by scanning `iter_pids` (no by-id index at v0.4).
  Covered by `dreamvm-sched/tests/async_io_delivery.rs`.

  - **Boot-executor socket-poll cap.** `controllers/boot_executor::drive_until_exit`
    has its own drive loop (it predates and parallels `Scheduler::run`/`run_entry`).
    On `RunResult::Drained` with no `TrapWaiting` process but a pending
    `receive ... after` timer, it sleeps to the nearest timer deadline so the
    next `run_one` can `expire_timers`. That sleep stranded an in-flight socket
    payload: a `{tcp|ssl, ...}` delivery registered between the drain and a
    far-off `after` deadline was not redelivered until the timer fired (the
    Audit-round-2 boot-executor async-delivery race; the production boot path).
    The fix caps the nap to `SOCKET_POLL_INTERVAL_MS` (10 ms, matching the
    `park_for_io(10)` idle-poll idiom) **only when**
    `socket_delivery_registry().registration_count() > 0`, so the registry is
    re-drained promptly; with no registrations the full deadline sleep is
    preserved (the common idle case never busy-polls). Regression test:
    `boot_executor::tests::socket_delivery_not_stranded_behind_far_receive_after_deadline`
    (real `.beam` target parked in `receive ... after 60000`; a background-thread
    socket feed must wake it in well under 5 s, not at the 30 s retry-sleep
    budget).

  - **Boot-process group leader == `user` (B-CT-GL).** `BootExecutor::run`
    spawns the `dreamvm_boot_driver` process parentless, so it lands with no
    group leader and `group_leader/0` self-falls-back to its own pid. That is
    wrong for the OTP `-run`/`-s` boot-MFA process: under C BEAM its
    `group_leader()` is `whereis(user)` (the `user`/`user_drv` io server),
    inherited from `init`, which OTP starts *after* the kernel io tree is up.
    The self-GL is not cosmetic: the driver runs every `apply` directive inline
    (stable `self()`), so a directive that spawns a child which `io:format`s
    hands that child the driver's pid as its inherited GL; the child's
    io_request then targets a non-io-server pid that never replies and the tree
    wedges (the dominant Common Test blocker, and the old "B-RUN-DRAIN"
    symptom). **Invariant:** after the spawn, `BootExecutor::run` resolves
    `whereis(user)` (helper `resolve_user_io_server`) and sets the driver's
    `group_leader` to it. When `user` is not yet registered -- notably the
    `dreamvm_user_io:ensure_kernel_io` bring-up boot that *establishes* `user`
    -- the GL is left unset so the self-fallback (-> stdout fast path) holds;
    the daemon's `register_kernel_io_processes` runs that bring-up *before*
    dispatching `-run`/`-s`, mirroring OTP's io-server-before-`-run` boot order.
    The headless io server itself is `dreamvm_user_io` (a `Scheduler::new`
    fixture): its `reply/3` sends `{io_reply, ReplyAs, Reply}` to the **caller
    pid `From`** (not the ref tag `ReplyAs`), matching OTP `group:io_reply/3`,
    so `ProcessTable::send_with_token`'s `io_reply_waiters` interception fills
    the caller's trap slot (a reply to the bare ref routes through the alias
    table, misses the waiter, and is dropped -- the second half of the wedge).
    Regression tests: `boot_executor::tests::boot_process_group_leader_is_user`,
    `boot_process_child_io_format_does_not_wedge_under_user_gl`,
    `kernel_io_bring_up_boot_succeeds_with_no_user_yet`.

- **Blocking-I/O BIF trap/resume (K1).** `run_one` gains an
  `InterpError::Trapped { resume_ip }` arm: a process that called a blocking
  I/O BIF (`gen_tcp:accept/recv/send`, `ssl:*`) is parked in the **distinct
  `ProcessStatus::TrapWaiting` state** (NOT `Waiting`) with its IP set to
  `resume_ip` -- it does NOT `block_on` and wedge the scheduler thread.
  `TrapWaiting` is load-bearing: trap-park and receive-park have OPPOSITE wakeup
  semantics. A receive-parked process must wake on any message; a trap-parked
  process must NOT (its IP is past the call, X[0] is a placeholder, so a
  message/signal/DOWN arriving mid-trap would resume it with the placeholder
  `trap` atom instead of the real `{ok, _}`, a silent corruption squarely on
  the G1b path). Every Waiting -> Runnable wake (the message/signal-wakeup
  drains, `drain_table_signal_wakeups`, `deliver_to_mailbox`, and the
  `dreamvm-process` link/monitor/exit paths) gates on `== Waiting`, so
  `TrapWaiting` is skipped structurally. The message is still DELIVERED to the
  mailbox, only the premature wake is suppressed. The SOLE exit is
  `resume_completed_traps()`, run at the top of each slot (beside
  `deliver_async_io_messages`): it consumes trap candidates published by
  `ProcessTable::install_pending_trap`, validates that the owner is still
  `TrapWaiting` and carrying a `pending_trap`, and re-publishes futures that
  return `Poll::Pending`. It no longer scans every live process on no-op slots.
  It first **reaps** traps whose owner is no longer `TrapWaiting`
  (`async_bif::retain`). A process may have
  exited via any path (signal kill, table exit, node sweep) and its driver task
  may never complete, so this prevents a phantom pending trap from keeping the
  node loop active-yielding. It then drains `async_bif::drain()` and, for every
  trap whose driver task finished AND owner is still `TrapWaiting`, writes the
  result into `X[0]` and transitions it Runnable (the A4 contract).
  `set_current_pid` / `clear_current_pid` bracket the per-slot dispatch so a
  trapping BIF body can
  recover its own pid to arm its trap. An abnormal kill still terminates a
  trap-parked process (the kill path sets `Exiting`; the dispatch's reduction-
  boundary signal drain fires the kill at resume before the placeholder matters)
  and `close_owned_ports` cancels its trap; the `retain` reap is the robust
  backstop for any exit path. `has_pending_traps()` lets the node drive loop
  tell an idle node from one awaiting async I/O. Full convention:
  `docs/design/03-concurrency-run-loop.md`. The `NodeTerminated` early returns +
  `apply_app_master_exit_policy` calls are preserved in every exit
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

- **VM reduction statistics.** The schedule-out `spent` value is now folded
  into both `Process::reductions` and the VM's `RuntimeMetrics`; JIT regions
  participate because they decrement the same `fcalls`. Boundary GC and
  hibernate costs are likewise mirrored from their existing per-process
  charges. Scheduler-driven Rust hosts are deliberately NOT added: the current
  `DriveLedger` calls one dispatched mailbox message a "reduction", but that is
  diagnostic attribution only and does not drive preemption; a handler may do
  arbitrary work per message. Counting it in `statistics(reductions)` would be
  invented precision. Blocking/async completion work and resource-cap scans
  have the same rule: only their existing BIF/scan charge is counted; off-thread
  wall work is not. A native-host fairness budget is the prerequisite for
  including that path.

- **Signal wakeup path** (E2, v0.3). `Scheduler::run_one` now drains
  `proc_ctx.signal_wakeups` after the message-wakeup drain. Any Waiting
  process that received a signal (pushed via `Process::push_signal` by
  an F1 BIF during a slot) is transitioned Waiting -> Runnable and
  re-enqueued. OTP: `erts_proc_notify_new_sig` in `erl_proc_sig_queue.c`
  transitions receiving processes on signal enqueue; DREAM mirrors this
  at slot boundary. The `atom_table: &AtomTable` field added to
  `ProcessBifCtx` enables the signal drain loop in `dispatch_loop` to
  construct EXIT/DOWN message terms without a separate parameter.

- **`fcalls` boundary-op overshoot carried into the reduction tally**
  (multi-sched R4). LANDED. `Scheduler::run_one` resets
  `task.interp.fcalls = SLOT_BUDGET` at the top of every slot -- which is
  OTP-correct: C BEAM refreshes the per-process budget to a full
  `context_reds` on *every* schedule-in (`erl_process.c:10183`, `reds =
  context_reds`, then `p->fcalls = reds`), exactly as DREAM resets each
  slot. (An earlier reading of `beam_common.c:198` -- which sets `fcalls`
  at process *init* -- as "OTP carries the count forward, never refills"
  was a misread of OTP; verified against `erl_process.c:10100-10185`. The
  per-slot reset stays.) The sole divergence was the *accounting*: the
  boundary instruction or BIF of a slot can charge more reductions than
  remain, driving `fcalls` negative (`saturating_sub`). DREAM previously
  tallied `SLOT_BUDGET - max(0, fcalls)`, silently dropping that
  overshoot. OTP counts it: at schedule-out `actual_reds = context_reds -
  reds` where the leftover `reds` may be negative, so `actual_reds >
  context_reds` for an overshooting boundary op (`erl_process.c:10437`;
  same in the normal-scheduler `calls = REDS_IN - fcalls` path). R4
  removes the clamp -- `spent = (SLOT_BUDGET - fcalls).max(0)` in `i64`,
  so a negative `fcalls` widens the spend past the budget. N=1
  byte-identical: no `.beam` fixture asserts exact reduction counts (the
  `statistics(reductions)`/`exact_reductions` shape tests assert the
  `{Total, Delta}` tuple shape, not magnitudes). Unit-pinned by
  `boundary_op_overshoot_is_counted_in_reductions_r4` (a real cost-2-BIF
  loop whose slot boundary lands on the BIF charge; reds = 4002 > 4000;
  fails under the old clamp). OTP ref: `erl_vm.h:53` (`CONTEXT_REDS
  4000`), `erl_process.c:10183,10437`.

- **No differential oracle for signal propagation.** v0.6-IN.
  `signal_drain.rs` asserts on the exit-reason term (not just
  `Exception(pid, _)`), catching the F-0004 class of bug at unit level. A
  full ADR-0008 differential oracle -- `exit(Pid, die)` / `exit(Pid,
  kill)` / `exit(Pid, normal)` against `erl -noshell`, checking the
  reason reaching monitors -- needs `cargo xtask gen-signal-oracle` plus
  a committed `signal_oracle.toml` and `.beam` fixture. K3 oracle chunk.
  OTP ref: `erl_proc_sig_queue.c:4768-4779`, `erl_process.c:14265`.

- **Signal queue fixes (v0.6 batch).** Three items landed:
  (1) `Process.links` changed from `HashSet` to `BTreeSet` -- deterministic
  exit-propagation order matching C BEAM's AA-tree. (2) `Signal::Down` routed
  through the signal queue (not injected directly into the mailbox) --
  correct FIFO interleaving of DOWN with other queued signals. (3) `SignalQueue`
  two-queue priority model -- direct kill jumps the queue so a kill signal
  cannot be delayed by an arbitrarily-long queue of normal-priority signals.
  Tests: `dreamvm-process` (94 passing, 2 new kill-priority tests).
  The `monitor_down_does_not_wake_trap_parked_process` sched test updated
  to verify the DOWN is in the signal queue (not the mailbox) while parked.

## Definition of done

- `Pool<LatencyPolicy>` and `Scheduler` types defined and building.
- Run queue: enqueue, dequeue, reenqueue, park, wake.
- Reduction-budget reset: `fcalls` set to `SLOT_BUDGET` at slot start
  (interim shape; K3 will replace with carry-forward + reduction-oracle).
- Status updated in `ProcessTable` after each slot; GC trigger wired at
  v0.3 D2 (per Open Q #2 above: slot-boundary call to
  `proc.heap.gc_minor(&roots, Some(&hook))` with auto-escalation to major).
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
- 114 in-source unit tests + 29 integration/oracle binaries passing
  (see the Tests section). The `system_monitor_large_heap_fires`
  integration test is now un-`#[ignore]`'d and green: the
  `garbage_collect/0` deferred-GC bug is fixed (self-GC BIFs arm an
  immediate slot-yield so the GC collects with the caller's live frame --
  see the synchronous-self-GC item above).
- Gates: `cargo fmt -p dreamvm-sched -p dreamvm-process`,
  `cargo build -p dreamvm-sched`,
  `cargo clippy -p dreamvm-sched --all-targets -- -D warnings`,
  `cargo test -p dreamvm-sched`, `cargo test -p dreamvm-process`,
  `cargo xtask check-layers` -- all green.

### ADR 0005 release-readiness checklist

1. Every Scope-section public-API claim exists in code (functions named,
   error variants reachable). RunResult's 7 variants, the `Scheduler`/
   `Pool` surface, and the dependency inventory are reconciled with the
   shipped crate.
2. Every Definition-of-done bullet is shipped or moved to a deferral.
3. Tests enumerated match the shipped surface (counts reconciled above).
4. Dependencies documented match `Cargo.toml`.
5. BEAM-compat deviations are listed and each carries a v0.6 disposition.
6. Open questions are resolved or carry a real engineering reason.
7. Runtime stance reflects the actual async substrate.

## Performance budget

These are **targets, not measured baselines.** The crate ships no
`benches/` directory; the numbers below are design budgets pending an
in-crate Criterion harness. They must not be cited as verified
measurements until that harness lands and records a baseline.

- Scheduler overhead per reduction slot (target): under 500ns (run queue
  dequeue + dispatcher drive + re-enqueue).
- Spawn throughput (target): from the `ring.beam` acceptance workload.
- GC trigger latency: see `dreamvm-gc` performance budget.

### ring localisation note (2026-06-14): per-slot overhead is amortised

A profiling pass found that the `ring` workload runs **~50-90 token hops
per `run_one` slot** (the 4000-reduction budget lets each process run
many `receive`/`send`/tail-call cycles before yielding):
`ring(100,1000)` = 100 000 hops drained in 1 103 slots. Consequence: the
per-slot scheduler overhead this budget targets (the `ProcessBifCtx`
rebuild, the trace/profile hooks, the heap arena bracket) is divided
across ~90 hops and is **not** ring's bottleneck. An interleaved A/B
that cached the two per-slot `RwLock<Arc<_>>` reads (`init_args` +
dispatch table) behind a generation counter and gated the unconditional
`system_profile` emits behind an `AtomicBool` moved single-thread
`ring(2000,2000)` by +0.4% (within noise) and was reverted under the
"keep only what helps" discipline. ring's per-hop cost lives in the
dispatch loop (`dreamvm-interp`) and the per-message heap copy
(`dreamvm-gc`/`dreamvm-term`), not in sched/process spawn-or-hand-off
code. See `docs/perf/status.md`
("ring lever localisation"). The per-slot `RwLock` reads remain a real
(if currently immaterial) N>1 contention point; revisit them only with a
multi-scheduler contention measurement, not a single-thread perf goal.

2026-07-07 amendment: the amortisation conclusion was true for the
`ProcessBifCtx` rebuild and lock reads, but a fresh amplified `ring` profile
found two unrelated per-slot drains with work proportional to the live process
count: parked `check_process_code` introspection and async-BIF trap completion.
Both now use `ProcessTable` value-scan helpers (`pids_with_pending_introspect`
and `pids_with_pending_traps`) so no-op slots clone only matching pids. Focused
release A/B on `ring:run/2 1000 50000` moved 1.562s -> 259.5ms. The post-fix
profile still shows the value scans themselves on top, so an index or counter
for pending slot work is the follow-on candidate if the full throughput row
keeps `ring` at the top.

2026-07-08 amendment: the pending-work index landed. Spawn intents,
introspection requests, and async traps publish PIDs at mutation time, and the
scheduler drains those candidate queues instead of scanning the process table.
Focused release A/B on `ring:run/2 1000 50000` moved the previous committed tip
from 0.238s median to 0.100s median. Hardware counters dropped instructions
from about 3.23B to 0.84B. See
`docs/perf/runs/scheduler-pending-work-index-2026-07-08.md`.

## Runtime stance

The dispatch core is synchronous: `run_one` drives the interpreter for a
slot without `await`. ADR 0002's sans-io rule binds the foundation,
protocol, and codec tiers; the scheduler is layer 7 and is the runtime
boundary where the synchronous core meets the async substrate, so it
depends on `tokio` directly.

Where tokio appears, and why:
- **Park / wakeup.** `park_until_next_timer` and `park_for_io`
  (`run_loop/mod.rs`) use `tokio::select!` over `tokio::time::sleep` so an
  idle scheduler wakes early on port data or a receive-after timer instead
  of busy-looping. This is the async edge of `Pool::wake`.
- **Dist + I/O notify.** `SchedulerIo` owns `Arc<tokio::sync::Notify>`;
  the public `dist_inbox_notify()` accessor returns it so the node layer
  can wake the scheduler when a distribution event lands.
- **Owner-EOL cleanup.** `close_owned_ports` reaches the current tokio
  runtime via `Handle::try_current()` to drive socket teardown.
- **Trap futures.** `futures-util::noop_waker_ref` polls per-process
  `TrapFuture`s for blocking-I/O BIFs (the K1 trap/resume arm).

The discipline that *does* hold: no `Handle::block_on` inside a BIF body
(it would freeze every BEAM process on the scheduler thread). Genuine
async BIFs return `BifReturn::Trap(future)`; sync syscalls wrapped in
tokio types use `std::net` directly. See `docs/stewardship/resilience.md`
and ADR 0012's amendment of ADR 0011.

### Simulation-readiness invariant (accidental determinism)

The shipped substrate is *near* simulation-ready almost by accident: a
clock-free timer wheel, a single time epoch, per-scheduler ownership of
mutable state, and explicit cross-scheduler channels rather than shared
mutable globals. That property is worth protecting deliberately, because
it is what would make a deterministic-replay / simulation harness
tractable later, and it is cheap to keep but expensive to reconstruct
once lost.

Standing invariant for new scheduler-owned code:

- **Time is a parameter, never ambient.** Take `now` as an argument or
  route through `dreamvm_timer`'s clock; do not call the wall clock from
  inside scheduler-owned logic.
- **Effects travel named channels.** Cross-scheduler communication uses
  the explicit channel/notify seams, not shared mutable statics.
- **No ambient randomness in scheduler-owned state.** Seed and thread any
  randomness explicitly; a scheduler decision must be reproducible from
  its inputs.

New substrate work that violates these does not "break" anything
observable today, which is exactly why the erosion is silent -- flag it
in review the same way a layer-rule violation is flagged.
