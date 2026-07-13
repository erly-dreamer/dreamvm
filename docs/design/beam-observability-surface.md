# BEAM observability surface -- v0.6 scope + roadmap

Status: Decided (governs ADR 0016)
Date: 2026-06-12

A production-grade drop-in BEAM replacement must let the *standard
BEAM observability tools* observe it: `:dbg`, `:recon`, `observer` /
`observer_cli`, `:tprof` / `:eprof` / `:fprof`, `:seq_trace`,
`erlang:system_monitor/2`, and the introspection BIFs those tools
drive (`process_info`, `statistics`, `system_info`). This document
inventories the OTP surface, records the current DREAM state (much is
already landed), draws the v0.6 IN/OUT boundary, and lays out the
chunked roadmap an implementor executes against. ADR 0016 is the core
commitment; this doc is the detail.

The governing constraint is `docs/stewardship/beam-compatibility.md`:
observability is "Better observability ... additive instrumentation
that does not change behaviour observed by user code." But the trace
*messages themselves are observable terms* -- a `.beam` tracer process
(or `:dbg`'s handler) pattern-matches on `{trace, Pid, call, {M,F,A}}`.
So the message *shapes* are non-negotiable BEAM-compat surface even
though the act of tracing is additive. The oracle strategy (section 7)
pins those shapes against OTP 29.0.1.

## 0. Current state (what is already landed)

The observability surface is far more built-out than the scattered
backlog entries suggested. Verified against the tree on
`agent-slot-2` (2026-06-12):

| Surface                                   | State   |
| ----------------------------------------- | ------- |
| `erlang:trace/3` (legacy + `all`/`new`/`existing`) | LANDED (public BIF forwarder -- O5; substrate `erts_internal:trace/3`) |
| `erlang:trace/4` (OTP-27 sessions)        | LANDED  |
| `erlang:trace_pattern/2,3,4`              | LANDED (match-spec stored AND evaluated -- O1; public `/2,/3` BIF forwarders -- O5) |
| Session tracer routing (`trace:session_create(_, Tracer, _)`) | LANDED (O5 -- stored + resolved so events reach the dedicated tracer process, not the API caller) |
| `:dbg` / `recon_trace` end-to-end (tracer PROCESS) | LANDED (O5 -- the VM call-trace path is byte-exact vs OTP 29.0.1: `erlang:trace_pattern(MFA,MS,[local])` + `erlang:trace(W,true,[call,{tracer,T}])` delivers exactly the OTP sequence with NO trace-all flood, pinned by the `dbg_trace_smoke`/`tpl_tail_call`/`tpl_whitelist` fixtures. The call-trace WHITELIST is enforced -- the `call` flag without a pattern traces nothing. The live-`dbg`-server gap is CLOSED: `dbg:tpl(M,F,[])` / `dbg:tp` install the pattern with an EMPTY match-spec `[]`, which OTP treats as `[{'_',[],[]}]` (trace unconditionally, no match program); DREAM compiled `[]` to a zero-clause program that matched nothing, silently suppressing every call traced through the live server. `parse_match_spec` now maps `[]` to `Enable`, pinned failing-first by the `dbg_tpl_empty_ms` fixture + `dbg_tpl_empty_ms_oracle`. This unblocks `:dbg` / `:recon_trace` / `observer_cli` call tracing / `et` end-to-end) |
| `:dbg` IP-tracer port (remote client attach) | PARTIAL (O9 -- the IP-tracer port DRIVER + OTP-faithful wire framing + drop-coalescing queue + `PortTable` routing + `{tracer, Port}` BIF acceptance LANDED and round-trip-tested vs a `dbg:trace_client(ip,...)` decoder; the live interp emit-site routing + listener/accept wiring is the remaining scheduler-side integration) |
| `erlang:trace_info/2`                     | LANDED  |
| Trace flags emitting end-to-end: `call`, `return_to`, `send`, `receive`, `procs` (spawn+exit), `gc` (minor+major) | LANDED  |
| `call_count` accumulator (`:tprof`/`:cprof`) | LANDED  |
| `erlang:system_monitor/2` `long_gc`, `long_schedule` | LANDED  |
| `erlang:system_monitor/2` `large_heap`    | PARTIAL (`#[ignore]`'d, blocked on the GC bug) |
| `erlang:system_monitor/2` `long_message_queue` | LANDED (O3 -- edge-triggered watermark) |
| `erlang:system_monitor/2` `busy_port`, `busy_dist_port` | OPTION + SHAPE LANDED (O3); no live trigger -- DREAM has no port back-pressure |
| `erlang:system_profile/2`                 | LANDED (`runnable_procs` + `scheduler` emission at the slot schedule-in/out boundaries; `{profile, Pid, Activity, MFA\|0, Ts}` TUPLE5 + `{profile, scheduler, Id, Activity, Count, Ts}` TUPLE6, NOW/mono/strict-mono Ts; the `from == receiver` self-drop so a self-registered profiler never receives messages about its own transitions -- O-obs). `exclusive` / `runnable_ports` are a MODEL DIFFERENCE, not a stub -- see below |
| `seq_trace` token propagation (set/get/print + serial/label threading through send -> mailbox -> receive) | LANDED (local AND cross-node -- O6) |
| `seq_trace` cross-node token on the dist wire (`_TT` opcodes carry the token 5-tuple, encode + decode + re-establish) | LANDED (O6) |
| `seq_trace` *event* emission (`{seq_trace, Label, {send\|receive\|print, ...}}` to a system seq tracer) | LANDED (system-seq-tracer registry + event builder; local AND cross-node) |
| `process_info/1,2` (~40 keys real)        | LANDED  |
| `process_info` cross-process `backtrace`/`stack_size`/`dictionary`/`catchlevel`/`label`/`garbage_collection_info`/`sequential_trace_token` | PARTIAL (honest stubs: `not_implemented`/`[]`) |
| `statistics/1` (most keys), `scheduler_wall_time` | LANDED (single-scheduler proxies) |
| `statistics(garbage_collection)` -> `{NumGcs, WordsReclaimed, 0}` | LANDED (node-wide aggregate in `dreamvm-gc::node_accounting`, recorded at the scheduler GC trigger; words == reclaimed `Term` cells, 1 word each under NaN-boxed packing -- O-obs) |
| `statistics(io)` -> `{{input, In}, {output, Out}}` | LANDED (per-VM typed aggregate in `dreamvm-resources::io_accounting`; spawned/fd ports and native inet/TLS/distribution objects capture the handle before async I/O; console counters are summed separately; file I/O remains excluded -- O-obs) |
| `statistics(microstate_accounting)` + `system_flag(microstate_accounting, true\|false\|reset)` | LANDED (faithful subset: per-scheduler thread-state timing instrumented at the run-loop slot phases; states `aux`/`emulator`/`gc`/`other`/`sleep`; `check_io`/`port` omitted -- no DREAM thread analogue; disabled-default zero-cost; counters in ns matching `perf_counter_unit`; `dreamvm-bif-erlang::msacc` + `dreamvm-sched` run_loop) |
| Trace timestamp flags (`timestamp`/`monotonic_timestamp`/`strict_monotonic_timestamp` -> `{trace_ts, ...}` 5-tuple) | LANDED (O2) |
| `procs` event completeness (`register`/`unregister`/`link`/`unlink`/`getting_(un)linked`) | LANDED (O2) |
| `TRACE_SCHED` (`running`) `in`/`out` events | LANDED (O2) |
| `TRACE_SCHED_EXIT` (`exiting`) `in_exiting`/`out_exiting` events | LANDED (O2) |
| Trace differential oracle (`xtask gen-trace-oracle` + committed `trace_oracle.toml` + the consolidated `trace_oracle.rs` differential + `check-trace-oracle` provenance gate) | LANDED (O7) |

Trace logic lives across the new `dreamvm-trace` crate (L5 -- the shared
flag types + match-spec storage + session registries + timestamp/message
builders, extracted by O8), `dreamvm-bif-erlang/src/trace.rs` (the BIF
surface + the `VmRegistries`-coupled emit helpers, now depending on
`dreamvm-trace`), `dreamvm-bif-erlang/src/seq_trace.rs`, and ~10 emit
dispatch sites in `dreamvm-interp/src/lib.rs` +
`dreamvm-sched/src/run_loop/`. The `F_TRACE_*` constants moved out of
`dreamvm-process/src/trace_flags.rs` into `dreamvm-trace::flags` (O8).

So v0.6 observability is **closing gaps in a working surface, not a
greenfield build.** The roadmap (section 8) is sized accordingly.

### `system_profile/2`: delivery semantics + the `runnable_ports` / `exclusive` model difference

The `system_profile/2` option list parses all four OTP activities
(`runnable_procs`, `runnable_ports`, `exclusive`, `scheduler`) and reads
them back in OTP's fixed order (`canonicalize_system_profile_opts`,
`erl_bif_trace.c::system_profile_2`), so registering any of them is
accepted -- no `badarg` surprise. `runnable_procs` and `scheduler`
*emit*; `runnable_ports` and `exclusive` do not, and that is a principled
model difference, not a missing feature:

- **`runnable_ports`.** OTP's `profile_runnable_port(pp, am_active |
  am_inactive)` (`erl_trace.c:2330`) fires from the port-task machinery
  (`erl_port_task.c:1115` / `:1563`) exactly when a *BEAM-scheduled port*
  is enqueued to / dequeued from a **port run-queue** (`enqueue_port`,
  `ERTS_PTS_FLG_IN_RUNQ`). Ports in C BEAM are first-class scheduled
  entities: they carry a reduction budget, sit on a run-queue, and are
  dispatched by a scheduler thread. DREAM has no such entity. Ports are
  host-driven tokio tasks (`dreamvm-port`: a driver task per port, data
  surfaced via `tokio::sync::Notify`); there is no port run-queue, no
  `IN_RUNQ` transition, and nothing observable to profile as a port
  "becoming runnable". So `runnable_ports` has genuinely no analogue.
  This is observably indistinguishable from OTP for pure-BEAM code: an
  OTP node with no active ports emits zero `runnable_ports` messages too
  (empirically confirmed against OTP 29.0.1), and DREAM's `file` / `inet`
  work is native BIFs that never were BEAM ports (the same layering the
  `statistics(io)` row notes -- those BIFs bypass the port layer).

- **`exclusive`.** A modifier on the port/proc `active` emit: OTP suppresses
  the `active` message for a port whose scheduling flags carry
  `ERTS_PTS_FLG_EXEC_IMM` (`erl_port_task.c:1562`) -- the
  immediate-execution path. It is meaningful only inside the same
  port-task + dirty-scheduler machinery that `runnable_ports` rides on, so
  with no scheduled-port model it likewise has no analogue.

**Delivery is async-shaped already; the load-bearing fix was the self-drop.**
OTP builds each profile message and calls
`enqueue_sys_msg_unlocked(SYS_MSG_TYPE_SYSPROF, from, NIL, msg, ...)`
(`erl_trace.c:2405` / `:1990`), appending to one global system-message
queue that the dedicated `sys_msg_dispatcher` thread drains FIFO. For a
SYSPROF entry the dispatcher resolves the receiver at delivery
(`receiver = erts_get_system_profile()`, `erl_trace.c:2766`) and then
`erts_queue_message(profiler, ..., am_system)` onto the profiler's
mailbox. DREAM emits inline from the schedule boundary via
`ProcessTable::deliver_external`, which is precisely the dispatcher's
final step: it *enqueues* onto the profiler's mailbox and marks it
runnable, so the profiler consumes the message on its own next slot (not
synchronously inside the emitting context). At N=1 the emit call order is
the FIFO order, so the delivered message ordering already matches OTP;
the only behaviour the separate dispatcher thread adds that is observable
and deterministic is the **`from == receiver` drop** (`erl_trace.c:2769`):
`from` for `runnable_procs` is the profiled pid, so a process that
registered itself as the profiler must NOT receive profile messages about
its own runnable transitions. DREAM previously delivered those
self-messages (verified: a self-registered `[runnable_procs]` profiler
saw 6 `{profile, Self, ...}` entries where OTP 29.0.1 delivers 0), which
also fed the profiler's own wakes back into its mailbox. The schedule-in
/ schedule-out hooks now consult `is_system_profiler` to reproduce the
drop; scheduler-activity messages are enqueued by OTP with `from = NIL`
and so are never self-dropped. Pinned by
`runnable_procs_self_drop_oracle.rs`.

A separate global sys-message queue + dispatcher thread (the rest of
OTP's machinery) buys nothing observable at N=1 -- it exists in C BEAM
because emit sites run under process main locks and cannot safely queue
to an arbitrary mailbox inline, a constraint DREAM's scheduler-owns-table
model does not have. A cross-scheduler serialization point is an R6
(multi-scheduler) concern; it is not built here because no reachable test
distinguishes it from the mailbox-enqueue path, and building it now would
be a speculative costume (`simplicity.md`).

## 1. `erlang:trace/3` + `trace_pattern/3` -- the workhorse

`erlang:trace/3`, `trace_pattern/3`, and `trace_info/2` are the
primitives every Erlang/Elixir trace tool sits on. `:dbg`, `:recon`,
`:redbug`, `:tprof`, and `proper`'s stateful machinery all drive them.
The OTP-27 `trace:session_*` module
(`~/github/erlang/otp/lib/kernel/src/trace.erl`) is a thin session-
scoped wrapper -- `trace:process(S, Pid, How, Flags)` maps directly to
`erlang:trace(Pid, How, Flags)` with a session handle (the module's own
mapping table, lines 96-104). `erlang:trace/3` is **not deprecated** in
OTP 29; both APIs coexist. DREAM already implements both
(`bif_erts_internal_trace_3` and `_4`).

### Trace flags (OTP `erl_bif_trace.c:759-810`, `erl_process.h:1731`)

| Flag atom            | OTP `F_TRACE_*`        | DREAM state | v0.6 call |
| -------------------- | ---------------------- | ----------- | --------- |
| `send`               | `F_TRACE_SEND`         | LANDED      | IN        |
| `'receive'`          | `F_TRACE_RECEIVE`      | LANDED      | IN        |
| `call`               | `F_TRACE_CALLS`        | LANDED      | IN        |
| `return_to`          | `F_TRACE_RETURN_TO`    | LANDED      | IN        |
| `procs`              | `F_TRACE_PROCS`        | LANDED (spawn/exit + register/unregister/link/unlink/getting_(un)linked -- O2) | IN |
| `garbage_collection` | `F_TRACE_GC`           | LANDED (minor+major) | IN |
| `running`            | `F_TRACE_SCHED`        | LANDED (`in`/`out` at slot boundaries -- O2) | IN |
| `exiting`            | `F_TRACE_SCHED_EXIT`   | LANDED (`in_exiting`/`out_exiting` -- O2) | IN |
| `set_on_spawn` / `set_on_first_spawn` / `set_on_link` / `set_on_first_link` | `F_TRACE_SOS/SOS1/SOL/SOL1` | LANDED (spawn + link inheritance: child/target inherits the parent/linker's `TRACEE_FLAGS` subset + tracer; the `*_first_*` variants self-clear `SOS1\|SOS` / `SOL1\|SOL` on both sides after the first spawn/link -- driven by the SOS/SOL inheritance oracle) | IN (needed by `:dbg`'s `sos`/`sol` and `spawn`-heavy traces) |
| `arity`              | `F_TRACE_ARITY_ONLY`   | LANDED      | IN        |
| `timestamp` / `monotonic_timestamp` / `strict_monotonic_timestamp` | `F_NOW_TS` / `F_MON_TS` / `F_STRICT_MON_TS` | LANDED (the 5-tuple `{trace_ts, ...}` form -- O2) | IN (`:dbg`'s default `[timestamp]`) |
| `running_procs` / `running_ports` | `F_TRACE_SCHED_PROCS/PORTS` | ABSENT | CONTINGENT (port scheduling; ports are minimal in DREAM) |
| `monotonic_timestamp` cpu (`cpu_timestamp`) | (system flag) | ABSENT | OUT (rarely consumed; loud `notsup`) |
| `silent`             | `F_TRACE_SILENT`       | parsed -> None | IN (small; `:dbg`'s `{silent,true}` match-spec action toggles it) |

**Decision: the full process-trace flag set is v0.6-IN, including the
timestamp variants and the `running`/`exiting` scheduler events.** A
drop-in BEAM that `:dbg`-traces a call but emits no `{trace_ts, ...}`
when the user passed `[timestamp]` has diverged on an observable term
shape. The timestamp flags are cheap (the event tuple gains a trailing
element); `running`/`exiting` need two emit sites at the slot
schedule-in / schedule-out boundary (DREAM's `run_one` already has both
boundaries). `running_procs`/`running_ports` (port-scheduler events)
are CONTINGENT -- DREAM's port surface is minimal and no headline tool
requires them.

### `trace_pattern/3` and match specs

This was the **largest remaining trace gap; closed by O1.** DREAM parsed
the match spec and stored it, but `MatchSpec(_)` was treated as a plain
`Enable` -- the guard/action body was never evaluated at the call site.
O1 wires the stored spec through the shared `dreamvm-ets` evaluator
(TRACE dialect) at the call site, gating the `call` event on the guard
result and running the `{message}` / `{return_trace}` / `{exception_trace}`
/ `{silent}` actions (see section 8 item 1 / section 9 O1). OTP's trace
match specs
(`~/github/erlang/otp/erts/emulator/beam/erl_db_util.c`, the
`db_prog_match` engine shared with ETS) gate whether the trace event
fires and run actions (`{message, ...}`, `{return_trace}`,
`{exception_trace}`, `{caller}`, `{silent, Bool}`, `enable_trace` /
`disable_trace`). `:dbg`'s `dbg:tp(M, F, A, MatchSpec)` and `:recon`'s
`recon_trace:calls/2` are built entirely on match-spec actions
(`return_trace` is how you see the return value of a traced call).

DREAM already has a match-spec evaluation engine for ETS
(`dreamvm-ets`, the `eval_expr`/`eval_guard` body). **Decision: v0.6
reuses the ETS match-spec evaluator for trace match specs** (the OTP C
code shares `db_prog_match` between ETS and tracing; DREAM should share
its Rust analogue). The trace-specific actions (`return_trace`,
`exception_trace`, `message`, `caller`, `silent`, `enable_trace`,
`disable_trace`, `process_dump`) are the new surface; the guard
evaluation is reuse. This is v0.6-IN: without it `:dbg`/`:recon` call
traces are wrong (they fire unconditionally and never show returns).

`call_count` and `call_time` per-MFA: `call_count` is LANDED
(`:tprof` call_count mode passes). `call_time` (a per-MFA wall-time
accumulator, `:eprof`/`:tprof` time mode) is **CONTINGENT** -- the
accumulator wiring is real work and `:eprof`/`:fprof` are ERLY-OWNED
(see section 6); promote when the runtime-tools wrapper lands and a
consumer drives time mode.

## 2. `erlang:system_monitor/2`

OTP options (`~/github/erlang/otp/erts/emulator/beam/erl_trace.c`):
`long_gc` (1652), `long_schedule` (1521/1584), `large_heap` (1723),
`busy_port` (1935), `busy_dist_port` (1947), and OTP-29's
`long_message_queue` (1889/1914). The monitor message is
`{monitor, Pid|Port, Tag, Info}` (a TUPLE4, e.g. line 1652).

| Option                | DREAM state | v0.6 call |
| --------------------- | ----------- | --------- |
| `long_gc`             | LANDED      | IN        |
| `long_schedule`       | LANDED      | IN        |
| `large_heap`          | LANDED      | IN        |
| `busy_port`           | OPTION + SHAPE LANDED (O3); no live trigger | IN |
| `busy_dist_port`      | OPTION + SHAPE LANDED (O3); no live trigger | IN |
| `long_message_queue`  | LANDED (O3, OTP 29 new) | IN |

**Decision: the full `system_monitor/2` surface is v0.6-IN.** It is the
canonical production back-pressure / pathology signal; operators wire
it into their supervision trees and `os_mon`/telemetry pipelines.

`large_heap` was previously blocked by the `erlang:garbage_collect/0`
deferred-GC bug (GC ran at the slot boundary *after* `deallocate` had
dropped `y_top`, so the heap shrank below the threshold before the
monitor check). **RESOLVED:** the self-GC BIFs (`garbage_collect/{0,1}`
on self, `erts_internal:garbage_collect/1`) now arm a table-level
`pending_self_gc` one-shot, and the interpreter yields the slot
immediately after the BIF returns (via the already-wired
`DispatchStep::Yield` suspension path -- *not* budget-based preemption,
so it did not depend on the `erlang:yield/0` stub). The slot-boundary GC
then collects with the caller's live X-registers and Y-stack intact as
roots, so frame-rooted data survives and `large_heap` fires correctly.
`system_monitor_large_heap_fires` is un-`#[ignore]`'d and green.

`busy_port` / `busy_dist_port` need a back-pressure signal from the
port + dist send paths (the busy-queue high/low watermark). DREAM has
no port/dist busy-queue instrumentation today (backlog "Production
monitor hooks") -- ports neither carry a busy-queue watermark nor
suspend a sending process, so the OTP trigger condition (a process
*suspended* on a busy port) cannot arise. **O3 landed the observable
half**: the `busy_port` / `busy_dist_port` *options* parse and
round-trip through `system_monitor/2` (a `.beam` setting them does not
badarg, matching OTP), and the OTP-29.0.1-probed message shape
`{monitor, SusPid, busy_port|busy_dist_port, Port}` is built by
`build_busy_port_monitor_msg` (`dreamvm-sched/src/run_loop/helpers.rs`),
pinned by a constructed-input test. The *trigger* is intentionally
unwired: when DREAM grows a port busy-queue + send-suspension mechanism
(the same chunk that pairs the dist busy signal with the ADR-0014
dist-inbox work), it calls that builder and delivers -- no
message-shape work is then owed. `long_message_queue` (OTP 29) **LANDED
fully** as an edge-triggered mailbox-length watermark: see O3 below.

## 3. `seq_trace`

Sequential tracing tags messages with a token that propagates through
sends, building a causal trace of a request as it flows across
processes (`~/github/erlang/otp/lib/kernel/src/seq_trace.erl`,
`erts/emulator/beam/erl_bif_trace.c` seq-token handling). It is how you
trace a single request through a gen_server call chain; OTP's
`seq_trace` + `Phoenix.Tracer`-style causality tools use it.

DREAM has the **token-propagation** half LANDED, local AND cross-node:
`set_token`, `get_token`, `print`, `reset_trace`,
label/serial/send/receive/timestamp components, with the token
propagating through sends (serial increments, sender's `serial_curr`
becomes receiver's `serial_prev`) and `seq_trace:print` reporting
whether it *would* fire. Cross-node, the token rides the dist wire on
the `_TT` control-message opcodes (O6 -- see below).

A note on the OTP wire mechanism: OTP does **not** ship a standalone
`DOP_SEQ_TRACE_TOKEN` (op 6) control message in the modern protocol --
that opcode is unused in the emulator. The token rides as the trailing
element of the `_TT` control tuples (`DOP_SEND_TT` op 12,
`DOP_REG_SEND_TT` op 16, `DOP_SEND_SENDER_TT` op 23, and the exit
variants), which is exactly what DREAM emits. The earlier "wire
`DOP_SEQ_TRACE_TOKEN` preceding the payload" framing was imprecise; the
`_TT`-opcode mechanism is the BEAM-faithful one.

The **`seq_trace` event emission** surface is now LANDED -- the
`{seq_trace, Label, {Type, {Lastcnt, Serial}, Sender, Receiver, Msg}
[, Timestamp]}` messages OTP delivers to a *system seq tracer*
(`seq_trace:set_system_tracer/1`, `erts_get_system_seq_tracer`):

- **System-seq-tracer registry.** A node-global tracer pid lives on
  `VmRegistries::system_seq_tracer`. `seq_trace:set_system_tracer/1`
  routes through `erlang:system_flag(sequential_tracer, Pid | false)`;
  `seq_trace:get_system_tracer/0` through
  `erlang:system_info(sequential_tracer)`. OTP analog:
  `erts_set_system_seq_tracer` / `erts_get_system_seq_tracer`
  (`erl_trace.c:449-490`).
- **Event builder.** When a process with an active token does a SEND
  (the `!` operator's `op_send` and the `erlang:send/2,3` BIF), a
  RECEIVE (`op_remove_message`, reading the token as it ARRIVED so the
  `{Lastcnt, Serial}` and `Sender` match OTP's unmutated fields), or
  `seq_trace:print/1,2`, DREAM emits the OTP-exact 5-tuple Info
  `{Type, {Lastcnt, Serial}, Sender, Receiver, Msg}` wrapped as
  `{seq_trace, Label, Info [, Timestamp]}`, gated on the matching token
  flag + the system tracer being set. The optional 4th timestamp
  element rides under the token's `timestamp` /
  `(strict_)monotonic_timestamp` flags. OTP analog:
  `seq_trace_output_generic` (`erl_trace.c:968`). The SEND event reads
  the sender's POST-increment serial (`deliver_send` runs OTP's
  `seq_trace_update_serial` first); `SeqTraceToken` now retains the
  `sender` pid (stamped at send time, carried across the dist wire) so
  the `Sender` slot is faithful.
- **Cross-node.** Node-agnostic: the local events land where the
  send/receive happen, and the cross-node case falls out of the O6
  token plumbing for free -- a remote send emits the SEND event on the
  origin node (`op_send` / `bif_send`), and the arrived token (decoded
  by `try_from_dist_term`, sender pid included) drives the RECEIVE event
  on the destination node through the same `op_remove_message` hook.

Differential: the `seq_trace_send_recv` scenario in the trace oracle
(`crates/dreamvm-sched/tests/oracles/trace_oracle.toml`, fixture
`seq_trace_events`) captures the three-event sequence against OTP 29.0.1
and asserts message-for-message equality.

Ordinary process `receive` tracing is deliberately earlier than this
sequential-trace hook. OTP calls `trace_receive` when a message becomes
visible in the mailbox (`handle_message_enqueued_tracing` in
`erl_proc_sig_queue.c`), including messages that the current selective receive
will skip. DREAM uses the scheduler-installed `ProcessTable` visibility hook
for the same timing. Removing the selected message applies only the sequential
token semantics described above.

**Decision: `seq_trace` is v0.6-IN, including cross-node token
propagation (LANDED, O6).** Sequential tracing whose causality silently
breaks the moment a message crosses a node boundary is a real
divergence for a *clustered* drop-in BEAM (DREAM's headline workload is
clustered Phoenix). The cross-node piece is bounded and done: the token
5-tuple `{Flags, Label, Serial, Sender, LastCnt}` is encoded on send
(`SeqTraceToken::to_token_tuple`) and reconstructed on receive
(`SeqTraceToken::try_from_dist_term` -> `apply_inbound_seq_trace_token`),
gated by 2-node wire round-trips in both directions (inbound decode +
outbound encode). The **event-emission** surface (the system seq tracer
+ `{seq_trace, ...}` messages) LANDED as the chunk sequenced after O6 --
the *local* events emit where send/receive/print happen (the substrate
is node-agnostic), and the cross-node events fall out of the already-
wired token plumbing. See the `seq_trace` event-emission detail in
section 3 above.

## 4. `process_info/1,2`, `statistics/1`, `scheduler_wall_time`

These are the introspection BIFs `observer` / `observer_cli` / `:recon`
poll. The bulk is LANDED (~40 `process_info` keys real; most
`statistics/1` keys wired; `scheduler_wall_time` enabled via
`erts_internal:scheduler_wall_time/1`).

**Remaining `process_info` keys returning `not_implemented` / `[]`**
(all honest stubs, never `badarg`): `backtrace`, `stack_size`,
`dictionary` (cross-process), `catchlevel`, `label`,
`garbage_collection_info`, `sequential_trace_token` (the live 5-tuple).
Each has the same root cause: the value lives in `ProcessImpl` at
layer 7, unreachable from the layer-6 BIF surface for a *non-self* pid
(self is served by an interp intercept). OTP citations are already in
the backlog (`erl_bif_info.c:2168` catchlevel, `:2304` label, `:2096`
garbage_collection_info, `:2161` seq token).

**Decision: cross-process `process_info` completeness is v0.6-IN, and
it shares one substrate fix with three other backlog items** -- the
per-process "snapshot live frames / stack / dictionary from layer 7"
mechanism that `soft_purge` / `check_process_code` / `backtrace` all
need (backlog "Per-process live-frame tracking", the layer-6/7 split).
This is the single highest-leverage observability substrate item: one
snapshot mechanism closes the whole cluster. It is architectural (XL),
so it is sequenced as its own chunk and the keys land behind it.

`statistics(garbage_collection)` and `statistics(io)` return zeroed
tuples today; they need GC-aggregate and port-IO byte counters
respectively. v0.6-IN (observer's "IO" and "GC" panes read them);
small once the GC counter surface exists (it pairs with
`garbage_collection_info` above). The multi-scheduler `statistics` keys
(`run_queue_lengths` per scheduler, `scheduler_wall_time` per scheduler)
are **DEFER-to-multi-scheduler**: DREAM's single-element lists are
*truthful* for one run queue and grow naturally to one-per-scheduler when
the ADR-0014 pool lands. Not a fix-now divergence (backlog WS-10).

`microstate_accounting` was originally on the same DEFER-to-multi-scheduler
line, but the ADR-0014 R1-R6 + M2 work landed real scheduler threads, so it
is now **LANDED as a faithful subset** (see the surface table above). The
run-loop slot-state machine (`Scheduler::run_one`) is instrumented to
accumulate per-scheduler per-state nanoseconds -- `emulator` (the dispatch
span), `gc` (the GC sweep span), `aux` (the per-slot drains), `sleep` (the
idle park), and `other` (the run-loop remainder) -- gated on
`system_flag(microstate_accounting, true)` (zero-cost when disabled: one
`Relaxed` bool load per slot, no lock, no accumulation -- OTP's contract).
`statistics(microstate_accounting)` returns the OTP-shaped
`[#{type=>scheduler, id=>Id, counters=>#{State=>Ns,...}}]` list (or
`undefined` when disabled). OTP's two remaining default states `check_io`
and `port` are **omitted, not fabricated**: DREAM runs no dedicated pollset
or port-scheduler thread, so a counter for them would misrepresent a thread
that does not exist (BEAM-compat: flag loud, never fabricate). The stock
`msacc` library folds over whatever counter keys are present, so the subset
is consumed correctly. When DREAM grows those threads the states join the
set. Counters are nanoseconds, matching DREAM's advertised
`perf_counter_unit` (`1_000_000_000`), so `msacc:stats/2` normalizes them
correctly. Home: `dreamvm-bif-erlang::msacc` (the state model + enable/reset
+ result builder) and the `dreamvm-sched` run-loop slot-phase
instrumentation.

## 5. `sys:get_state/2`, `sys:get_status/1`

These are gen_server/gen_statem/gen_event-level: pure-Erlang
`sys.erl` sends a system message (`{system, From, get_state}`) the
behaviour's receive loop answers. They need **no new BIF** -- they need
the behaviour modules running correctly under interp (which they do)
and the reply *shape* to match. The release_handler path
(`release_handler_1:get_proc_state`) pattern-matches
`{status, _, {module, _}, [_, State, _, _, _]}` and gen_statem uses
`system_code_change/4` not `/3`.

**Decision: `sys:get_state/get_status/replace_state` are v0.6-IN as a
*shape-verification* task, not a BIF task.** The work is a differential
test that drives `sys:get_status/1` against a DREAM gen_server /
gen_statem / gen_event and asserts the reply matches OTP 29.0.1
entry-by-entry (the `erly-sys` oracle is the last unfinished erly
ADR-0008 oracle per erly's plan; DREAM consumes it). No interpreter
change expected; if one surfaces it is a behaviour-dispatch bug, not an
observability feature.

## 6. Can the tools attach? (`observer`, `etop`, `runtime_tools`)

The acid test for "drop-in observable" is: can a stock
`observer_cli` / `:recon` / `:dbg` attach to a running DREAM node and
work? Breakdown:

- **`:dbg`** -- pure Erlang on top of `erlang:trace/3` +
  `trace_pattern/3` + a tracer process (or IP-tracer port). **LANDED
  end-to-end with a tracer PROCESS (O5):** `dbg_tracer_probe.rs`'s full
  `dbg:tracer/0` -> `dbg:p(all,[call])` -> `dbg:tpl(M,F,A,[])` ->
  traced-call flow runs green against the OTP `dbg.beam`, and the
  delivered trace sequence is pinned against OTP 29.0.1 by
  `dbg_trace_smoke_oracle.rs`. Match-spec eval is O1; the session-tracer
  routing + the public `erlang:trace*` forwarders are O5. The remaining
  piece is the **IP-tracer port** (the `dbg:trace_port(ip, ...)` backend
  that streams trace events over a socket to a REMOTE `:dbg` client) --
  **O9 fully LANDED**: the `dreamvm-port::ip_tracer` driver serializes the
  trace term via `dreamvm-etf` `term_to_binary` and frames it with OTP's
  IP-tracer wire format (the 5-byte `[Op][BE32 Size]` header + external-term
  payload, the `OP_DROP` coalescing queue), round-trip-decoded by a
  `dbg:trace_client(ip,...)`-mirroring reader; the `PortTable` routes a
  port-tracer's events to it and `{tracer, Port}` is accepted at the BIF.
  No message-shape work owed (same tuples O5 already delivers). The live
  scheduler-side wiring is now in place: `open_port({spawn, "trace_ip_drv P Q
  F"}, ...)` -- the form `dbg:trace_port(ip, {PortNo, QueueSize})` opens --
  is recognised and creates a listener-backed `IpTracerPort`
  (`register_ip_tracer`); the trace-emit sites route to the port tracer (via
  `port_tracer_for` -> a thread-local queued for the slot boundary) instead of
  a process mailbox when the tracee has a `{tracer, Port}` association; and the
  scheduler drains that queue into `route_trace_to_ip_tracer` + calls
  `flush_ip_tracers` every slot (lazy-accepting the remote client). The full
  path is pinned end-to-end by `ip_tracer_live_oracle.rs`: a real
  `TRACE_SEND` worker's event reaches a loopback client decoding the OTP wire
  frames.

- **`observer_cli`** (community curses TUI) + **`:recon`** -- pure
  Erlang driving the introspection BIFs (`process_info`, `statistics`,
  `system_info`, `ets:info`) plus `erlang:trace/3` for `recon_trace`.
  The `observer_cli_bif_surface.rs` probe confirms the polled BIFs
  return correct shapes today. `recon_trace`'s tracing half (the
  `erlang:trace(Pid, true, [call, {tracer, Receiver}])` + match-spec
  surface) is wired + oracle-pinned as of O5 -- the same delivery path
  `dbg_trace_smoke_oracle.rs` exercises -- so `recon_probe.rs` /
  `redbug` stay `#[ignore]`d only on the rebar3 + network package fetch,
  not a VM gap. v0.6-IN; the introspection-poll half is gated on the
  `process_info` completeness (section 4). The package-
  availability constraint (needs a hex.pm fetch) is a test-harness
  concern, not a VM gap.

- **`observer`** (the wx GUI) -- **not currently supported**: DREAM does not
  implement wxErlang bindings. The *node-side* surface it would query (the same
  introspection BIFs + `etop`'s `runtime_tools` collector) is the
  same surface `observer_cli` needs, so nothing GUI-specific is owed.
  `etop` (text-mode top) is pure Erlang over `process_info` +
  `statistics` -- IN via the same BIFs.

- **`runtime_tools`** application (`:dbg`, `:dyntrace`, `:system_information`,
  the `ttb` trace backend, `:scheduler` sampling) -- the trace backends
  ride `erlang:trace/3`; the profiling collectors (`:fprof`/`:eprof`/
  `:msacc`/`:cprof`) are **ERLY-OWNED** (`erly-fprof`/`-eprof`/`-msacc`/
  `-cprof` exist) wrapped by a new `dreamvm-bif-runtime-tools` crate.

### The `dreamvm-trace` crate question

The backlog proposes a `dreamvm-trace` crate (layer 6/7) owning trace
flag types, emit helpers, the IP-tracer port resource, per-MFA match-
spec storage, and the `call_time`/`call_count` accumulators.

**Decision: extract `dreamvm-trace` when the match-spec evaluation +
IP-tracer port land (roadmap O2/O5), not before. LANDED (O8).** Today the
extraction is done: the *container-independent* primitives (flag types,
per-MFA match-spec storage + session registries, timestamp/message builders,
`CallTraceDecision`, `SystemMonitorSnapshot`) live in a `dreamvm-trace` crate
at **layer 5**; the `VmRegistries`-coupled glue (the `emit_*` family, the
fast-path counters, the `system_monitor` reader) and the BIF surface stay in
`dreamvm-bif-erlang` (L6) and depend on it. The IP-tracer port resource is a
later port-substrate chunk; when it lands it joins `dreamvm-trace` if it needs
only the shared types, or `dreamvm-port` if it needs the port substrate -- the
crate now exists to receive it. See O8 in section 9 + `docs/crates/
dreamvm-trace.md` for the final layout and the DAG justification.

## 7. Differential-oracle strategy (ADR 0008) for trace output

Trace messages have an exact term shape; that shape is BEAM-compat
surface (a `.beam` tracer matches on it). The oracle pins it.

**The oracle: a curated set of `.erl` trace scenarios run against the
`mise.toml`-pinned OTP 29.0.1, capturing the exact sequence of trace
messages a tracer process receives, committed as the expected
fixture.** Each scenario is a small module + a trace setup (flags +
pattern) + a deterministic workload; the generator
(`xtask gen-trace-oracle`, modelled on the existing ETS/exception
oracle generators) spawns a tracer in real `erl`, runs the workload,
and records every `{trace, ...}` / `{trace_ts, ...}` / `{monitor, ...}`
/ `{seq_trace, ...}` message in order. DREAM runs the same scenario and
asserts message-for-message equality.

The hard part is **determinism**: trace ordering and timestamps must be
normalised. The strategy:

- **Strip absolute timestamps**; assert only the *presence and
  monotonic ordering* of the timestamp element when a timestamp flag is
  set, plus the tuple *arity* (4 vs 5 -- the `trace` vs `trace_ts`
  shape distinction is the load-bearing part, not the clock value).
- **Pin pids/refs structurally** (assert "a pid in position N", not the
  exact pid number) -- the same pid-normalisation the existing dist /
  ETF oracles already do.
- **Choose workloads with a single deterministic trace order** (one
  tracee, sequential sends, no scheduler races) so the message sequence
  is reproducible. Scheduler `in`/`out` (`running`) events and
  multi-process races are asserted as *sets with ordering constraints*,
  not exact sequences.
- **System-monitor scenarios** (`long_gc`/`large_heap`) assert the
  `{monitor, Pid, Tag, Info}` shape and that the Info proplist carries
  the OTP keys (`heap_size`, `old_heap_size`, ... for `large_heap`;
  `timeout`, `count` for `long_gc`), not exact byte counts (which are
  allocator-dependent and legitimately differ).

This mirrors the discipline in `beam-compatibility.md` ("Property
tests check invariants over large input spaces; oracle tests pin
specific known truths") and the existing trace_hooks / system_monitor
tests, promoted from hand-asserted expectations to a generated,
regenerate-audited oracle. **LANDED (O7):** the committed oracle lives at
`crates/dreamvm-sched/tests/oracles/trace_oracle.toml` (where the trace
fixtures + replay harness already live); `cargo xtask gen-trace-oracle`
captures + verifies it against OTP and the DREAM-side differential
(`crates/dreamvm-sched/tests/trace_oracle.rs`) replays the same scenarios,
both under the standard ADR-0008 regeneration-is-audited rule. When the
`dreamvm-trace` crate lands (O8) the oracle can migrate there; the
sched/tests home is correct until then (no `dreamvm-trace` crate yet, and
the replay harness needs `dreamvm-sched`).

## 8. The v0.6 IN/OUT boundary (the headline calls)

### v0.6-IN (must close for production-grade)

1. **Trace match-spec evaluation** (`trace_pattern/3,4` with guards +
   actions). Reuse the ETS match-spec evaluator; add the trace actions
   (`return_trace`, `exception_trace`, `message`, `caller`, `silent`,
   `enable_trace`/`disable_trace`, `process_dump`). *Largest gap;
   unblocks correct `:dbg`/`:recon` call tracing.* **LANDED (O1):
   guards + `{message}` + `{return_trace}` + `{exception_trace}` (both the
   normal-return `return_from` half AND the on-raise `exception_from` half)
   + `{silent}` via the shared TRACE-dialect ETS engine. `{caller}` +
   `{process_dump}` LANDED (O4e) as self-reads at the trace dispatch site
   (the interpreter resolves the caller MFA + backtrace binary in-context
   and threads them through `MatchEnv` -- no layer-7 snapshot signal
   needed). The `exception_from`-on-raise half (O1f): `raise_exception`
   stages an `exception_from` event for each `{exception_trace}`-armed
   frame it unwinds past (the caught-truncate span and the uncaught
   error/throw span above the nearest `apply_fun` barrier), drained by the
   dispatcher through `emit_exception_from_event`; `dbg:tpl(M,F,x)` (the
   `x`/`[{'_',[],[{exception_trace}]}]` shorthand) now byte-matches OTP
   29.0.1 on both caught and uncaught raises. `enable_trace`/`disable_trace`
   LANDED (O1g): the 2-arg self form (`{enable_trace, Flag}` /
   `{disable_trace, Flag}`) sets/clears the flag on the calling process and the
   3-arg form (`{enable_trace, P, Flag}`) on a pid target `P`, both via the
   shared TRACE-dialect engine + the trace dispatch site's flag application.
   An uncaught `exit/1` and a fully-uncaught armed frame BELOW an `apply_fun`
   barrier remain documented narrow gaps (see O1f in section 9); the 3-arg
   form's registered-name/port target resolution is a documented residual
   (see O1g in section 9).**
2. **Trace timestamp flags** (`timestamp`/`monotonic_timestamp`/
   `strict_monotonic_timestamp` -> the `{trace_ts, ...}` 5-tuple shape).
   **LANDED (O2).**
3. **Scheduler trace events** (`running`/`exiting` -> `in`/`out`
   events at slot schedule boundaries). **LANDED (O2).**
4. **`procs` event completeness** (`link`/`unlink`/`getting_linked`/
   `getting_unlinked`/`register`/`unregister` beyond the landed
   spawn/exit). **LANDED (O2).** The `set_on_*` inheritance flags
   (`set_on_spawn` / `set_on_first_spawn` / `set_on_link` /
   `set_on_first_link`) are now also **LANDED** -- the spawn-path and
   link-path flag-propagation chunk (no new event shapes; the child /
   target inherits the parent / linker's `TRACEE_FLAGS` subset + tracer,
   the `*_first_*` variants self-clearing on both sides after the first
   spawn / link). Driven by the SOS/SOL inheritance differential oracle.
5. **`system_monitor/2` full surface**: `long_message_queue` (LANDED,
   O3); `busy_port`/`busy_dist_port` (option + message shape LANDED, O3;
   trigger waits on a port busy-queue mechanism); `large_heap` (still
   blocked on the GC-yield fix).
6. **`seq_trace` cross-node token propagation** (the token 5-tuple rides
   the `_TT` dist opcodes; encode + decode + re-establish). **LANDED
   (O6).** The `seq_trace` *event* emission (system seq tracer +
   `{seq_trace, ...}` messages, local + cross-node) **LANDED** as the
   chunk sequenced after O6 -- see section 3.
7. **Cross-process `process_info` completeness** (`backtrace`,
   `stack_size`, `dictionary`, `catchlevel`, `label`,
   `garbage_collection_info`, live `sequential_trace_token` 5-tuple) --
   via the shared layer-7 snapshot mechanism.
8. **`statistics(garbage_collection|io)` real counters.**
9. **IP-tracer port** (`dbg:trace_port(ip, ...)` backend) so a remote
   `:dbg` client can attach. *The tracer-PROCESS half of `:dbg` / `recon`
   LANDED (O5). **O9 fully LANDED.** The port-substrate backend's core: the
   `dreamvm-port::ip_tracer` driver (OTP-exact 5-byte wire framing
   `[Op][BE32 Size][external-term]`, `OP_BINARY`/`OP_DROP` tags, bounded
   drop-coalescing queue per `trace_ip_drv.c`'s `enque_message`, non-blocking
   socket writer), the `PortTable` routing (`register_ip_tracer` /
   `route_trace_to_ip_tracer` / `flush_ip_tracers` -- the port-tracer analogue
   of `deliver_external`), and the BIF-surface acceptance of `{tracer, Port}`
   (parsed into the `VmRegistries::port_tracers` side map; `record_port_tracer`
   / `port_tracer_for`). The live scheduler-side wiring then closed the loop:
   (1) `open_port({spawn, "trace_ip_drv P Q F"}, ...)` -- the exact form
   `dbg:trace_port(ip, {PortNo, QueueSize})` opens (`dbg.erl:1322`) -- is
   recognised in `open_port` and binds a listener-backed `IpTracerPort` instead
   of forking a shell; (2) the `emit_*` deliver sites route through
   `route_trace_event`, which queues `(port_id, term)` in a thread-local for the
   port tracer (resolved via `port_tracer_for`) or falls back to
   `deliver_external` for a process tracer; (3) the scheduler drains that queue
   into `route_trace_to_ip_tracer` and calls `flush_ip_tracers` at the slot
   boundary, lazy-accepting the remote `dbg:trace_client(ip, ...)`. The
   thread-local seam keeps `dreamvm-bif-erlang` (L6) free of a `dreamvm-port`
   dependency while the scheduler (L8, which owns both `VmRegistries` and the
   `PortTable`) bridges. `ip_tracer_live_oracle.rs` pins the whole path: a real
   `TRACE_SEND` worker's `{trace, From, send, Msg, To}` event is framed +
   streamed to a loopback client decoding the OTP wire format
   (`dbg.erl`'s `read_term/2`). No message-shape work owed (the trace tuples are
   O5's).*
10. **`sys:get_state/get_status` shape verification** (oracle, no BIF
    change expected).
11. **The trace differential oracle** (section 7). **LANDED (O7):**
    `xtask gen-trace-oracle` + `check-trace-oracle` + the committed
    `trace_oracle.toml` + the consolidated `trace_oracle.rs` differential.

### v0.6-CONTINGENT (lands if a consumer / perf bar triggers)

- **`call_time` per-MFA accumulator** (`:eprof`/`:tprof` time mode) --
  promote when `dreamvm-bif-runtime-tools` wraps `erly-eprof` and a
  consumer drives time mode.
- **`running_procs`/`running_ports`** scheduler events -- DREAM's port
  surface is minimal; promote if a port-scheduler-aware tool needs them.
- **Per-scheduler `statistics` keys** (`run_queue_lengths` /
  `scheduler_wall_time` per scheduler) -- DEFER-to-multi-scheduler (ADR
  0014); single-element lists are truthful at N=1.
  `statistics(microstate_accounting)` is **no longer here -- it LANDED**
  (faithful subset) once R1-R6 + M2 made real scheduler threads available;
  see the surface table + section 4.
- **`:fprof`/`:eprof`/`:msacc`/`:cprof`/`:cover`** -- ERLY-OWNED
  collectors wrapped by `dreamvm-bif-runtime-tools`; land per consumer.

### Outside the v0.6 observability milestone

- **`observer` wx GUI** -- wxErlang bindings are not implemented. The
  node-side introspection surface it would query is IN
  (covered by `observer_cli` / `etop`); only the GUI front-end is out.
  A later product need may promote the bindings; their absence is not an
  architectural frontend constraint.
- **`cpu_timestamp` trace flag** -- relies on per-CPU TSC; rarely
  consumed; loud `notsup`.
- **`:dyntrace` / DTrace / SystemTap probes** -- OTP's USDT static
  probes are a build-time C-VM feature; DREAM has no equivalent and no
  BEAM tool *requires* them (they are an opt-in alternative to
  `erlang:trace`). Loud `notsup` on the `:dyntrace` BIFs.
- **DREAM-specific OpenTelemetry / structured-tracing surface** --
  v0.6-OUT per the roadmap. Telemetry handlers (`:telemetry`) fire
  correctly per the BEAM contract; *new DREAM-shaped* observability
  APIs are out.
- **`erl_crash.dump` emission** -- the OTP-text crash dump is sequenced
  separately (`erly-crashdump` reader exists; DREAM emits CBOR today).
  It is observability-adjacent but a distinct backlog cluster (crash
  diagnostics, not live tracing); not folded into this design.
- **Lock-counter profiling (`:lcnt`, `erlang:system_info(lock_counters)`)**
  -- DREAM's lock topology is not OTP's (per-scheduler lock-free state
  per ADR 0014); a faithful `:lcnt` surface would be measuring locks
  DREAM does not have. Loud `notsup`; revisit only if a DREAM-native
  contention profiler is ever scoped (DREAM-extension, post-1.0).

## 9. Chunked roadmap (O1-O8)

Sequenced so each chunk is a cohesive commit (or small series) with a
real-`.beam`-fixture gate. Dependencies noted.

- **O1 -- Trace match-spec evaluation. LANDED.** The `dreamvm-ets`
  match-spec engine grew a TRACE dialect (`compile_trace_match_spec` +
  `MatchSpec::run_trace` -> `TraceMatchResult`), shared with ETS exactly as
  OTP shares `db_prog_match` (one compiler/evaluator; the trace body forms
  gate on a thread-local dialect flag, mirroring `DCOMP_TRACE`). The engine
  gained the two pieces a trace head needs that ETS heads never exercised:
  list (cons) match-head patterns (`['$1', '$2']` matched against the
  argument list) and an empty-body `[]` form (the `dbg:tp(M,F,A,[])`
  default, pam_result = `true`). The interpreter -- the only layer that can
  see both `dreamvm-ets` (L7) and the L6 trace registry -- compiles + runs
  the stored spec against the call's argument list at the call site and
  threads the verdict into `emit_call_event_ms`, which gates the
  `{trace, Pid, call, {M,F,Args}}` message and appends a `{message, X}`
  result as a 5th tuple element (matching the default tracer NIF). Actions
  implemented: `{message, X}` (append; `{message, false}` suppresses),
  `{return_trace}` (emit `{trace, Pid, return_from, {M,F,Arity}, RetVal}` on
  the call's `Return`, armed on the pushed `ReturnFrame` for BOTH the local
  `call` and the `call_ext` paths), `{exception_trace}` (superset of
  `return_trace` on a normal return), and `{silent, Bool}` (toggles
  `F_TRACE_SILENT`, which mutes call/return messages). The differential
  oracle (`dreamvm-sched/tests/trace_matchspec_oracle.rs`) drives a real
  traced run of the committed `trace_matchspec.beam` fixture and asserts the
  exact message sequence OTP 29.0.1 produces for the guard-gate /
  return_trace / message / message-false scenarios (pids pinned
  structurally), plus the O4e `{caller}` / `{process_dump}` scenarios.
  *Follow-on O1f -- `exception_from`-on-raise. LANDED.* The on-raise half of
  `{exception_trace}` hooks the catch-search unwind path: `raise_exception`
  (`dreamvm-interp/src/lib.rs`) stages a `PendingExceptionFrom` for every
  `{exception_trace}`-armed `ReturnTraceMark` (the `exception` bit O1 already
  set on the frame) in the span the exception unwinds past -- the
  `[target_depth..]` truncate range on the CAUGHT path (correct even across an
  `apply_fun` barrier, since the truncate handles the whole abandoned range in
  one shot), and the span above the nearest `APPLY_FUN_RETURN_SENTINEL` on the
  UNCAUGHT error/throw path (run-once via the existing `captured_stack.is_none`
  guard). `raise_exception` has no process-table handle, so it stages onto
  `ProcessImpl::pending_exception_from`; the two dispatcher call sites drain it
  through `emit_exception_from_event` (the `{trace, Pid, exception_from,
  {M,F,Arity}, {Class,Value}}` 5-tuple, OTP `erts_trace_exception`
  `erl_trace.c:1131`), honoring `F_TRACE_SILENT` like `return_from`. Gate: the
  `oracle_exception_trace_emits_exception_from_{caught,uncaught}` scenarios in
  `trace_matchspec_oracle.rs` (committed `boom/1` + `run_boom_{caught,uncaught}`
  fixtures), pinned against OTP 29.0.1; end-to-end, a `dreamvm escript` running
  the real `dbg:tpl(M,F,x)` shorthand byte-matches OTP on both caught and
  uncaught raises. KNOWN narrow gaps (documented, not silent): an uncaught
  `exit/1` (which never captures a stack, so the run-once guard does not arm)
  and a fully-uncaught armed frame sitting BELOW an `apply_fun` barrier from the
  raise site are not covered; the caught path covers all classes including exit.
  The `{caller}` and `{process_dump}` actions LANDED
  (O4e) -- they are self-reads at the trace dispatch site (the interpreter
  resolves the caller MFA + the backtrace binary, reusing O4b's builder, and
  threads them through `MatchEnv`), so they did NOT need the O4 layer-7 snapshot
  signal after all. `{process_dump}` unblocks O5's `:dbg` smoke.*
- **O1g -- `enable_trace` / `disable_trace` match-spec actions. LANDED.**
  `{enable_trace, Flag}` / `{disable_trace, Flag}` set/clear the trace flag
  `Flag` (any `erlang:trace/3` flag: `call`, `send`, `'receive'`, `procs`,
  `return_to`, `arity`, `silent`, the timestamp flags, ...) on the calling
  process; `{enable_trace, P, Flag}` / `{disable_trace, P, Flag}` on a target
  process `P`. The TRACE-dialect engine (`dreamvm-ets`) records each action's
  evaluated operand terms in `TraceActions::flag_ops` without flag-table
  knowledge; the interpreter resolves the flag atom to a `trace_flags` bit via
  the canonical `dreamvm-trace::flags` table and applies the set/clear to the
  target PCB at the trace dispatch site (which owns the process table). An
  unresolvable flag atom is a no-op with a normal `call` event (mirroring OTP's
  `matchEnableTrace` FAIL_TERM path, `erl_db_util.c:2831`; probed live).
  Verified against OTP 29.0.1 in `trace_matchspec_oracle.rs`:
  `oracle_enable_trace_return_to_arms_return_to` (enabling `return_to` from
  within a traced call arms `return_to` on all three classify/1 returns,
  including the triggering call), `oracle_disable_trace_call_stops_after_first`
  (disabling `call` lets the triggering call emit, then silences the rest), and
  `oracle_enable_trace_cross_process_sets_target_flags` (the 3-arg pid form sets
  exactly `TRACE_CALLS` on a second process's PCB).
  - **Ordering note (shared with `{silent,_}`):** OTP re-reads the process
    flags AFTER the PAM run (`erl_trace.c:1280`), so a flag that reshapes or
    suppresses the CURRENT (triggering) call event -- `arity`, `silent`, the
    timestamp flags -- takes effect on that event too. DREAM applies the flag
    side-effects AFTER building the current event (the same post-PAM ordering
    the pre-existing `{silent,_}` action uses), so those reshape-self flags take
    effect from the NEXT event onward; flags whose effect is on FUTURE events
    (`send`/`'receive'`/`procs`/`return_to`/`call`-disable) are byte-exact. This
    is a single, separately-trackable post-PAM-current-event re-read item that
    spans `silent` + `enable_trace` + `disable_trace`, best fixed once at the
    shared emit path rather than piecemeal.
  - **Residual:** the 3-arg `{enable_trace, P, Flag}` target `P` is resolved
    only when it is a pid term; a registered-name atom or port spec is not
    resolved at the trace dispatch site (no name-registry reach there) and is
    left unapplied. OTP itself sets the flag but does NOT retroactively fire the
    target's already-installed breakpoints (probed: `trace_info(B, flags)`
    flips, but B's in-flight calls are not traced), so the pid form's observable
    -- the target's flag state -- is the faithful part DREAM ships.
- **O2 -- Trace event completeness. LANDED.** Three trace-surface gaps
  closed on top of O1's match-spec evaluation:
  - **Timestamp flags** -- `timestamp` / `monotonic_timestamp` /
    `strict_monotonic_timestamp` ride in the low 3 bits of `trace_flags`
    (OTP's `ERTS_TRACE_TS_TYPE_*` layout, `erl_trace.h:32-43`). Every
    emit helper routes its final tuple through one chokepoint
    (`finish_trace_message`) that appends the timestamp and flips the
    head atom `trace` -> `trace_ts`, mirroring the default tracer NIF
    (`erl_tracer_nif.c:214-235`). The three forms: NOW -> `{MS,S,US}`
    3-tuple; monotonic -> bare integer; strict-monotonic -> `{Time,
    Unique}` 2-tuple (`erl_trace.c:200-237`). `cpu_timestamp` stays OUT
    (ADR 0016) -- decoded to no TS bit (loud-`notsup`), not silently
    substituted.
  - **Scheduler events** -- the `running` flag emits `{trace, Pid,
    in|out, MFA}` at the slot schedule-in / schedule-out boundaries
    (`erl_trace.c:703`); the `exiting` flag (`F_TRACE_SCHED_EXIT`) emits
    the `in_exiting`/`out_exiting` variants. MFA is the function at the
    resume IP, or the small integer `0` when unknown (OTP's
    `make_small(0)` fallback). The two emit sites are a MINIMAL hook at
    the `run_one` schedule boundaries, flagged `R3 RECONCILE` for the
    multi-scheduler run-loop restructure.
  - **`procs` completeness** -- `register` / `unregister` (Data = name
    atom, `register.c:238/518`) on the named process, `link` / `unlink`
    (Data = other pid) on the linking process, and `getting_linked` /
    `getting_unlinked` (Data = linker pid, `erl_proc_sig_queue.c:8566-
    8581`) on the link target, beyond the landed spawn/exit pair.

  Gate: `dreamvm-sched/tests/trace_o2_oracle.rs` drives the committed
  `trace_o2_events.beam` fixture and asserts the procs sequence + the
  three timestamp forms (by tuple ARITY 4-vs-5 + monotonic ordering, per
  section 7 -- never clock values) + the scheduler in/out shape, all
  probed against OTP 29.0.1. *Follow-on: `set_on_*` flag inheritance at
  spawn/link time (a distinct flag-propagation mechanism, not an event
  shape) is now **LANDED** -- the child / target inherits the parent /
  linker's `TRACEE_FLAGS` subset + tracer at spawn / link, and the
  `*_first_*` variants self-clear `SOS1|SOS` / `SOL1|SOL` on both sides
  after the first spawn / link. Gate:
  `dreamvm-sched/tests/trace_sos_oracle.rs` drives the committed
  `trace_sos_events.beam` / `trace_sol_events.beam` fixtures, probed
  against OTP 29.0.1. The `{silent}` match-spec action's interaction with
  these events: the `silent` PCB flag + toggle already landed in O1.*
- **O3 -- `system_monitor/2` completion. LANDED (the unblocked trio).**
  - **`long_message_queue` (OTP 29) -- LANDED, fixture-tested.** An
    edge-triggered mailbox-length watermark. The `{long_message_queue,
    {Off, On}}` pair parses into the `SystemMonitorSnapshot`
    (`dreamvm-bif-erlang/src/trace.rs`), validated at the BIF entry
    (`Off < On`, `On > 0`, else badarg -- `erl_bif_trace.c:3690-3692`).
    Each process carries armed HIGH/LOW edge flags (`ProcessFlags::
    msgq_mon_high`/`msgq_mon_low`, mirroring OTP's `FS_MON_MSGQ_LEN_HIGH/
    LOW` at `erl_process.h:1662-1663`). A post-slot scheduler hook
    (`check_long_msgq` in `run_loop/helpers.rs`, sibling to the
    long_schedule hook) checks the just-run process: armed-HIGH +
    `mq_len >= On` fires `{monitor, Pid, long_message_queue, true}` and
    flips to armed-LOW; armed-LOW + `mq_len <= Off` fires `false` and
    flips back. The post-slot model is sound because every mailbox-length
    change for a process happens while it runs (own receives) or wakes it
    (external send -> Waiting->Runnable + wakeup), so the next reduction
    slot catches the crossing -- the same edge OTP catches at the
    per-enqueue/dequeue site (`erts_chk_sys_mon_long_msgq_on/_off`,
    `erl_proc_sig_queue.h:1979-1993`). Gate: real `.beam` fixture
    `system_monitor_long_message_queue` floods + drains a victim and
    asserts the OTP-29.0.1-probed `[true, false]` edge pair.
  - **`busy_port` / `busy_dist_port` -- option + shape LANDED; no live
    trigger.** Parsed + round-tripped through `system_monitor/2`; the
    OTP-probed `{monitor, SusPid, busy_port|busy_dist_port, Port}` shape
    is built by `build_busy_port_monitor_msg` and pinned by a
    constructed-input test. DREAM has no port output-queue back-pressure
    (no busy-queue watermark, no send-suspension), so there is no live
    trigger site; a real `.beam` fixture is impractical until that
    mechanism exists. Documented as a principled no-trigger gap, not a
    deferred TODO: the message-shape work is done, and the future
    port-back-pressure chunk only wires the call site.
  - **`large_heap` -- LANDED.** The `garbage_collect/0` deferred-GC bug is
    fixed: self-GC BIFs arm an immediate slot-yield (`pending_self_gc`
    one-shot) so the slot-boundary GC collects with the caller's live
    frame as roots. `system_monitor_large_heap_fires` is un-`#[ignore]`'d
    and green.
  *The busy-port *trigger* pairs with ADR-0014 dist work + a future port
  busy-queue.*
- **O4 -- Layer-7 introspection snapshot.** The per-process snapshot
  mechanism that reaches `ProcessImpl` stack / dictionary / catch-depth
  / GC counters from layer 6 for a non-self pid. Closes
  `process_info(backtrace|stack_size|dictionary|catchlevel|label|
  garbage_collection_info|sequential_trace_token)` AND the shared
  `soft_purge`/`check_process_code` live-frame item. Gate: cross-process
  `process_info` differential + a running-old-code purge test.
  *Architectural (XL); the highest-leverage substrate chunk.*
- **O5 -- `:dbg` / `recon` end-to-end smoke. LANDED (process-tracer
  half).** The validation chunk that proves O1 (match-spec eval) + O2
  (event shapes) + O4e (`caller`/`process_dump` actions) COMPOSE into a
  working `:dbg` / `recon` surface driven through the real public BIFs
  from BEAM bytecode. Two pieces landed:
  - **The public API forwarders** `erlang:trace_pattern/2,3` and
    `erlang:trace/3` -- thin wrappers over the `erts_internal:*`
    substrate (mirroring OTP's `erlang.erl:6679/10292/10340` forwarders),
    so any `.beam` (or `:dbg` / `:recon` / `:redbug`) drives the
    documented surface without the OTP `erlang.beam` forwarder loaded.
    `erlang:trace/3` is `wants_process = true` (writes the tracee PCB),
    wired into `PROCESS_BIF_REGISTRY`.
  - **The session-tracer fix** (the gap the full `dbg_tracer_probe`
    surfaced): `erts_internal:trace_session_create/3` dropped its
    `Tracer` argument, so a `trace:process(Session, Pid, true, [call])`
    call with no `{tracer,_}` in the flag list routed events to the API
    caller (the `:dbg` server) instead of the session's dedicated tracer
    process -- `:dbg` then reported "** dbg got garbage" for every
    well-formed trace message. The session tracer is now stored at create
    time (`TraceRegistry::session_tracer`) and resolved in
    `apply_trace_spec` when the flag list omits one. The default session
    (legacy `erlang:trace/3`) keeps the caller-as-tracer fallback,
    matching OTP.

  Gate: `dreamvm-sched/tests/dbg_trace_smoke_oracle.rs` runs the committed
  `dbg_trace_smoke.beam` fixture (whose `run/0` spawns a tracer, installs
  a `[{'_',[],[{return_trace},{message,traced}]}]` pattern via
  `erlang:trace_pattern/3`, enables `call` tracing with `{tracer, T}` via
  `erlang:trace/3`, runs the workload, and collects the tracer's mailbox)
  and asserts the 6-message call+return_from sequence message-for-message
  against OTP 29.0.1. The full `dbg_tracer_probe::dbg_tracer_tpl_and_traced_call`
  (the OTP `dbg.beam` front-end: `tracer/0` -> `p/2` -> `tpl/4` ->
  traced `lists:sort`) is un-`#[ignore]`'d and green. `recon_trace` /
  `redbug` ride the identical `{tracer, Pid}` delivery path the oracle
  pins, so their VM-side blocker is gone (`recon_probe` stays `#[ignore]`d
  only on the rebar3 + network package fetch, not a VM gap).

  *Depends on: O1 (match specs), O4e (`{process_dump}` -- LANDED).*
  *Follow-on (O9, core LANDED): the **IP-tracer port**
  (`dbg:trace_port(ip,...)` -- a port serializing OTP binary trace format)
  so a REMOTE `:dbg` client can attach over a socket. The driver + wire
  framing + `PortTable` routing + `{tracer, Port}` BIF acceptance landed
  (no message-shape work owed -- the trace tuples are the same ones this
  chunk delivers to a local tracer process); the live emit-routing +
  socket-accept wiring is the remaining scheduler-side integration. Tracked
  as IN item 9; detail in O9 below.*
- **O6 -- `seq_trace` cross-node token propagation. LANDED.** The
  sender's active `seq_trace` token rides the dist wire on the `_TT`
  control-message opcodes (`DOP_SEND_TT` op 12, `DOP_REG_SEND_TT` op 16,
  `DOP_SEND_SENDER_TT` op 23, and the `DOP_EXIT_TT` op 13 exit variant),
  carried as the trailing 5-tuple `{Flags, Label, Serial, Sender,
  LastCnt}` (the BEAM-faithful mechanism -- OTP's standalone
  `DOP_SEQ_TRACE_TOKEN` op 6 is unused in the modern protocol). The
  flag-bit layout matches OTP exactly: send `0x01`, receive `0x02`,
  print `0x04`, and the mutually-exclusive timestamp-type field in bits
  3-5 (`SEQ_TRACE_NOW_TS` `0x08`, `SEQ_TRACE_STRICT_MON_TS` `0x10`,
  `SEQ_TRACE_MON_TS` `0x20` -- `erl_process.h:1811-1823`,
  `erl_trace.h:32-34`). Encode: `deliver_send` extracts the sender's
  token, applies `SeqTraceToken::update_serial_for_send`
  (`serial_prev <- serial_curr`, `++serial_curr`), and forwards it via
  `PendingDistSend::trace_token` to `PeerConnection::send_term` /
  `send_reg`, which serialise it with `SeqTraceToken::to_token_tuple` and
  let the erly encoder pick the `_TT` opcode. Decode: the router threads
  the inbound token into `ProcessTable::deliver_external_with_token`,
  which calls `SeqTraceToken::try_from_dist_term` and installs it on the
  message envelope; on `remove_message` the receiver runs
  `apply_inbound_seq_trace_token` (OTP `msg_instrs.tab:179`). Gate
  (2-node, both directions): the `loopback_acceptor.rs` suite pins the
  inbound decode for all three carrier opcodes
  (`dop_send_sender_tt_token_installed_on_receiver`,
  `dop_reg_send_tt_token_installed_on_receiver`,
  `dop_exit_tt_token_installed_on_receiver`) and the outbound encode
  (`dream_emits_seq_trace_token_on_remote_send` -- DREAM builds the wire
  token from a live `SeqTraceToken` and a peer decodes it back to the
  same fields). *Follow-on LANDED: the `seq_trace` **event** surface --
  a system-seq-tracer registry (`seq_trace:set_system_tracer/1` via
  `erlang:system_flag/info(sequential_tracer)`, stored on
  `VmRegistries::system_seq_tracer`) plus the OTP-exact `{seq_trace,
  Label, {Type, {Lastcnt, Serial}, Sender, Receiver, Msg} [, Timestamp]}`
  event builder (`seq_trace_output_generic`, `erl_trace.c:968`), emitted
  from `op_send` / `bif_send` (SEND), `op_remove_message` reading the
  arrived token (RECEIVE), and `seq_trace_print/{1,2}` (PRINT). It is
  node-agnostic: local events land where the action happens, cross-node
  events fall out of this chunk's token plumbing (the decoded token
  carries the sender pid). `SeqTraceToken` gained a `sender` field so the
  `Sender` slot is faithful. Differential: the `seq_trace_send_recv`
  scenario in the O7 trace oracle (fixture `seq_trace_events`).*
- **O7 -- Trace differential oracle. LANDED.** The systematized ADR-0008
  trace differential. Two halves share one committed oracle
  (`crates/dreamvm-sched/tests/oracles/trace_oracle.toml`):
  - **`cargo xtask gen-trace-oracle`** (`crates/xtask/src/oracle/trace.rs`)
    runs a curated, extensible scenario set under the pinned OTP 29.0.1 via
    an embedded escript, captures the EXACT tracer-message sequence, and
    normalizes it to the canonical form (section 7): pids/refs ->
    `$pid`/`$ref`; the `{trace_ts, ...}` timestamp element -> a SHAPE
    placeholder (`$ts_now` for the `{MS,S,US}` 3-tuple, `$ts_mono` for the
    bare-integer monotonic, `$ts_strict` for the `{Time, Unique}` 2-tuple).
    Each event is rendered to a controlled canonical term string (atoms
    bare, ints decimal, `{..}`/`[..]`, no spaces). By default it VERIFIES
    the committed oracle against the live OTP (the same spot-check-vs-OTP
    policy the other `gen-*-oracle` commands follow); `--write` regenerates
    the oracle from a fresh capture (audited regeneration). Scenarios
    covered: `call_guard_gate`, `call_return_trace`, `call_message` (the O1
    match-spec surface), `procs` + `procs_timestamp` / `procs_monotonic_ts`
    / `procs_strict_monotonic_ts` (the O2 procs + timestamp surface), and
    `dbg_smoke` (the O5 end-to-end `:dbg` flow). All eight ride committed
    `.beam` fixtures with deterministic single-order workloads.
  - **`crates/dreamvm-sched/tests/trace_oracle.rs`** is the DREAM half: it
    replays the SAME scenarios through DREAM, renders DREAM's tracer mailbox
    into the byte-identical canonical form, and asserts equality
    scenario-by-scenario. This consolidates the per-chunk ad-hoc oracles
    (`trace_matchspec_oracle.rs`, `trace_o2_oracle.rs`,
    `dbg_trace_smoke_oracle.rs`) into one generated, regenerate-audited
    backbone -- those finer-grained tests REMAIN (they assert invariants a
    flat sequence equality does not: monotonic timestamp ordering,
    scheduler-event presence), with O7 adding the systematic spine + a
    coverage check (every captured scenario must have a committed block and
    vice versa).
  - **`cargo xtask check-trace-oracle`** is the OTP-free provenance step
    (mirrors `check-fixture-provenance`): the committed
    `[provenance].otp_version` matches the `mise.toml` pin, every scenario
    names an existing fixture `.beam`, no `events` block is empty. Wired
    into `just gate` + `cargo xtask preflight`.

  The scenario list is intentionally EXTENSIBLE (a data-driven escript
  `scenarios()` clause set + per-scenario `[[scenarios]]` blocks + a
  `replay` arm in the test): a new event shape -- e.g. the O6 `seq_trace`
  cross-node token, when its fixture lands -- is an additive clause, not a
  structural change.
- **O8 -- `dreamvm-trace` crate extraction + `dreamvm-bif-runtime-tools`.
  LANDED.** The shared, *container-independent* trace primitives are extracted
  into a new `dreamvm-trace` crate at **layer 5** (deps: `dreamvm-term` L4 +
  `erly-symbols` only, so it sits below every trace consumer without a cycle):
  - **`flags`** -- the `F_TRACE_*` / timestamp-type bitmask constants + the
    flag-name <-> bitmask helpers, moved out of `dreamvm-process/src/
    trace_flags.rs`. `dreamvm-process` stores the trace-flag word as a bare
    `u32` on the PCB and never consumed the constants, so the move left it with
    no new edge.
  - **`registry`** -- the per-MFA match-spec storage (`MatchSpecValue`,
    `MfaKey`, `TraceRegistry`) + the per-session map (`SessionMap`) + the
    opaque session handle (`TraceSessionHandle`) + `SESSION_DEFAULT`, moved out
    of `dreamvm-bif-erlang/src/trace.rs`. The `call_count` accumulators live on
    `TraceRegistry`.
  - **`message`** -- the timestamp builders (`timestamp_term` +
    `finish_trace_message`, the `{trace, ...}` -> `{trace_ts, ...}` chokepoint),
    the per-call match-spec verdict (`CallTraceDecision`), and the
    `SystemMonitorSnapshot` value type.

  The `VmRegistries`-coupled glue stays in `dreamvm-bif-erlang` (L6): the
  `emit_*_event` family (they walk the per-VM `SessionMap`),
  `maybe_increment_call_count`, the `get_system_monitor_snapshot()` reader, and
  the `erlang:trace*` BIF surface itself (ADR 0003 -- the BIF surface depends on
  `dreamvm-trace` for the types). `dreamvm-bif-erlang`, `dreamvm-interp`, and
  `dreamvm-sched` all depend downward on `dreamvm-trace`; `cargo xtask
  check-layers` is green. Behaviour is identical (a mechanical re-home): the
  O7 trace oracle + the per-chunk trace tests stay green by construction.

  The **O7 trace oracle did NOT migrate** -- it stays in
  `dreamvm-sched/tests/oracles/trace_oracle.toml` + `trace_oracle.rs` because
  the replay harness needs `dreamvm-sched` (L7) to drive a real scheduler;
  `dreamvm-trace` is L5 and cannot host a sched-driven replay. The design's
  "can migrate when `dreamvm-trace` lands" note assumed the oracle was pure
  data, but the replay is sched-bound, so the sched/tests home remains correct.

  **`dreamvm-bif-runtime-tools` -- skeleton.** Stood up at layer 6 with its
  scope doc + layer-map slot + the `dreamvm-trace` (L5) dependency edge. The
  ERLY-OWNED collectors (`erly-fprof`/`-eprof`/`-msacc`/`-cprof`/`-cover`) all
  exist in the erly workspace, but they are *format analyzers* (`probe` /
  `parse` / `iter_events` over OTP profiling artifacts), not live VM-hooked
  collectors. Wiring them needs the v0.6-CONTINGENT `call_time` accumulator + a
  `runtime_tools` MFA-dispatch consumer, neither of which exists yet -- so per
  the no-fabrication discipline the crate documents what it will wrap rather
  than inventing a BIF surface with no live pipeline behind it. See
  `docs/crates/dreamvm-trace.md` + `docs/crates/dreamvm-bif-runtime-tools.md`.
- **O9 -- IP-tracer port (`dbg:trace_port(ip, ...)`). Fully LANDED.** The
  port-substrate backend so a REMOTE `dbg:trace_client(ip, Host, PortNo)` can
  attach over a socket and decode DREAM's trace stream. The load-bearing
  differential -- the wire framing -- is fully implemented and round-trip
  tested, and the live scheduler-side wiring (open_port recognition + emit
  routing + post-slot flush) is now in place and pinned end-to-end.
  - **The driver (`dreamvm-port::ip_tracer`).** `IpTracerPort` owns a
    (non-blocking) `TcpStream` to the remote client + a bounded
    drop-coalescing queue. `feed(term)` serializes the trace term via
    `dreamvm-etf` `term_to_binary` (full `0x83`-prefixed external format) and
    enqueues an `OP_BINARY` frame, or coalesces a drop when the queue is full;
    `flush()` drains queued frames to the socket. OTP-exact wire framing
    (`lib/runtime_tools/c_src/trace_ip_drv.c`): each record is a 5-byte header
    `[Op][Size:32 big-endian]` -- `Op == OP_BINARY (0)` with a payload term, or
    `Op == OP_DROP (1)` with `Size` = the consecutive dropped count and no
    payload. Drop coalescing mirrors `enque_message` (`trace_ip_drv.c:689-713`):
    a trailing drop frame's BE32 count is incremented in place rather than
    appending a new record. The payload carries the version magic (the client's
    `binary_to_term/1` requires it). Pure framing helpers (`frame_binary`,
    `frame_drop`, `put_be32`) are unit-tested against the byte layout.
  - **Routing (`dreamvm-port::PortTable`).** IP-tracer ports live in the same
    table as OS ports (a separate backing map, shared ID generator):
    `register_ip_tracer` (issues the `ErlPort` the `{tracer, Port}` term names),
    `route_trace_to_ip_tracer(id, term)` (the port-tracer analogue of
    `ProcessTable::deliver_external` -- frame + queue), `flush_ip_tracers` (the
    post-slot socket drain, sibling to `drain_port_messages`; a hard socket
    error closes that tracer, OTP's `driver_failure`).
  - **BIF acceptance.** `erlang:trace(Pid, true, [{tracer, Port}])` no longer
    badargs on a port tracer (BEAM-compat of the option surface): `parse_flag_list`
    captures a `{tracer, Port}` into `port_tracer`, and `record_port_tracer`
    stores the `Pid -> Port` association in `VmRegistries::port_tracers` (the
    PCB `tracer: Option<Pid>` hot field stays a pid-only union member; the
    port-tracer case rides this side map, mirroring OTP's tagged `ErtsTracer`).
    `port_tracer_for(pid)` is the emit-path reader.
  - **The differential.** `round_trip_decodes_as_dbg_trace_client_would` writes
    framed trace terms over a real loopback socket and decodes them with a
    reader mirroring `dbg.erl`'s `read_term/2` (`dbg.erl:2667-2693`), asserting
    the binary frames `binary_to_term` back to the identical terms;
    `round_trip_drop_frame_decodes_to_drop_count` asserts the coalesced
    `{drop, N}` count. This is the BEAM-faithful wire contract a real OTP
    `dbg:trace_client(ip, ...)` decodes.
  - **Live wiring (LANDED).** Three pieces close the loop:
    (1) **`open_port` recognition.** `open_port` recognises the `{spawn,
    "trace_ip_drv P Q F"}` command form (the exact string
    `dbg:trace_port(ip, {PortNo, QueueSize})` builds, `dbg.erl:1339`) and binds
    a listener-backed `IpTracerPort` via `register_ip_tracer` instead of forking
    a shell; the port `0` case is ephemeral (`ip_tracer_local_port` reports the
    OS-assigned port, OTP's `$p` control). The lazy accept lives in
    `IpTracerPort::flush` (mirroring `trace_ip_drv.c`'s listen-socket readiness),
    and frames buffer while no client is connected (OTP's `FILL_ALWAYS`).
    (2) **Emit routing.** Each `emit_*` site routes through `route_trace_event`,
    which -- when `port_tracer_for(tracee)` is `Some` -- queues `(port_id, term)`
    in a thread-local instead of `deliver_external`'ing to a process mailbox.
    (3) **Post-slot flush.** The scheduler drains that thread-local
    (`drain_pending_ip_traces`) into `route_trace_to_ip_tracer` and calls
    `flush_ip_tracers` at the slot boundary, alongside the other I/O drains. The
    thread-local seam keeps `dreamvm-bif-erlang` (L6) free of a `dreamvm-port`
    dependency; the scheduler (L8) owns both registries and bridges them.
    `ip_tracer_live_oracle.rs` pins the full path: a real `TRACE_SEND` worker's
    event reaches a loopback client decoding the OTP wire frames. The PCB
    `tracer` field retains its `Option<Pid>` type; the port-tracer case rides
    the `port_tracers` side map (OTP's tagged `ErtsTracer` split). See
    `docs/crates/dreamvm-port.md`.

`sys:get_state/get_status` shape verification (IN item 10) is a small
test chunk that can land anytime (no dependency); fold it into O7's
oracle work or land standalone against the `erly-sys` oracle.

## 10. References

- `docs/decisions/0016-beam-observability-surface.md` -- the core
  commitment (this doc is the detail).
- `docs/stewardship/beam-compatibility.md` -- observability is additive
  instrumentation, but trace *message shapes* are BEAM-compat surface.
- `docs/stewardship/scope-and-completeness.md` -- the IN/CONTINGENT/OUT
  classification discipline.
- `docs/decisions/0008-differential-testing.md` -- the oracle rule the
  trace oracle (section 7) follows.
- `docs/decisions/0014-multi-scheduler-runtime.md` -- the per-scheduler
  `statistics` keys defer to this; busy-dist-port pairs with its dist
  work.
- OTP source (OTP 29.0.1, `~/github/erlang/otp/`):
  `erts/emulator/beam/erl_bif_trace.c` (trace flag atoms `:759-810`,
  flag readback `:1533-1553`, system_profile options `:3767-3841`);
  `erts/emulator/beam/erl_trace.c` (system_monitor message shapes:
  `long_schedule` `:1521/1584`, `long_gc` `:1652`, `large_heap`
  `:1723`, `long_message_queue` `:1889/1914`, `busy_port` `:1935`,
  `busy_dist_port` `:1947`); `erts/emulator/beam/erl_db_util.c`
  (`db_prog_match`, the match-spec engine shared by ETS + trace);
  `lib/kernel/src/trace.erl` (the OTP-27 session API mapping table
  `:96-104`); `lib/kernel/src/seq_trace.erl`;
  `erts/emulator/beam/erl_bif_info.c` (`process_info` keys: catchlevel
  `:2168`, label `:2304`, garbage_collection_info `:2096`, seq token
  `:2161`).
- DREAM source: `dreamvm-bif-erlang/src/trace.rs` (trace BIFs + emit
  helpers + registries + the O2 timestamp helpers `timestamp_term` /
  `finish_trace_message` + `emit_proc_event` / `emit_sched_event`),
  `dreamvm-bif-erlang/src/seq_trace.rs`,
  `dreamvm-process/src/trace_flags.rs` (`F_TRACE_*` + the O2
  `TRACE_TS_*` timestamp-type bits + `TRACE_SCHED_EXIT` + `ts_type`),
  `dreamvm-bif-erlang/src/process.rs` (`maybe_emit_proc_event` at the
  register/unregister/link/unlink BIF sites),
  `dreamvm-bif-erlang/src/trace.rs` (`SystemMonitorSnapshot` +
  `get_system_monitor_snapshot` + `validate_system_monitor_opts` -- the
  O3 `long_message_queue` watermarks + `busy_port`/`busy_dist_port`
  flags),
  `dreamvm-process/src/process.rs` (`ProcessFlags::msgq_mon_high`/
  `msgq_mon_low` -- the O3 edge-trigger armed state),
  `dreamvm-sched/src/run_loop/helpers.rs` (`sched_trace_hook` + the O3
  `check_long_msgq` / `build_busy_port_monitor_msg` helpers) +
  `mod.rs` (the two `R3 RECONCILE` schedule-boundary emit sites + the O3
  `long_message_queue` post-slot hook),
  `dreamvm-interp/src/dispatch/runtime_statistics.rs` (`statistics/1`),
  `dreamvm-interp/src/dispatch/runtime_erts_internal.rs`
  (`scheduler_wall_time`); test probes
  `dreamvm-sched/tests/{trace_hooks,trace_matchspec_oracle,
  trace_o2_oracle,system_monitor_hooks,observer_cli_bif_surface}.rs`,
  `dreamvm/tests/{dbg_tracer_probe,recon_probe,tprof_probe}.rs`.
- O7 trace differential oracle: `crates/xtask/src/oracle/trace.rs`
  (`gen-trace-oracle` capture/verify + `check-trace-oracle` provenance),
  `crates/dreamvm-sched/tests/oracles/trace_oracle.toml` (the committed
  OTP-29.0.1 capture), `crates/dreamvm-sched/tests/trace_oracle.rs` (the
  consolidated DREAM-side differential).
