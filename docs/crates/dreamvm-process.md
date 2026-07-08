# dreamvm-process

Status: ready
Milestone: v0.2 (grew at v0.3 E2: signal queue separation); v0.4 (G1c monitor-ref re-key, G1f link wakeups, G2-main rename); v0.5 K1 (ProcessStatus::TrapWaiting -- distinct blocking-BIF trap-park state); post-v0.5 (Process.pending_trap + TrapFuture alias for the trap-state-on-process refactor; monitors_out two-half cleanup invariant documented); v0.6 (Process.initial_call for process_info initial_call key; signal queue fixes: HashSet->BTreeSet for links, Signal::Down through queue, kill priority two-queue, SignalQueue::flush_down_signal; Chain B trace flags: ProcessFlags::trace_flags + tracer + trace_flags module); v0.6 process-model batch (async unlink: Signal::UnlinkAck + links_unlinking + next_unlink_id; ExitStatusReason exported; process_flag real semantics: error_handler/max_heap_size/fullsweep_after/min_bin_vheap_size/message_queue_data on ProcessFlags); v0.6 audit pass (scope-doc resync to live code; SpawnDefaults-mutating tests serialised via a test-local mutex to kill a parallel-run race; oracle DOWN/demonitor-flush entries rewired through the live ProcessTable::exit_process signal-queue path)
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
  OTP-sized at `INITIAL_HEAP_SIZE` = 233 words (~1.8 kB); the young/old cons
  `Region`s start empty (0 slabs until the first cons), so an idle process pays
  ~0 for the arena. **Per-process footprint (measured 2026-06-14):** `Process`
  itself is `size_of` ~1392 B; the dominant per-process heap cost was NOT here
  but in the interpreter's eager 1024-slot X-register `Vec` (~8 kB) and -- before
  it was fixed -- a per-process deep clone of the global `BifTable` (~126 kB).
  Per-process RSS dropped ~174 kB -> ~11.5 kB once the BIF-table clone was
  shared via `Arc`. See `docs/crates/dreamvm-interp.md` (`ProcessImpl::bif_table`
  / `x_regs`) and `docs/perf/status.md`.
- **mailbox** (`dreamvm_mailbox::Mailbox`): FIFO with BEAM selective-receive.
- **mailbox_tokens** (`VecDeque<Option<Box<SeqTraceToken>>>`): the per-message
  seq_trace token, positionally parallel to `mailbox`. The token is `Box`ed so
  each slot is one pointer (8 bytes), matching the 8-byte `Term` slot in
  `mailbox`. seq_trace is OFF for almost every message, so almost every slot is
  `None` (a null pointer) -- free to push, and the `Some` heap allocation is
  paid only when seq_trace is actually active. Boxing was a measured fan-out
  envelope win: an unboxed `Option<SeqTraceToken>` is 64 bytes (the niche-packed
  token), making the token queue 8x the per-message memory traffic of the
  mailbox and allocating 8x the bytes on each fresh mailbox's first-push
  realloc; one publish to N subscribers pays that N times. Boxing cut the
  send-envelope microbench (`benches/send_envelope.rs`, immediate payload so the
  copy is a no-op-shaped word copy) ~17% at fan-out 64 and ~10% at fan-out 256
  under `--features unsafe-arena`. OTP carries the token inline on the off-heap
  `ErlMessage` (`ERL_MESSAGE_TOKEN`) with no per-message cost when it is
  `am_undefined`; the box gives DREAM's parallel queue the same "free when
  absent" property. `push_with_token` / `consume_current_message_token` still
  take and return an owned `Option<SeqTraceToken>`; the box is an internal
  storage detail (re-boxed on push, unboxed on consume). **Invariant:** element
  `mailbox_tokens[i]` is the token of `mailbox[i]`; the two queues stay the same
  length AND aligned by index. They are pushed together (`push_with_token`) and
  removed at the SAME index together. The receive path uses
  `Process::consume_current_message_token()`, which removes the matched message
  at the mailbox **save pointer** and the token slot at the same index in one
  call -- so a selective receive that skips K messages installs the token of
  `mailbox[K]` (the matched message), not `mailbox[0]`. This matches OTP, which
  reads the token from the message at the save pointer
  (`SEQ_TRACE_TOKEN(c_p) = ERL_MESSAGE_TOKEN(msgp)` with
  `msgp = erts_msgq_peek_msg(c_p)` == `*c_p->sig_qs.save`,
  `emu/msg_instrs.tab:179` + `erl_proc_sig_queue.h:2302`). The demonitor-flush
  path (`flush_down_message`) preserves the same alignment by zipping the two
  queues and re-pushing surviving pairs. Do NOT reintroduce a `pop_front`-based
  token consume -- that desyncs token and message whenever `save_ptr > 0`.
- **links** (`BTreeSet<ErlPid>`): bidirectional link set, ascending pid
  order to match C BEAM's `erts_link_tree` (AA-tree) iteration order. Local
  PIDs at v0.2; remote-pid links land with the dist work.
- **monitors_out** (`HashMap<ErlRef, ErlPid>`): monitors this process placed on others. Keyed by the ref issued at `monitor` time; lookup is by ref. Holds both local-pid and remote-pid targets (dist monitor/2 adds remote refs). **Cleanup contract (two-half invariant):** on watcher exit, local-pid refs are cleaned up by `ProcessTable::exit_process`; remote-pid refs are cleaned up by `DreamNode::exit_local_process`. The two halves are SEPARATE by design -- do NOT merge them. A `table.get_mut(remote_pid)` silently returns `None` (the remote process is not in the local table); this is correct, not a bug. See `docs/crates/dreamvm-node.md` for the `DreamNode::exit_local_process` hook.
- **monitors_in** (`HashMap<ErlRef, ErlPid>`): monitors others placed on this process. Keyed by monitor ref; supports multiple monitors from the same observer (each with a distinct ref).
- **name_monitors_in** (`HashMap<ErlRef, AtomIndex>`, ADR 0015 C10 / C5 GAP 2): the registered-name override for the DOWN `Object` of a name-target monitor. A subset of `monitors_in`'s keys -- only the refs whose monitor was placed on a *registered name* -- mapping the ref to the registered name atom. On exit, the exit-walk consults this map: a ref present here delivers `{'DOWN', Ref, process, {Name, node()}, Reason}` (the OTP name-target object, as a direct mailbox message so the pid-target `Signal::Down` shape is untouched); an absent ref is a plain pid-target monitor. Empty for the common pid-target case. Populated by `ProcessTable::monitor_by_name` (resolves the name + records the override; returns `false` for an unregistered name so the caller fires the synchronous noproc DOWN via `ProcessTable::deliver_immediate_named_down`). These two methods are the host-driven name-monitor surface the global host (ADR 0015 C10) drives over the `NodeSubstrate` seam.
- **flags** (`ProcessFlags`): `trap_exit`, `min_heap_size`, `priority`,
  `trace_flags: u32`, `tracer: Option<ErlPid>` (Chain B trace substrate).
- **status** (`ProcessStatus`): `Created | Runnable | Running | Waiting | TrapWaiting | ApplyFunWaiting | Hibernated | Suspended | Exiting(reason) | Exited`. `ApplyFunWaiting` parks a process that is waiting to apply a fun (e.g. across an async-BIF boundary). `Suspended` is the `erlang:suspend_process/1,2` park: removed from the run queue, unresponsive to messages/signals, schedulable again only when every suspender has resumed it (`resume_process/1`). It is the run-state projection of "total suspend count > 0"; the per-suspender accounting lives in the `suspenders` field (below). `TrapWaiting` (v0.5 K1) is a blocking-I/O BIF trap park: distinct from `Waiting` because it has the opposite wakeup semantics -- a message/signal/monitor-DOWN must NOT wake it (only the scheduler's trap-completion path does). Every Waiting -> Runnable wake path routes through the single `Process::wake_eligible()` predicate (NIF-1 consolidation, replacing the ~20 scattered `== Waiting` gates across `dreamvm-process` + `dreamvm-sched`), so `TrapWaiting` is skipped structurally; the arriving message is still delivered to the mailbox, only the premature wake is suppressed. An abnormal kill still sets `Exiting` unconditionally. `wake_eligible()` also gates the reserved `trap_wants_mailbox` bit: a mailbox-await trap (`NativeOutcome::AwaitMailbox`, named but not constructible until v0.8's native selective-receive) will set the bit so message/DOWN/EXIT/timer arrivals wake it exactly like `Waiting`; the bit is never set today, so behavior is identical to the old bare `== Waiting` checks. See `docs/design/03-concurrency-run-loop.md`.
- **suspenders** (`HashMap<ErlPid, u32>`) / **suspending** (`HashSet<ErlPid>`):
  the per-suspender nested suspend-count model behind
  `erlang:suspend_process/1,2` and `resume_process/1`. `suspenders` maps each
  process suspending *this* one to its nested count (`>= 1` while present,
  removed at zero); the process is `Suspended` (held off the run queue) iff the
  map is non-empty. `suspending` is the origin-side mirror -- the set of
  processes this one is currently suspending -- kept so a suspender's exit can
  release its outstanding suspends without an O(N) table walk. The table-level
  `suspend_target` / `resume_target` / `release_suspends_by` methods maintain
  both halves and the `Suspended <-> Runnable` transition (resume pushes the
  target onto `pending_wakeups` when its total hits zero). This mirrors OTP's
  suspend monitors: a per-origin `ErtsMonitorSuspend` with a count
  (`ERTS_MSUSPEND_STATE_COUNTER_MASK`); the target is suspended while any
  suspender's count is `> 0`, and `resume_process` `badarg`s when the caller is
  not currently suspending the target. OTP source:
  `erts/emulator/beam/erl_process.c` `erts_internal_suspend_process_2` /
  `resume_process_1`. The BIF surface lives in `dreamvm-bif-erlang`.
- **pending_trap** (`Option<TrapFuture>`): the per-process async-BIF completion
  slot for the trap-state-on-process refactor (#4 chunk 2). When a blocking I/O
  BIF traps, the future is installed here rather than in the global
  `async_bif::Registry`; the scheduler polls it at slot entry. `TrapFuture =
  Pin<Box<dyn Future<Output = Result<Term, Exception>> + Send + 'static>>`. The
  `Result<Term, Exception>` output lets an async BIF inject an exception at
  resume (not possible with the old `TrapResult = Term` channel). New processes
  start with `pending_trap: None`.
- **pending_introspect** (`Vec<PendingIntrospect>`, observability O4a / ADR
  0016): parked cross-process `process_info(ThisPid, SnapshotKey)` requests
  issued by *another* process. The value (live `call_stack` / `pdict` / `ip`)
  lives in this process's layer-7 `ProcessImpl`, reachable only from its own
  dispatch context -- so the requester parks a `PendingIntrospect { requester,
  req_ref, items, reply }` here (directly at N=1, or via the
  `CrossSchedSignal::IntrospectRequest` drain at N>1) and traps; the interpreter
  drains this vec at a yield-safe slot point, snapshots this process's own state
  via the shared `process_info_self_exec_state` builder, and delivers each reply
  through the `IntrospectReply` cell. The cross-process sibling of
  `pending_pdict_writes` / `pending_apply_fun` -- a layer-6 field the layer-7
  interpreter drains. New processes start empty (`Vec::new`, no allocation until
  the first request). O4d rides this same field for its `CheckProcessCode`
  BOOLEAN frame-scan op (a `soft_purge` / `purge` fan-out parks one per
  candidate; the serve point delivers `true` / `false`). See
  `docs/design/observability-o4-introspection.md`.
- **pending_purge_scan** (`Option<PendingPurgeScan>`, observability O4d / ADR
  0016): the in-flight `soft_purge` / `purge` fan-out state parked on the
  orchestrating process (the one that called `code:soft_purge`). It holds the
  per-candidate `(pid, IntrospectReply)` cells, the module name, and the
  hard/soft flag, so the trapped purge BIF can read the collected boolean
  verdicts when it resumes and then act (refuse / `remove_old` / kill). `Some`
  only while that process is trapped mid-purge; `None` for every other process.
  See `PendingPurgeScan` and `docs/design/observability-o4-introspection.md`.
- **`Process::gc_info_snapshot()` -> `GcInfoSnapshot`** (observability O4c /
  ADR 0016): the layer-6 GC counters
  `process_info(Pid, garbage_collection_info)` reports (heap/old block sizes,
  young/old lengths, `min_bin_vheap_size`), read from this process's
  `ProcessHeap` + flags. The interp gathers it at the introspection serve point
  / self-intercept (both reach the target `Process`) and threads it -- plus the
  layer-7 `y_top` for the `stack_size` element -- into the shared
  `process_info_self_exec_state` builder, which emits the 11-key proplist in
  OTP's fixed order. DREAM's generational-`Vec` heap has no exact analogue for
  several OTP counters (`mbuf_size`, `recent_size`, the binary-vheap quartet);
  the documented approximations live on `GcInfoSnapshot` (flagged, never
  silently wrong; the oracle pins keys + order + types, not byte counts). See
  `docs/design/observability-o4-introspection.md`.

`ProcessImpl<P>` in `dreamvm-interp` (layer 7) holds execution state (registers, instruction pointer, `fcalls`). The scheduler (B2, layer 7) composes both. This keeps `dreamvm-process` at layer 6 without a layer violation.

### Signal handling at v0.3 (E2: signal queue separation)

Each `Process` now carries a `SignalQueue` (separate from the `Mailbox`).
Typed signals (`Exit`, `Down`, `Monitor`, `Link`, `Unlink`) arrive via
`Process::push_signal` and are drained preemptively at `LoopRec` dispatch
boundaries by the interpreter before the message scan. Conversion rules:

The `Exit` signal carries two flags that gate the conversion: `link_exit`
(`true` for link propagation, `ERTS_SIG_Q_OP_EXIT_LINKED`; `false` for a
direct `exit/2`, `ERTS_SIG_Q_OP_EXIT`) and `normal_kills`
(`ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS`, set only by the `exit(self(), normal)`
quirk).

- `Exit` (kill, direct exit/2): bypasses trap_exit; process dies with reason
  `killed`. (`op == EXIT && reason == am_kill`.)
- `Exit` (kill, link-propagated): a trappable abnormal exit whose reason stays
  `kill` -- `{'EXIT', From, kill}` into a trapping mailbox, otherwise the
  process dies with reason `kill`. The kill->killed rewrite is gated on
  `op == EXIT`, so it does NOT apply here.
- `Exit` (normal, trap_exit=false, normal_kills=false): silently consumed.
- `Exit` (normal, trap_exit=false, normal_kills=true): process dies with
  reason `normal` (the `exit(self(), normal)` quirk).
- `Exit` (normal, trap_exit=true): `{'EXIT', From, normal}` into mailbox.
- `Exit` (abnormal, trap_exit=false): process transitions to `Exiting`.
- `Exit` (abnormal, trap_exit=true): `{'EXIT', From, Reason}` into mailbox.
- `Down`: `{'DOWN', Ref, process, Pid, Reason}` into mailbox (always).
- `Monitor`: record incoming monitor in `monitors_in`.
- `Link`: insert from-pid into `links`.
- `Unlink`: remove from-pid from `links`.

OTP citations: `handle_exit_signal` -- the trap-exit conversion guard
`(op != ERTS_SIG_Q_OP_EXIT || reason != am_kill) && trap_exit`
(`erl_proc_sig_queue.c:4738`), the normal-exit silent-consume guard
`reason == am_normal && !(flags & ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS)` (:4758),
the kill->killed rewrite `op == ERTS_SIG_Q_OP_EXIT && reason == am_kill`
(:4767); the NORMAL_KILLS flag set in `bif.c` `send_exit_signal_bif`
(`exit2_suicide`); `erl_proc_sig_queue.c:1762` (EXIT shape),
`erl_proc_sig_queue.c:1767` (DOWN shape), `erl_process.h:1643` (F_TRAP_EXIT).
Signal taxonomy: `erl_proc_sig_queue.h:176-182` (ERTS_SIG_Q_OP_* constants);
flag def `erl_proc_sig_queue.h:61`.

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
  flags, status, signal queue (`signal_queue::SignalQueue`),
  `initial_call: Option<(AtomIndex, AtomIndex, u32)>` (v0.6),
  `trace_flags: u32` + `tracer: Option<ErlPid>` (Chain B v0.6). The
  `trace_flags` word is stored as a bare `u32` on the PCB; the constants that
  type its bits live in `dreamvm-trace::flags`, not here.
- The `F_TRACE_*` flag constants module **moved to `dreamvm-trace::flags`**
  (observability O8): `TRACE_CALLS` / `TRACE_SEND` / `TRACE_RECEIVE` /
  `TRACE_PROCS` / `TRACE_GC` / `TRACE_SCHED` / `TRACE_SCHED_EXIT` /
  `TRACE_ARITY_ONLY` / `TRACE_SILENT` / `TRACE_SOS*` / `TRACE_SOL*` /
  `TRACEE_FLAGS`, the timestamp-type bits (`TRACE_TS_NOW` /
  `TRACE_TS_STRICT_MONOTONIC` / `TRACE_TS_MONOTONIC` / `TRACE_TS_TYPE_MASK` +
  `ts_type`), and the `flag_from_atom` / `flags_to_atoms` helpers. `dreamvm-
  process` never consumed these constants (the PCB field is a plain `u32`), so
  the move added no dependency edge -- `dreamvm-process` does NOT depend on
  `dreamvm-trace`. See `docs/crates/dreamvm-trace.md`.
- `ProcessTable`: in-VM process registry. Coordinates spawn, exit
  propagation, link/monitor dispatch at v0.2 (single-scheduler).
- `PidGenerator`: monotonically-increasing local PID counter. Issues
  `erly_symbols::Pid` values per ADR 0004. `next(&self)` is atomic
  (interior-mutable). The `ProcessTable` holds it as `Arc<PidGenerator>`
  and exposes `arc_pid_gen()` (mirroring the shared `Arc<AtomTable>` /
  `arc_atom_table()`), so an in-process erly host (`dreamvm-node-substrate`'s
  `DreamSubstrateTx`) mints self-pids from the SAME counter the table spawns
  from -- no colliding pids (ADR 0015 C6). Sharing a pure counter is
  ADR-0014-safe: it is not the mutable runtime state ADR 0014 forbids
  sharing. `with_arc_pid_gen` is the `Arc` constructor; `with_pid_gen` still
  takes a `PidGenerator` by value (wrapping it internally).
  - **Node creation (incarnation).** The generator carries the running
    node's creation -- OTP's `erts_this_node->creation`
    (`erl_node_tables.c`). `0` for a non-distributed node (matching
    `nonode@nohost` / `am_Noname`); `set_creation()` adopts the
    EPMD-assigned value at `setnode/2` time (interior-mutable, safe on the
    shared `Arc`). Every minted pid stamps it. `is_local(pid)` classifies a
    pid as local iff its node name AND creation both match -- a same-name
    pid from a different incarnation is a stale pid and is NOT local, per
    OTP's `(sysname, creation)` identity rule. `DreamSubstrateTx::is_local_pid`
    defers to this (closes C5 gap 1: creation-aware classification). The
    creation-`0` default keeps the distribution ETF encoder's "locally
    minted, stamp the live EPMD creation at wire time" path
    (`dreamvm-distribution::local_identity`) unchanged.
  - **Local-pid creation normalization at lookup (`localize_pid_for_lookup`).**
    `processes` keys local PCBs under the generator's creation (`0` in
    production -- the daemon seeds only the lifecycle-global creation, never
    the generator). A local pid that round-trips over Erlang distribution
    comes back carrying the *live EPMD creation* the encoder stamped on the
    way out, so hashing it against the `creation = 0` key MISSES. Without
    normalization a local `Pid ! Msg` (and `is_process_alive/1`, `exit/2`,
    `process_info/1`, ...) to such a pid silently DROPS the message / reports
    dead. `deliver_send`, `send_with_token`, and the public `get` / `get_mut`
    / `contains` accessors first run the target through
    `localize_pid_for_lookup`: a pid naming this node is rewritten to the
    generator's creation before the table lookup; a foreign-node pid (or one
    already at the generator's creation) is passed through untouched (no
    allocation on the hot path). This is the DREAM analogue of OTP `dec_pid`'s
    external->internal conversion: an inbound pid naming this node becomes an
    *internal* pid via `make_internal_pid`, which drops creation entirely
    (`external.c:3125`, gated on `dec_is_this_node`, `external.c:3107`;
    `_unchecked_internal_pid_node` is always `erts_this_node`,
    `erl_term.h:660`). Same shape as `normalize_timer_ref_for_lookup` in
    `dreamvm-bif-erlang`, which strips a round-tripped timer ref's creation at
    lookup time. This normalization is also what made `dialyzer --build_plt`'s
    `exit(calling_self)` (GAP-10) disappear: `gen:call`'s `where(Name)` ->
    `Pid ! Msg` to a named server mis-routed when the resolved local pid carried
    a divergent creation, so the named resolution could collapse onto self.
    Regression: `whereis_resolves_to_owner_not_caller_under_creation_divergence`
    + `whereis_unregistered_name_is_none_never_self` (failing-first against a
    neutralized helper).
  - **Alias-ref local-vs-remote classification (`deliver_send` `Ref` arm,
    `LOCAL_REF_NODE_SENTINEL`).** A `Pid ! Msg` whose target is a `Ref`
    (the `[alias|Ref]` reply tag `gen_server:call` uses, OTP 24+) routes
    locally via `alias_table` or remotely via `DistSendTarget::AliasRef`.
    The discriminator is NOT `inner.node() != local_node()`: DREAM mints
    every local ref with the boot sentinel `nonode@nohost` (mirroring OTP's
    `erts_this_node`, substituted to the live name only at wire-encode time
    in `dreamvm-distribution::local_identity::resolve`). On a *distributed*
    node `local_node()` is the live EPMD name (`n@host`) while a local alias
    ref still says `nonode@nohost`, so a node-name compare would mis-class
    every local alias as remote and route the reply to a non-existent
    `nonode@nohost` peer -- losing EVERY `gen_server:call` reply on a
    distributed node (the `application_controller`/`ct_run` B-CT-AC
    timeout). The fix: a ref bearing the sentinel was minted here and is
    LOCAL (`is_local_ref = inner.node() == local_node() || inner.node() ==
    LOCAL_REF_NODE_SENTINEL`); only a ref bearing a concrete PEER node name
    is a genuine remote alias. OTP cite: `dist.c:1675-1681`
    (`erts_dsig_send_alias_msg` selects DOP_ALIAS_SEND only when the alias
    node differs from `erts_this_node`; a local ref carries `erts_this_node`
    and never takes that branch). `LOCAL_REF_NODE_SENTINEL` must stay in
    lock-step with `dreamvm-bif-erlang::process::nonode_atom` and
    `dreamvm-distribution::local_identity::LOCAL_NODE_SENTINEL`.
  - **`{Name, Node}` remote send re-interns its atoms (`deliver_send` Tuple
    arm, `intern_for_dist`).** A `{Name, Node} ! Msg` whose `Node` atom is
    UNTABLED -- e.g. `node(RemotePid)`, which `erlang:node/1` builds via
    `Term::atom(...)` packing `(atom, 0, UNTABLED_GEN)`: the canonical identity
    is intact but the index/generation bits are valid for no scheduler table --
    would route correctly here (equality is by canonical atom) but the daemon's
    outbound dist flush resolves the queued target with `AtomTable::by_index`
    (an index-bit lookup) and SILENTLY DROPS the untabled atom. `deliver_send`'s
    `{Name, Node}` arm now re-interns both name + node through the shared table
    (`intern_for_dist`, insert-or-return) so the queued `DistSendTarget::RegName`
    carries table-resolvable indexes; the host-runtime `apply_host_send`
    `RemoteName` arm in `dreamvm-sched` does the same via `intern_atom_for_dist`.
    This was the exact break that stalled OTP `global`'s nodeup locker exchange:
    the locker's `gen_server:cast({global_name_server, node(HisTheLocker)},
    {lock_set, ...})` dropped at flush because the node atom was untabled, so the
    resolver/locker exchange never advanced past `init_connect_ack`. Cite
    `global.erl:2543` (`send_lock_set`) + `dist.c case DOP_REG_SEND`.
- `ExitReason`: `Normal | Abnormal(Term) | Kill` -- the three routing
  cases the signal dispatch logic needs (BEAM-faithful).
- `MonitorRef`: handle returned by `monitor`, used by `demonitor`.
- `Signal`: typed signal enum (`Exit`, `Down`, `Monitor`, `Link`,
  `Unlink`). OTP signal taxonomy per `erl_proc_sig_queue.h:176-182`.
- `SignalQueue`: per-process `VecDeque<Signal>` wrapper with
  `push/pop/is_empty` API. (v0.3 E2)
- `Process::push_signal`, `next_signal`, `has_pending_signals`. (v0.3 E2)
- `Process::{receive_timer, receive_timeout_ip, receive_timed_out}`: the
  `receive ... after` timer state -- the armed timer ref, the after-clause
  resume IP, and the fired flag. (v0.5 A4)
- `ProcessTable::{arm_receive_timer, cancel_receive_timer,
  take_receive_timeout_resume_ip}`: arm a `receive ... after` timer (counted
  by `next_timer_deadline`), cancel it on a matching message, and retrieve
  the after-clause resume IP when it fires. (v0.5 A4)
- Spawn: allocate a `Process`, assign a PID, return PID to caller.
- `spawn_link`: atomic spawn-and-link closing the spawn-link race.
- Exit (normal): silently consumed by non-trapping linked processes.
- Exit (abnormal): propagates via link set; trap_exit converts to message.
- Exit (remote-link back-prop): on any death `exit_process` parks a
  `PendingDistLinkExit { pid, reason }` (drained by the daemon's
  `flush_pending_dist_link_exits` -> `DreamNode::flush_local_link_exit`, which
  emits the reverse `{DOP_EXIT, DeadPid, RemoteLinker, Reason}` -- the LINK-death
  op, NOT `DOP_EXIT2` -- to each peer in the connection `dist_links`). Parked
  unconditionally because the scheduler layer cannot see `dist_links`, which is
  the authoritative remote-linker set (it records the inbound link half even when
  `proc.links` does not, e.g. a kill while a `Signal::Link` is still
  unprocessed); the daemon flush is a no-op when the dead pid had no remote
  linker. OTP: `erts_proc_exit_handle_link` -> `erts_dsig_send_link_exit`
  (`dist.c:1745`).
- `kill` exit: bypasses trap_exit; delivered as `killed` reason.
- Link / unlink: bidirectional; idempotent; self-link is no-op.
- Monitor / demonitor: unidirectional; `demonitor(flush)` removes pending DOWN.
- DOWN delivery: `{'DOWN', Ref, process, Pid, Reason}` to monitor observers on exit.
- `apply_dist_spawn_request`: transport-neutral application of an inbound
  `DOP_SPAWN_REQUEST`. Spawns the child without requiring the remote requester
  in the local table, records the wire MFA intent + group leader, and on the
  `link` / `monitor` options records the requester in the child's `links` /
  `monitors_in` (the latter keyed on the spawn ref). Returns a `DistSpawnOutcome`
  carrying `link_setup` + `monitor_setup` so the dist layer sets the SPAWN_REPLY
  flag bits (`ERTS_DIST_SPAWN_FLAG_LINK` bit 0 / `_MONITOR` bit 1) and records
  the parallel per-connection `dist_links` / `dist_monitors` entries that drive
  the reverse `DOP_EXIT` / `DOP_MONITOR_P_EXIT` on the child's death. OTP:
  `erl_process.c::erl_create_process` SPO_LINK ~13061 / SPO_MONITOR ~13071.
- Hibernate (heap mechanics): full-sweep GC + shrink via `ProcessHeap::hibernate`,
  rooting the resume args. `SignalDispatch::hibernate` wraps it and sets status ->
  `Hibernated` (a direct, test-only API). The live `erlang:hibernate/3` resume path
  (v0.5 task #55) lives in `dreamvm-interp` + `dreamvm-sched`: the interpreter
  discards the stack and raises `InterpError::Hibernate`; the scheduler runs the
  full-sweep shrink here and parks the process as `Waiting` (NOT `Hibernated` --
  OTP reports a hibernating process as `waiting`, so reusing `Waiting` is faithful
  and inherits the message-wake machinery). On the next message the process
  re-enters via `apply(Module, Function, Args)` from the collapsed stack.
- `process_flag/2`: `trap_exit` (BEAM-faithful), `min_heap_size` (sets initial heap),
  `priority` (live: scheduler reads `ProcessFlags.priority` at every reenqueue),
  `error_handler` (stored + dispatch hook in interp undef path),
  `max_heap_size` (enforced in sched GC trigger: kill on exceed),
  `fullsweep_after` (wired to `ProcessHeap::set_max_minor_gcs`),
  `min_bin_vheap_size` (stored for honest read-back; no separate binary vheap at v0.6),
  `message_queue_data` (on_heap/off_heap: mailbox counted toward max_heap_size when on_heap),
  `async_dist` (stored; no dist-level async path yet),
  `sensitive` (stored; no tracer to suppress at v0.6),
  `save_calls` (N sets `ProcessFlags::save_calls_depth` and enables the
  `Process::last_calls` ring buffer; N=0 disables and clears; #ep-5 chunk).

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
  items: async multi-scheduler outer queue (v0.6-IN). Signal priority
  ordering (kill priority two-queue) and Signal::Down routing through
  the queue both landed in v0.6 signal-queue fixes batch.
- **Priority scheduling with effect.** LANDED at v0.2 B2 (four-level
  priority queue). The multi-queue scheduler runs high/low/normal/max
  queues separately via `PriorityQueue` in `dreamvm-sched`.
- **Remote process operations.** LANDED at v0.3 (dist work) and v0.5
  (cross-node send routing, monitor/link over distribution). Remote
  spawn is v0.6-IN (no `spawn/4` over distribution yet).
- **Multi-ref-per-observer monitor tracking** (multiple monitors
  from the same observer, each with a distinct ref). LANDED: `monitors_in`
  is keyed by ref, supporting multiple monitors from the same observer.
- **Differential oracle for exit / DOWN signal ordering.** v0.6-IN.
  Engineering reason: oracle entries for signal delivery require the
  full oracle harness extended to cover signal ordering.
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
- `process_flag/2` for `trap_exit`, `min_heap_size`, and `priority`
  implemented; `priority` is live (the scheduler reads
  `ProcessFlags.priority` at every reenqueue). `error_handler`,
  `max_heap_size`, `fullsweep_after`, `min_bin_vheap_size`,
  `message_queue_data`, `async_dist`, `sensitive`, and `save_calls` also
  land per the Scope section. Status: complete.
- Constructed-input unit tests across `pid_gen`, `process`, `signals`,
  `signal_queue`, and `table`, plus the `tests/oracle.rs` oracle suite.
  Status: passing. (Count grew well past the original v0.2 snapshot; run
  `cargo test -p dreamvm-process` for the live total rather than pinning a
  number here that drifts every batch.)
- Signal queue (E2): `Signal` enum, `SignalQueue`, `push_signal`,
  `next_signal`, `has_pending_signals`. Status: complete.
- [x] ADR 0005 7-item release-readiness checklist (Z3 walk: clean).

## Performance budget

- Spawn: under 5 microseconds per process (heap alloc + PID
  assignment + mailbox init + scheduler enqueue).
- Spawn throughput is exercised end-to-end (spawn + send + receive) by the
  top-level `dreamvm/benches/ring.rs` Criterion harness; the per-crate
  `benches/spawn_footprint.rs` Criterion harness isolates the sans-io
  `Process::new` cost (heap alloc + field zeroing) for layout A/Bs.
- Exit / signal delivery: O(|links| + |monitors|) per process;
  acceptable for BEAM-scale link fan-out.

### rare-state hoist (2026-07-06)

`Process`'s cold cluster is hoisted off the hot record into a lazily-
allocated `Box<ProcessRareState>` (`rare: Option<Box<ProcessRareState>>`,
`None` until first cold-field access). The cluster holds the fields that
are empty for the overwhelming common case: `suspenders` / `suspending` /
`suspending_remote` / `dist_busy_ports` (suspend + busy_dist_port),
`links_unlinking` (async-unlink tracking), `io_opts` / `io_reply_waiters`
(io-server substrate), `introspect_reply_waiters` (cross-sched N>1),
`pending_purge_scan` (purge fan-out), `last_calls` (`save_calls`), and
`rand_state` (`rand:*`). The hot fields (`pid` / `heap` / `inbox` / `flags`
/ `status` / `reductions` / the trap + apply-fun + pdict + introspect
slots / `unlink_id_counter` / the receive-after timer state) stay inline.

Writers reach the rare fields through `Process::rare_mut` (materialise-once
via `get_or_insert_with`); hot readers (`has_suspend_hold`, `suspend_count`,
`is_suspended`, `is_suspended_by`, the GC root scan, the exit walks) consult
the non-materialising `Process::rare_opt` / `rare_opt_mut` so a process that
never touches a rare feature pays nothing for the cluster at spawn, per slot,
or exit. `unlink_id_counter` stays inline because `next_unlink_id(&self)`
relies on the `AtomicU64`'s `&self` interior mutability (a materialise-on-
read would need `&mut self`).

Struct footprint: `Process` shrank from 1688 B to 1240 B (under
`--features unsafe-arena`, 1224 B default), a 464 B / ~28% cut. The
`process_hot_record_stays_compact` / `rare_state_holds_the_cold_cluster`
tests pin the post-hoist size so a future field addition lands in the
right cluster. See the "Process struct bloat" bullet in
`docs/perf/investigate-later.md`.

### monitor/link cluster hoist (2026-07-07)

Wave-1 left the monitor/link cluster inline on the hot record: `links`,
`priority_links`, `monitors_out`, `priority_monitors_out`,
`alias_monitors_out`, `name_monitors_out`, `monitors_in`,
`name_monitors_in` (eight collection control blocks, ~360 B). Most
processes have empty monitor/link sets, so this was per-spawn zeroing
cost and per-exit walk cache-line bloat for usually-empty state.

The eight fields move onto the SAME `Box<ProcessRareState>` wave-1
introduced (one allocation, one accessor set, no second box). A process
with no monitors/links keeps the box `None`, so the per-exit walk
degrades to a cheap `rare_opt` None-check and per-spawn pays nothing for
the cluster; a process that actually holds monitors/links materialises
the box on first use and the exit walk processes them. The per-exit
capture in `ProcessTable::exit_process` and `remove_process_halted`
reads each field through `rare_opt().map_or(empty, walk)` so `None` is
the fast path; writers (link / unlink / monitor / demonitor / the signal
drain) go through `rare_mut` as before.

Struct footprint: `Process` shrank from 1240 B to 880 B under
`--features unsafe-arena` (864 B default), a further 360 B / ~29% cut on
top of wave-1 (1688 -> 880 is a 48% cut from the original pre-hoist
baseline). `ProcessRareState` grows from 472 B to 832 B, paid only by
processes that touch a rare feature. The
`process_hot_record_stays_compact` cap tightens to 904 and
`rare_state_holds_the_cold_cluster`'s cold-cluster floor rises to 800 to
pin the post-hoist layout.

Measurement (powersave governor, busy shared host, so relative
directional only, needs quiet-host A/B): the `spawn_footprint` Criterion
bench shows a directional improvement across batch_1/64/256/1024 (the
field-zeroing + empty-collection-Drop cut is real), but the magnitude is
inflated by host load and the powersave governor; the isolated
`spawn_defaults_get/read` control is unchanged (5.7 -> 5.6 ns),
confirming the change is confined to the `Process` struct. The
`scripts/perf-process-spawn-footprint-ab.sh` driver (in
`~/dreamvm-test-perf/scripts/`) runs the quiet-host A/B. The `ring` row
of `scripts/perf-throughput.sh` is the end-to-end spawn+send+receive
signal and is the orchestrator's batched-verification target.

### rare bridge queue hoist (2026-07-07)

The two remaining inline bridge queues, `pending_pdict_writes` and
`pending_introspect`, moved onto `ProcessRareState`. Both are empty for
ordinary processes: `pending_pdict_writes` is only populated by `rand:*`
before the interpreter drains it into the layer-7 process dictionary, and
`pending_introspect` is only populated while a target serves cross-process
`process_info` / `check_process_code` from its own slot or saved state.

The hot interpreter and scheduler checks use non-materialising helpers
(`drain_pending_pdict_writes`, `clear_pending_pdict_writes`,
`pending_introspect_is_empty`, `drain_pending_introspect`) so an empty
process does not allocate the rare-state box merely because a dispatch path
checked for work. Producers use `pending_pdict_writes_mut` /
`pending_introspect_mut`, materialising the box only when a real write or
request is parked.

Struct footprint: `Process` shrank from 880 B to 832 B under
`--features unsafe-arena` (864 B to 816 B default), while
`ProcessRareState` grows by the same two empty `Vec` control blocks. The
layout guard cap tightens to 856 bytes for the hot record.

The scheduler's no-op slot drains now use `ProcessTable`'s pending-work index
instead of scanning live process values. Producers must install work through
`set_spawn_intent`, `push_pending_introspect`, or `install_pending_trap`; those
mutators publish the target PID into the table's candidate queues. Scheduler
drains consume the candidates and validate the live process state, so stale
entries are harmless while the empty-slot path avoids an all-process scan.

Measurement (busy shared host, Criterion sample size 20, so directional
only): pre-change `spawn_footprint` medians were 161.40 ns / 11.071 us /
44.580 us / 176.45 us for batch_1/64/256/1024. Post-change medians were
170.57 ns / 10.695 us / 42.889 us / 171.74 us. The larger batches moved
in the expected direction, batch_1 did not, and every row stayed
statistically insignificant (`p > 0.05`). Treat the robust result as the
layout cut itself, not a claimed wall-clock win on this host.

### ProcessHeap region-box consolidation (2026-07-07)

The follow-on spawn-cost hypothesis split in two under measurement:
`ProcessHeap::with_capacity` was already the live constructor and
`Process::new` already used it after resolving `SpawnOpts::min_heap_size`
and VM-wide `SpawnDefaults`. The heap's `young_limit` remained BEAM-visible
while the snapshot backing `Vec`s started at capacity 0, so there was no
remaining eager young/old `Vec` allocation to remove.

The remaining heap-side per-spawn allocation was in the `unsafe-arena`
build: `ProcessHeap::with_capacity` allocated two empty `Region` boxes
(young and old) only to keep their addresses stable across `Process`
moves. `dreamvm-gc` now stores both regions in one `Box<HeapRegions>`.
The scheduler-facing `young_region_ptr` contract is unchanged and both
region addresses remain stable, but a spawned process pays one heap
allocation/free for the region pair instead of two.

Measurement (powersave governor, busy shared host): the initial
`perf-process-spawn-profile.sh` run showed `ProcessHeap::with_capacity`
at ~3.0% self-time, plus `drop_in_place<Box<Region>>` and allocator
free/malloc entries in the spawn loop. After the consolidation the
profile shows a single `drop_in_place<Box<HeapRegions>>` (~0.4%) and
combined malloc/free self-time around ~1.9%. A binary A/B of the
`spawn_new_loop` meter (`hyperfine --warmup 3 --runs 10`) measured
`before` 1.203 s +/- 0.345 and `after` 0.843 s +/- 0.086, so the after
binary ran 1.43x +/- 0.43 faster locally. Criterion
`spawn_footprint` remained noise-bound across batch sizes on this host
(small batches favoured the before run, batch 1024 favoured after), so
the tight-loop binary is the directional signal and a quiet-host A/B is
still useful for the wall-clock headline.

The next follow-on, `InboxProducer` setup in `Inbox::new`, is covered
below. It is a separate ADR-0022 inbox-directory tradeoff, not part of
the heap-capacity lever.

### Inbox producer lazy allocation (2026-07-07)

ADR 0022 gives each process a migration-stable `Arc<InboxProducer>` so
cross-scheduler senders can stage messages/signals into the owning
process's inbox without `&mut ProcessTable`. That handle is required
once a process is published in the N>1 inbox directory, but at `+S1`
the directory is not installed and no sender can ever obtain the
producer. The old `Inbox::new` still allocated the `Arc<InboxProducer>`
for every process, so the single-scheduler and standalone
`Process::new` path paid for a producer that was never used.

`Inbox` now stores `OnceLock<Arc<InboxProducer>>` and materialises the
producer only on `Inbox::producer()`. Existing callers keep the same
API and still receive a cloneable stable `Arc` once publication asks for
one. `take_staged` and `ingest` return an empty `Vec` / no-op when the
producer has never existed; that is sound because no staged entries can
exist before some caller has received the producer handle. At N>1,
`ProcessTable::spawn_impl` and `install_migrated` still call
`process.inbox.producer()` when publishing to the directory, so the
cross-scheduler delivery contract and migration stability are unchanged.

Measurement (powersave governor, busy shared host): the
`perf-process-spawn-profile.sh` tight loop moved `Inbox::new` out of
the flat self-time table and cut `drop_in_place<Inbox>` from 18.6% to
0.4%. A binary A/B of `spawn_new_loop` measured `before` 718 ms +/- 8.5
and `after` 578 ms +/- 7.7 across 10 runs, so the after binary ran
1.24x +/- 0.02 faster locally. Criterion `spawn_footprint` moved in
the same direction across batch sizes (batch_1 median 180 ns -> 164 ns,
batch_1024 median 197 us -> 177 us) but remained statistically
inconclusive on this host, so the tight-loop binary is the directional
signal and quiet-host verification remains useful for the wall-clock
headline.

Remaining process-spawn cost after this lever is no longer `+S1`
producer setup. The next producer-specific question is N>1 publication
cost, where a handle is semantically required for every live process
published into the inbox directory; measure that with a multi-scheduler
spawn profile rather than the sans-io `Process::new` loop.

### SpawnDefaults lock-free read path (2026-07-06)

`SpawnDefaults` (the VM-wide spawn defaults: `fullsweep_after`,
`min_heap_size`, `min_bin_vheap_size`, `backtrace_depth`, the
`max_heap_size` quartet) is read once per `Process::new` (the sans-io
spine of every `spawn/1,2,3`) and written only by
`erlang:system_flag/2`. The read-heavy / rare-write profile made the
prior `Mutex<SpawnDefaults>` (a `Mutex::lock` per spawn, profiled as
the single biggest spawn cost after the Process-struct hoist) the
classic lock-free fit.

The store is now `OnceLock<ArcSwap<SpawnDefaults>>` (the `arc-swap`
crate). Readers go through a per-thread `arc_swap::cache::Cache`:
`SpawnDefaults::get` revalidates the cache with one `Relaxed` pointer
compare against the published `ArcSwap`, then clones out the small
snapshot -- no `Mutex`, no refcount inc/dec on the hot path. Writers
(`SpawnDefaults::with_mut`) take a separate `SPAWN_DEFAULTS_WRITE_LOCK`
(serialising writers so concurrent `system_flag` calls can't lose
updates), then publish a fresh `Arc` via `store`, which each thread's
cache picks up on its next `get`. The `get` / `with_mut` signatures are
unchanged, so every call site (`Process::new`, the `system_info`
GC-defaults read side, the `stdlib.rs` `system_flag` write side, the
interp `cap_provided_stacktrace` read) is byte-identical; the win is
confined to the definition site.

`get()` / `with_mut()` signatures are stable by design so this and any
future read-path change stays localised.

Cross-scheduler correctness (ADR 0014): a reader observes either the
pre- or post-publish snapshot in full -- never a torn read across
fields -- because the whole `SpawnDefaults` is immutable behind the
published `Arc`. Each scheduler thread carries its own cache, so a
`get` on one thread never serialises against a `get` on another. A
`system_flag` write becomes visible to a scheduler on its next spawn
(one-slot visibility lag at most), matching OTP's "affects subsequently
spawned processes" semantics. The `spawn_defaults_concurrent_get_vs_
with_mut_never_tears` test exercises exactly this race (4 reader
threads + 2 writer threads, correlated-pair writes + correlated-pair
read checks) under both the default and `--features unsafe-arena`
builds.

Measurement (powersave governor, so relative A/B only, needs quiet-host
verification): the isolated read path (`benches/spawn_footprint.rs`
`spawn_defaults_get/read`) drops from ~9-10 ns (`Mutex::lock` + clone)
to ~5.6-6.1 ns (cache revalidate + clone), a ~38-40% per-`get` cut. The
whole-`Process::new` cost (~220 ns/elem, dominated by heap alloc + field
zeroing) is within noise of unchanged on this microbench -- the
isolated read-path bench is the directional signal. Two arc-swap
primitives were measured and rejected: `load_full()` (~17 ns, refcount
inc/dec, SLOWER than uncontended Mutex) and `load()` Guard (~10 ns,
parity with Mutex). The cache is strictly better than both and scales
to N>1 schedulers (where a Mutex would serialise every spawn).

The measured-null caveat the perf-campaign playbook names applies here:
at single-scheduler N=1 the cache win is small in absolute terms (a few
ns per spawn); the lock-free conversion's real payoff is that it removes
the ONE global lock that would have serialised spawns across all
schedulers once N>1 lands. The per-spawn lock-acquire cost (even
uncontended) is the target the cache removes; it does so whether or not
there is live contention.

### Live-set sharded read path (2026-07-06)

The node-global live-pid set (`live_set::LiveSet`, the cross-scheduler
view behind `erlang:is_process_alive/1`) is read once per probe for a
pid homed on a sibling scheduler and written only at spawn / exit. The
hottest named reader is OTP's `logger_h_common:log/2`, which probes the
owner pid on EVERY log event; at the N=CPU default the owner frequently
lives on a sibling, so the probe falls through to the set. The pre-lever
shape was a single `Arc<RwLock<HashSet<ErlPid>>>`, so every cross-
scheduler probe took the ONE global read lock and the read-side atomic
serialised on one cache line across all readers.

The set is now sharded into `NUM_SHARDS` (= 16) independent
`RwLock<HashSet<ErlPid>>` buckets behind `Arc<LiveSet>` (the outer lock
is gone). The shard key is the low bits of the local pid `id`, which the
`PidGenerator` increments by one per spawn, so consecutive pids round-
robin across the shards. A `contains` probe locks ONE shard (read); a
concurrent probe for a pid in a different shard takes a different lock
and does not bounce this probe's cache line. Writes (spawn insert, exit
remove) lock only the owning shard, so an exit on shard K does not
block a probe on shard J. The four `table.rs` call sites (spawn insert,
`is_alive_observed` contains, exit remove, halt remove) dropped their
`.write()/.read().expect()` wrappers and now call `insert` / `remove` /
`contains` directly on the shared `Arc<LiveSet>`.

Sharding (not `ArcSwap` copy-on-write) is the sound fit here: the set
can hold thousands of live pids under supervision churn, so a COW
snapshot would be O(set size) per spawn / exit. A future lever could go
fully lock-free (epoch-based reclamation / a dense generation-indexed
table); this lever removes the single global lock from the hot path at
low risk and leaves the shape open to that later swap.

Liveness contract preserved: a `contains` racing a `remove` on the same
shard observes pre- or post-remove (the shard `RwLock` serialises the
two), the same window the pre-lever single-lock set had. OTP allows a
just-exited process to read alive-or-dead in this window; the sharded
set keeps it, no wider. Migration still never touches the set. Stress:
`concurrent_contains_vs_remove_stays_defined` and
`multi_thread_spawn_exit_probe_churn_across_all_shards` prove the
contract holds under N-way contention; the existing
`cross_sched_is_process_alive` suite stays green.

Measurement (powersave governor, so relative A/B only, needs quiet-host
verification): `benches/live_set_contains.rs` drives `contains` from N
threads with a per-thread pseudo-random probe walk over 4096 live pids.
Per-probe cost: legacy (single global lock) climbs ~33 ns at N=1 to
~80-145 ns at N=4-16, while sharded stays flat at ~22-31 ns at every N,
with parity at N=1 (no single-scheduler regression). The curve shape
(legacy climbs, sharded flat) is the defensible signal on a busy host;
the absolute wall-clock headline needs a quiet-host run.

### per-message delivery cost note (2026-06-14)

A profiling pass on the `ring` workload (the Gate-2 scheduler/spawn
residual) examined `Process::push_with_token` / the `send` path, which
runs once per message (~50-90 per scheduler slot in ring). Findings:
the empty collections in `Process::new` (links/monitors/dictionary maps)
already allocate nothing until first use (Rust std `HashMap`/`BTreeSet`/
`VecDeque` are lazy), so there is no eager-allocation lever left here
after the X-register right-size. The dominant per-message cost on the
ring (gen_server-shaped, mailbox depth ~1) is `Term::copy_into`
(`dreamvm-gc`/`dreamvm-term`), not the process-crate bookkeeping. See
`docs/perf/status.md` ("ring lever localisation").

### send-envelope fan-out lever (2026-06-14, DONE)

A second profiling pass isolated the **send ENVELOPE** -- the non-copy
half of a send (mailbox node + token slot + enqueue bookkeeping) -- at
**fan-out scale** (one publish to N subscribers), the Phoenix-PubSub
shape ring does not exercise. `benches/send_envelope.rs` pushes an
immediate-integer payload (so `copy_into` is a no-op-shaped word copy and
the measurement reflects the envelope, not the copy) to N fresh mailboxes.
Baseline under `--features unsafe-arena`: ~30.5 ns/elem at fan-out 64,
~39.7 ns/elem at fan-out 256.

The 64 B unboxed `Option<SeqTraceToken>` slot **is** a measurable lever at
fan-out scale (the earlier "~0.2% on ring" estimate held only at depth ~1):
the token slot is 8x the 8 B `Term` slot, so every fresh subscriber mailbox
pays a token-queue realloc 8x larger than its message queue, and a publish
pays it N times. Boxing the slot to `Option<Box<SeqTraceToken>>` (8 B; `None`
is a null pointer, free) cut the bench **~17% at fan-out 64 and ~10% at
fan-out 256**, with `None` allocating nothing and the `Some` heap allocation
paid only when seq_trace is active. The "cross-crate API churn" the earlier
note feared did not materialise: `Box`'s `Deref` made every external (test-
only) read site in `dreamvm-bif-erlang` / `dreamvm-interp` /
`dreamvm-distribution` compile unchanged, and the public
`push_with_token` / `consume_current_message_token` signatures stayed
`Option<SeqTraceToken>`. seq_trace lockstep (the desync-fix tests) verified
green both flip states. The residual fan-out-256 cost is allocator/cache-
bound (the two per-mailbox `VecDeque` first-push reallocs + working-set
pressure across N fresh processes), a deeper lever than the token slot.

## Test strategy

- **Constructed-input tests** in `src/`:
  - `pid_gen`: PID uniqueness and monotonicity.
  - `process`: fresh-process field invariants; `SpawnDefaults`
    inheritance. The `SpawnDefaults`-mutating tests share a test-local
    `Mutex` (`spawn_defaults_guard`) because `Process::new` reads the
    process-global `SPAWN_DEFAULTS`; without serialisation a sibling write
    races the read under the parallel `--workspace` run.
  - `signals`: link/unlink, monitor/demonitor, exit delivery
    (all routing cases + kill), process_flag, hibernate.
  - `signal_queue`: typed-signal push/pop/drain ordering.
  - `table`: spawn, spawn_link, send, link, unlink, monitor,
    demonitor, exit propagation (normal/abnormal/monitor-DOWN),
    hibernate.
- **Executable oracle**: `tests/oracle.rs` drives the curated
  `tests/oracles/process_oracle.toml` against the `mise.toml`-pinned OTP
  (29.0.1), asserting the provenance version at load. Process-lifecycle
  bytecode behaviour (spawn + send + receive end-to-end, link-failure exit
  propagation) is covered by the cross-crate `.beam` fixtures in the
  interp/sched suites and the top-level `dreamvm/benches/ring.rs`; this
  crate carries no `.beam` fixtures of its own (it is sans-io and has no
  bytecode-execution path).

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
- `dreamvm-timer` (workspace dep). `TimerWheel` embedded in `ProcessTable`
  for `receive ... after` deadline tracking.
- `dreamvm-bif-traits` (workspace dep). `ExportLookup` -- the
  per-`Scheduler` export-registry hook that `erlang:function_exported/3`
  queries through `&mut ProcessTable`.
- `erly-symbols` (workspace dep). `erly_symbols::Pid`, `erly_symbols::Ref`
  as canonical identity types per ADR 0004.
- `tracing` (workspace dep). Send / exit instrumentation in `ProcessTable`.
- Dev-only: `serde` + `toml` deserialise `tests/oracles/process_oracle.toml`
  in the `tests/oracle.rs` oracle harness.

## BEAM-compat deviations

- **Signal drain at LoopRec AND reduction boundaries (A.15) -- RESOLVED.**
  `drain_signals` is called at both `LoopRec` dispatch boundaries (matching
  OTP's `erts_proc_sig_receive_helper` at `msg_instrs.tab:88`) AND at the
  reduction-budget preemption point in `dispatch_loop` (matching OTP's
  `erts_proc_sig_fetch` at `msg_instrs.tab:69-71`). A CPU-bound process
  that never reaches a `receive` now sees queued exit signals at each
  scheduler yield. Tests: `signal_drain_at_reduction_boundary_kills_non_receiving_loop`
  and `signal_drain_at_reduction_boundary_normal_exit_is_noop` in
  `dreamvm-sched/tests/signal_drain.rs`. OTP citations: `msg_instrs.tab:69-71`,
  `beam_common.c:1587`.

- **`unlink/1` async protocol -- RESOLVED (v0.6 process-model batch).** OTP's
  `unlink(Pid)` is async: the unlinker sends `Signal::Unlink { id, from }` to
  the target; the target removes `from` from its own `links` and replies with
  `Signal::UnlinkAck { id, from: self }`; the unlinker removes the target from
  its own `links` only on receipt of the ack. Until the ack arrives, an exit
  signal from the target still propagates along the link (the link is still live
  on the caller's side). Implementation: `Signal::UnlinkAck` variant, per-process
  `links_unlinking: HashMap<ErlPid, u64>`, `next_unlink_id()` counter, changed
  `bif_unlink` semantics, `drain_signals` handlers for both `Unlink` and
  `UnlinkAck`. Dead-target path removes immediately (no ack will arrive). OTP
  refs: `bif.c::unlink_1` line 1213; `erl_proc_sig_queue.c:6693, 6752`.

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
- **Exit-propagation order -- RESOLVED (v0.6 signal-queue fixes).**
  `Process.links` is now `BTreeSet<ErlPid>` (ascending pid order),
  matching C BEAM's `erts_link_tree` (AA-tree) iteration order.
  The `HashSet`-randomised order is gone.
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

- **Unbounded signal queue** (post-mortem D) -- **RESOLVED via M5.** The
  in-transit `VecDeque<Signal>` is bounded by the additive, default-OFF
  `max_signal_queue_len` cap, enforced at slot entry in `dreamvm-sched`'s
  `run_one` (a process whose signal queue reaches `N` is terminated with the
  trappable `{signal_queue_overflow, N}`). OTP places no length bound on its own
  `sig_inq`, so this is a DREAM-only correctness bound. See
  `docs/crates/dreamvm-sched.md` "M5" and `tests/signal_queue_cap.rs`.
- **`pending_signal_wakeups` renamed to `pending_wakeups`** (post-mortem #6,
  resolved). C2 fix-pass reused the field for message-arrival wakeups;
  the name was misleading so it was renamed to `pending_wakeups`
  (ProcessTable + scheduler + dist/router call sites updated).
- **`erly_symbols::Pid` allocation atomicity under multi-scheduler
  spawn pressure** (post-mortem H). Whether `Pid::new` uses
  `AtomicU64::fetch_add` vs a Mutex is untested. ABA semantics on
  creation-counter rollover also not exercised. **ERLY-OWNED**: routes
  to `~/projects/erly/crates/erly-symbols/`; cross-ref here because
  multi-scheduler spawn pressure is the forcing consumer. v0.6-IN.
- **`Signal::Down` producer -- RESOLVED (v0.6 signal-queue fixes).**
  `ProcessTable::exit_process` now routes DOWN through `Signal::Down`
  in the signal queue rather than injecting directly into the observer
  mailbox. The drain loop converts it to a `{'DOWN', Ref, process, Pid,
  Reason}` message at the observer's next `LoopRec`. Relative ordering
  with other queued signals is now correct. `SignalQueue::flush_down_signal`
  handles the `demonitor(Ref, [flush])` scrub from the signal queue.
