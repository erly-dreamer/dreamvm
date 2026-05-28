# dreamvm-process

Status: ready
Milestone: v0.2 (grew at v0.3 E2: signal queue separation); v0.4 (G1c monitor-ref re-key, G1f link wakeups, G2-main rename)
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The BEAM process lifecycle for DREAM. Owns spawn, link, monitor,
exit, and hibernate: everything that makes a DREAM process a first-
class BEAM process. PID identity wraps `erly_symbols::Pid` per ADR
0004; DREAM does not fork PID identity. At v0.2, processes run on
a single latency pool; multi-pool scheduling and distribution-aware
process registry are deferred to v0.3+.

## Design background

BEAM processes are the unit of concurrency and fault isolation. Each
process has a PID, a private heap, a mailbox, a link set, and a
monitor table. The lifecycle covers: spawn (allocate heap + mailbox,
assign PID, enqueue for scheduling), normal exit (flush mailbox,
notify links and monitors, reclaim heap), abnormal exit (propagate
exit signal along links, deliver DOWN messages to monitors), and
hibernate (suspend, GC the heap to minimum, await a message). v0.2
ships the complete BEAM-faithful lifecycle for a single-pool VM;
distribution-aware operations (remote spawn, remote link, remote
monitor) are deferred to v0.3 when `dreamvm-distribution` lands.
PID identity uses `erly_symbols::Pid` as the canonical identifier
(ADR 0004); DREAM wraps it in `dreamvm_term::Pid` but does not
redefine it.

### Process state structure (v0.2 concrete layout)

`Process` holds all BEAM-observable fields:

- **pid** (`dreamvm_term::Pid`): canonical identity wrapping `erly_symbols::Pid`.
- **parent** (`Option<erly_symbols::Pid>`): spawner's pid; `None` for the root.
- **heap** (`dreamvm_gc::ProcessHeap`): generational copying GC heap.
- **mailbox** (`dreamvm_mailbox::Mailbox`): FIFO with BEAM selective-receive.
- **links** (`HashSet<erly_symbols::Pid>`): bidirectional link set (local PIDs only at v0.2).
- **monitors_out** (`HashMap<ErlRef, ErlPid>`): monitors this process placed on others. Keyed by the ref issued at `monitor` time; lookup is by ref.
- **monitors_in** (`HashMap<ErlPid, ErlRef>`): monitors others placed on this process. Keyed by observer PID; one entry per observer at v0.2 (multi-ref-per-observer deferred with the signal queue, v0.3+).
- **flags** (`ProcessFlags`): `trap_exit`, `min_heap_size`, `priority`.
- **status** (`ProcessStatus`): `Created | Runnable | Running | Waiting | Hibernated | Exiting(reason) | Exited`.

`ProcessImpl<P>` in `dreamvm-interp` (layer 7) holds execution state (registers, instruction pointer, `fcalls`). The scheduler (B2, layer 7) composes both. This keeps `dreamvm-process` at layer 6 without a layer violation.

### Signal handling at v0.3 (E2: signal queue separation)

Each `Process` now carries a `SignalQueue` (separate from the `Mailbox`).
Typed signals (`Exit`, `Down`, `Monitor`, `Link`, `Unlink`) arrive via
`Process::push_signal` and are drained preemptively at `LoopRec` dispatch
boundaries by the interpreter before the message scan. Conversion rules:

- `Exit` (kill): bypasses trap_exit; process dies with reason `killed`.
- `Exit` (normal, trap_exit=false): silently consumed.
- `Exit` (normal, trap_exit=true): `{'EXIT', From, normal}` into mailbox.
- `Exit` (abnormal, trap_exit=false): process transitions to `Exiting`.
- `Exit` (abnormal, trap_exit=true): `{'EXIT', From, Reason}` into mailbox.
- `Down`: `{'DOWN', Ref, process, Pid, Reason}` into mailbox (always).
- `Monitor`: record incoming monitor in `monitors_in`.
- `Link`: insert from-pid into `links`.
- `Unlink`: remove from-pid from `links`.

OTP citations: `handle_exit_signal` line 4633, line 4741 (trap_exit gate),
`erl_proc_sig_queue.c:1762` (EXIT shape), `erl_proc_sig_queue.c:1767`
(DOWN shape), `erl_process.h:1643` (F_TRAP_EXIT). Signal taxonomy:
`erl_proc_sig_queue.h:176-182` (ERTS_SIG_Q_OP_* constants).

The v0.2 synchronous dispatch path (`ProcessTable::exit_process` calling
`SignalDispatch::deliver_exit_signal` directly) continues to serve the
existing exit-propagation use case until F1 migrates process BIFs to the
signal-push API.

Deferred: cross-node EXIT/DOWN propagation (C2 dist work); signal priority
ordering beyond FIFO; async multi-scheduler outer queue (v0.5+).

### BEAM-compat citation

Exit signal semantics cited from OTP source:

- `erl_proc_sig_queue.c::handle_exit_signal` (line 4633) -- routing table.
- Line 4741: `if (c_p->flags & F_TRAP_EXIT)` -- trap_exit check.
- Line 1762: `s_message = TUPLE3(hp, am_EXIT, s_from, s_reason)` -- EXIT shape.
- Line 1767: `s_message = TUPLE5(hp, am_DOWN, s_ref, from_type, s_from, s_reason)` -- DOWN shape.
- `erl_process.h` line 1643: `#define F_TRAP_EXIT (1 << 22)`.

## Scope

- `Process` struct: PID, heap (`dreamvm-gc::ProcessHeap`), mailbox
  (`dreamvm-mailbox::Mailbox`), link set, monitor table, process
  flags, status, signal queue (`signal_queue::SignalQueue`).
- `ProcessTable`: in-VM process registry. Coordinates spawn, exit
  propagation, link/monitor dispatch at v0.2 (single-scheduler).
- `PidGenerator`: monotonically-increasing local PID counter. Issues
  `erly_symbols::Pid` values per ADR 0004.
- `ExitReason`: `Normal | Abnormal(Term) | Kill` -- the three routing
  cases the signal dispatch logic needs (BEAM-faithful).
- `MonitorRef`: handle returned by `monitor`, used by `demonitor`.
- `Signal`: typed signal enum (`Exit`, `Down`, `Monitor`, `Link`,
  `Unlink`). OTP signal taxonomy per `erl_proc_sig_queue.h:176-182`.
- `SignalQueue`: per-process `VecDeque<Signal>` wrapper with
  `push/pop/is_empty` API. (v0.3 E2)
- `Process::push_signal`, `next_signal`, `has_pending_signals`. (v0.3 E2)
- Spawn: allocate a `Process`, assign a PID, return PID to caller.
- `spawn_link`: atomic spawn-and-link closing the spawn-link race.
- Exit (normal): silently consumed by non-trapping linked processes.
- Exit (abnormal): propagates via link set; trap_exit converts to message.
- `kill` exit: bypasses trap_exit; delivered as `killed` reason.
- Link / unlink: bidirectional; idempotent; self-link is no-op.
- Monitor / demonitor: unidirectional; `demonitor(flush)` removes pending DOWN.
- DOWN delivery: `{'DOWN', Ref, process, Pid, Reason}` to monitor observers on exit.
- Hibernate: full GC (via `ProcessHeap::hibernate`), status -> `Hibernated`.
- `process_flag/2`: `trap_exit` (BEAM-faithful), `min_heap_size` (sets initial heap), `priority` (accepted, no scheduling effect at v0.2).

## Out of scope

### Out of domain

- **Scheduler run queues and preemption.** `dreamvm-sched` owns
  the queues and the reduction-budget preemption loop.
  `dreamvm-process` hands a `Process` struct to the scheduler;
  scheduling policy is not here.
- **Remote spawn / remote link / remote monitor.** Distribution is
  `dreamvm-distribution` (v0.3). `dreamvm-process` owns local
  lifecycle only; remote operations layer on top.
- **ETS table ownership by process.** ETS lives in
  `dreamvm-ets` (v0.3); the process death hook that unlinks ETS
  tables is wired at v0.3.
- **Port lifecycle.** Ports are `dreamvm-port` (v0.3). Process
  death handling for open ports is deferred to that crate.
- **Interpreter execution state** (registers, instruction pointer,
  `fcalls`). Lives in `dreamvm_interp::ProcessImpl<P>` (layer 7).

### Deferred (with engineering reason)

- **Full OTP signal queue** (separate FIFO per process, drain at
  receive boundaries). LANDED at v0.3 E2: `Process::signal_queue`
  (`SignalQueue`), `push_signal`, `next_signal`, `has_pending_signals`.
  Drain at `LoopRec` boundaries in `dreamvm-interp`. Remaining deferred
  items: cross-node EXIT/DOWN (C2 dist), signal priority ordering
  beyond FIFO, async multi-scheduler outer queue (v0.5+).
- **Priority scheduling with effect.** v0.3+. Engineering reason:
  the multi-queue scheduler that runs high/low/normal/max queues
  separately is a v0.3 `dreamvm-sched` concern.
- **Remote process operations.** v0.3. Engineering reason:
  `dreamvm-distribution` defines the wire format and node reference
  model; remote spawn / link / monitor cannot be implemented
  faithfully before that.
- **Multi-ref-per-observer monitor tracking** (multiple monitors
  from the same observer, each with a distinct ref). v0.3 signal
  queue defers this. Engineering reason: full tracking requires the
  signal queue to distinguish which ref a DOWN corresponds to on
  delivery; the synchronous v0.2 path uses a one-ref-per-observer
  simplification that is correct when signals are not reordered.
- **Differential oracle for exit / DOWN signal ordering.** C3
  chunk. Engineering reason: oracle entries for signal delivery
  require atom/tuple term notation (C2 chunk).
- **`set_exception` / `charge_reductions` on Process.** Lives in
  `dreamvm_interp::ProcessImpl<P>`. Engineering reason: those fields
  (the interpreter exception state and `fcalls`) live in the
  interpreter's struct at layer 7; B3 (`dreamvm-bif-erlang` rewrite)
  will use them there. Adding them to `dreamvm-process` (layer 6)
  would duplicate state the scheduler must sync, adding complexity
  without benefit.
- **`Term::NON_VALUE` constant.** In `dreamvm-term`. B3 adds it
  there if not already present.
- **`Atom::from_static("rust_panic")`.** `erly-symbols::Atom` only
  has `from_utf8` / `from_latin1` / `from_str`. Adding `from_static`
  is an erly-symbols cross-project change; the orchestrator handles
  that. B3 can use `"rust_panic".parse::<Atom>().unwrap()` as a
  temporary bridge until `from_static` lands upstream.

## Definition of done

- `Process` struct defined with PID, heap, mailbox, link set,
  monitor table, flags, status. Status: complete.
- `ProcessTable` with spawn, send, link, unlink, monitor, demonitor,
  exit propagation, hibernate. Status: complete.
- `PidGenerator` issuing unique monotone PIDs. Status: complete.
- Exit signal propagation along links is BEAM-faithful (trap_exit
  flag honoured, kill bypasses trap_exit). Status: complete.
- `DOWN` message delivery on monitored process exit. Status: complete.
- `process_flag/2` for `trap_exit` and `min_heap_size` implemented;
  `priority` accepted without effect. Status: complete.
- Constructed-input unit tests: 51 + 7 signal_queue tests covering all above.
  Status: 58/58 passing. (7 new tests added at E2)
- Signal queue (E2): `Signal` enum, `SignalQueue`, `push_signal`,
  `next_signal`, `has_pending_signals`. Status: complete.
- [x] ADR 0005 7-item release-readiness checklist (Z3 walk: clean).

## Performance budget

- Spawn: under 5 microseconds per process (heap alloc + PID
  assignment + mailbox init + scheduler enqueue).
- Spawn throughput baseline: criterion harness (C4 chunk).
- Exit / signal delivery: O(|links| + |monitors|) per process;
  acceptable for BEAM-scale link fan-out.

## Test strategy

- **Constructed-input tests**: all 51 tests in `src/`.
  - `pid_gen`: PID uniqueness and monotonicity.
  - `process`: fresh-process field invariants.
  - `signals`: link/unlink, monitor/demonitor, exit delivery
    (all four routing cases + kill), process_flag, hibernate.
  - `table`: spawn, spawn_link, send, link, unlink, monitor,
    demonitor, exit propagation (normal/abnormal/monitor-DOWN),
    hibernate.
- **Real fixtures**: a `ring.beam` fixture (C1 chunk) exercises
  spawn + send + receive end-to-end; a link-failure `.beam` fixture
  for exit propagation.
- **Differential tests against C BEAM**: C3 chunk. EXIT and DOWN
  signal semantics verified against OTP on the link / monitor
  fixtures.

## Runtime stance

Sans-io at v0.2. Process state transitions are synchronous; the
scheduler drives them. No `tokio` in this crate. Per ADR 0002, the
core process model is sans-io; async I/O adapters live in separate
crates.

## Dependencies

- `dreamvm-term` (workspace dep). `Pid`, `Ref`, `Term` for identity and messages.
- `dreamvm-mailbox` (workspace dep). Per-process message queue.
- `dreamvm-resources` (workspace dep). Imported; drop hook wiring
  deferred to when `ResourceRef` terms need cleanup on exit.
- `dreamvm-gc` (workspace dep). Per-process heap.
- `dreamvm-atom-table` (workspace dep). Atom interning for EXIT/DOWN
  message construction (atom literals `EXIT`, `DOWN`, `process`,
  `normal`, `killed`).
- `dreamvm-error` (workspace dep). `Exception` type; used by B3's
  runtime hooks (not directly consumed in this crate yet).
- `erly-symbols` (workspace dep). `erly_symbols::Pid`, `erly_symbols::Ref`
  as canonical identity types per ADR 0004.

## BEAM-compat deviations

- **Signal drain only at `LoopRec` boundaries** (E2, v0.3). DREAM drains the
  per-process signal queue exclusively at `Instruction::LoopRec` dispatch
  boundaries, before the mailbox scan. A CPU-bound process with no receive
  expression will not see incoming signals (Exit, Monitor, Link, Unlink, Down)
  until it enters a receive. C BEAM checks signals at multiple boundaries:
  `erts_proc_sig_receive_helper` is called at the `loop_rec__` label when the
  inner queue is empty (`msg_instrs.tab:88`), and a separate signal-fetch
  (`erts_proc_sig_fetch`) runs in the `do_schedule` preemption path when
  `FCALLS <= neg_o_reds` (`msg_instrs.tab:69-71`). In C BEAM, reduction-budget
  exhaustion therefore triggers a signal check even without a receive; DREAM
  does not yet do this. The deviation is bounded: v0.3 processes either finish
  within one slot (factorial, ring workers) or are blocked in a receive (the
  common concurrent case). The gap narrows when `dreamvm-interp`'s preemption
  hook gains additional signal-check boundaries, which is a v0.4+ growth item.
  OTP citations: `msg_instrs.tab:69-71` (`do_schedule` branch on budget
  exhaustion), `msg_instrs.tab:88` (`erts_proc_sig_receive_helper` call at
  `loop_rec__`), `beam_common.c:1587` (`erts_proc_sig_fetch` in the hibernate
  path).

## Open questions

- **`dreamvm-resources` is listed as a dependency but not actively
  used at v0.2.** The `ResourceDropHook` connection between GC and
  the resource registry is wired by the scheduler (B2) when it
  passes `Option<&dyn ResourceDropHook>` to `gc_minor`. At v0.2,
  the process crate imports `dreamvm-resources` to declare the
  dependency for Cargo and to avoid a future circular dependency when
  the wiring lands. If this causes Cargo warnings, the dependency
  should remain: the scope design requires it.
- **`min_heap_size` as a live-heap floor.** At v0.2 the flag sets
  the initial heap capacity but is not enforced as a post-GC floor.
  The `gc_with_need(roots, hook, need: usize)` API proposed in
  `docs/crates/dreamvm-gc.md` Open Questions would be the natural
  hook. Flag for the B2 scheduler integration or C4 benchmark pass.
- **Concurrent `ProcessTable`.** v0.2 table uses a plain `HashMap`
  (single-scheduler). v0.3+ multi-pool operation needs a sharded
  concurrent map or per-process `RwLock`. Flag for the v0.3 kickoff.
- **`ProcessTable::monitors_in` single-ref-per-observer limitation.**
  Multiple monitors from the same observer (each with distinct refs)
  are collapsed to the last ref. The v0.3 E2 signal queue landed without
  addressing this: `monitors_in` remains `HashMap<ErlPid, ErlRef>` (one ref
  per observer). Multi-ref tracking requires changing the map to
  `HashMap<ErlPid, Vec<ErlRef>>` and teaching the DOWN delivery path to
  iterate all refs for an observer. Deferred to v0.4, where
  `dreamvm-distribution` cross-node monitor refs introduce a concrete
  forcing consumer: a process monitored by the same remote node twice with
  different refs would silently drop one DOWN today. The single-scheduler
  v0.3 workload is bounded (gen_server does not monitor itself more than
  once), so the gap is low-risk until v0.4.
- **Exit-propagation order is non-deterministic at v0.2.**
  `links` is a `HashSet<ErlPid>`, so propagation order across the link
  set is hash-randomised. BEAM uses `erts_link_tree` (an AA-tree keyed
  by pid) which gives stable iteration order. The v0.2 differential
  oracle (C3) may surface this as a divergence. Two paths forward at C3:
  (a) Replace `HashSet` with an order-preserving container (e.g.,
  `IndexSet` or `BTreeSet` keyed by pid) -- a single-type change.
  (b) Accept the divergence and document it in a `BEAM-compat deviations`
  section -- only acceptable if the oracle's framing is broad enough that
  order-randomised iteration is within tolerance.
  Decision deferred to C3 when the oracle runs.
- **Multi-monitor partial tracking.**
  If observer X calls `monitor(Y)` twice (refs R1 then R2),
  `observer.monitors_out` ends up with `{R1->Y, R2->Y}` but
  `target.monitors_in` has only `X->R2`. On Y's exit, the observer
  gets one DOWN (with R2). Demonitor of R1 leaves a stale
  `monitors_out` entry pointing to a no-longer-tracked ref. v0.2
  declares one-ref-per-observer, but the partial tracking is worse
  than either fully tracking (v0.3+ signal queue) or fully refusing
  the second monitor. Fix at v0.3 when the signal queue lands; for
  v0.2 the impact is bounded to the observer's view of its own
  `monitors_out` (no BEAM-observable misbehaviour in the single-
  scheduler context).
- **`spawn` vs `spawn_link` return type asymmetry.**
  `spawn` returns `ErlPid`; `spawn_link` returns `Option<ErlPid>`.
  The `None` case is "parent not in table" -- a programmer error inside
  the VM. Consider making `spawn_link` panic or return `Result` for
  consistency. Cosmetic; revisit when B2 lands and the call sites are
  real (not test-only).
- **`Process` pid accessors.**
  There are three ways to get the pid from a `Process`: `pid` (field,
  a `dreamvm_term::Pid`), `canonical_pid()` (returns `&ErlPid`), and
  `pid.inner()` (the underlying `erly_symbols::Pid`). Mildly confusing
  duplication. Pick one shape with rationale, or document the layered
  intent, before B2 adds more call sites.

### Post-mortem follow-ups (v0.5 pickup)

Items deferred from v0.3/v0.4 that need v0.5 attention.

- **Unbounded signal queue** (post-mortem D). `VecDeque<Signal>` --
  malicious peer or buggy supervisor can flood -> OOM. OTP has
  `max_heap_size` per-process to bound this. v0.4-5 hardening item
  alongside the multi-tenant primary landing.
- **`pending_signal_wakeups` name lies** (post-mortem #6 from
  earlier list). C2 fix-pass reused it for message-arrival wakeups;
  both routes are correct but the name doesn't reflect what it
  carries. Rename to `pending_wakeups` is overdue (mechanical;
  ProcessTable + scheduler + dist/router call sites).
- **`erly_symbols::Pid` allocation atomicity under multi-scheduler
  spawn pressure** (post-mortem H). Whether `Pid::new` uses
  `AtomicU64::fetch_add` vs a Mutex is untested. ABA semantics on
  creation-counter rollover also not exercised. Owned by the erly
  project (`~/projects/erly/crates/erly-symbols/`); cross-ref here
  because multi-scheduler spawn pressure is the forcing consumer.
