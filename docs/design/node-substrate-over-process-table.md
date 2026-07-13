# NodeSubstrate over ProcessTable -- the Chain-A keystone seam

Status: Design accepted (ADR 0015). C1-C8 + C10 LANDED (C5 conformance hook
green; C7 is the read-only code_server query host -- the dynamic-load front
door stays scheduler-side per ADR 0010, see the C7 entry; C8 is the
group_leader io device, which lands Decision 2a's `HostOp::Send { from }`
widening and the prim_tty device-front-door reconciliation, see the C8 entry;
**C10 is the global name-registry host, which lands the `SubstrateQuery`
authoritative-read hatch and RESOLVES the C5 GAP 2 name-target monitor DOWN
object + noproc**, see the C10 entry). **C9 (erpc) LANDED -- the C-series closer:
it lands Decision 2b's paired erly `reply_spawn_request(requester)` trait change
+ the `HostOp::SpawnReply { requester }` widening, see the C9 entry. C11
(net_kernel) LANDED, see the C11 entry.**
**C12 (supervisor + gen_server) LANDED as a convergence-VALIDATION chunk, not a
host-wiring chunk** -- the scope determination (C12 entry below) is that
`supervisor`/`gen_server` are pure-Erlang OTP *behaviours* that already run as
loaded `.beam` on DREAM's interpreter, so the seam is for the SERVICE hosts, not
these user-facing behaviours; the convergence payoff is the real-`.beam` proof
that DREAM runs them faithfully (`c12_sup_gen_server_driver`, green vs OTP
29.0.1). With C9 (erpc) + C11 (net_kernel) + C12 done, the C-series is CLOSED.
Date: 2026-06-12

## What this is

The concrete design for DREAM's implementation of erly's
`erly_node_substrate::NodeSubstrate` trait over DREAM's own
`ProcessTable`. It is the seam that lets an erly OTP-service host
(starting with `erly-file-host`'s `file_server_2`) register as a named
DREAM process and **synchronously reply** to a DREAM BEAM caller's
`gen_server:call` -- the exact gap the Chain-A build investigation isolated.

It is also DREAM's north-star convergence seam (ADR 0011 /
`docs/stewardship/erly-boundary.md`): the same impl that serves
`file_server_2` serves every in-process erly host (code / global / io /
supervisor / erpc) and is the substrate on which the Rust-native OTP
services eventually run. The crate scope doc
(`docs/crates/dreamvm-node-substrate.md`) pre-decided the *what/why* per
ADR 0005; this doc decides the *how*, against the real source, so it can
be implemented as a bounded chunk sequence.

The core decision (the crate, the layer, the reply mechanism, the drive
model, the ADR-0014 reconciliation) is captured in
`docs/decisions/0015-node-substrate-over-process-table.md`. This doc is
the engineering detail behind that ADR.

## Gap analysis (from the investigation)

The investigation verified the erly side is consumable as-is
(`erly-file-host-tokio::FileHost::with_substrate` + `handle_mailbox_event`
decode the full `file_server_2` request set and reply via
`NodeSubstrate::reply_gen_call`; no erly gap). Every blocker is
DREAM-side. The five facts:

1. **No DREAM `NodeSubstrate` impl exists.** `rg 'impl.*NodeSubstrate'
   crates/` returns nothing. `erly-node-substrate` is only a transitive
   dep via `erly-pg-host-tokio`; no DREAM crate names it directly. pg
   runs on `erly-node-tokio`'s *own* substrate (a Mode-A `NodeCore`), not
   on `ProcessTable`.

2. **pg never crosses the synchronous-reply boundary.** `dreamvm-bif-pg`
   intercepts `pg:*` at the **BIF layer** and calls `PgHostHandle`
   directly over a `tokio::mpsc` command channel + per-call `oneshot`
   reply (`crates/dreamvm-host-runtime/src/{handle,task}.rs`). The reply
   goes back to the *BIF body*, which returns it to the caller as the BIF
   result -- it is never a `{Tag, Reply}` message that has to land in a
   DREAM process mailbox. `file_server_2` is the opposite: `file.erl`
   does `gen_server:call(file_server_2, Req)`, which sends
   `{'$gen_call', {From, Tag}, Req}` to the *registered name* and blocks
   on `receive {Tag, Reply}`.

3. **erly's `reply_gen_call` routes over a dist-peer transport.**
   `erly-node-tokio`'s `NodeCore::reply_gen_call` builds `{Mref, Reply}`
   (or the alias form) and dispatches via `send_to_peer_tx(from_node,
   DistMessage::Send{...})`, resolving `from_node` from the caller pid's
   node. A DREAM-local caller's node *is* the DREAM node; the host's
   Mode-A erly node has no peer transport to it, so the reply is dropped
   and the `gen_server:call` hangs.

4. **`RustProcess::handle_message` has no reply target.**
   `fn handle_message(&mut self, msg: Term) -> Vec<Term>`
   (`crates/dreamvm-rust-process/src/trait_def.rs:52`) returns reply
   terms with no destination and no `&mut ProcessTable`. A `'$gen_call'`
   reply must be `{Tag, Reply}` enqueued into the *caller's* mailbox,
   and `Tag`/`From` live inside the inbound envelope. `Vec<Term>` cannot
   express that.

5. **The scheduler does not drive `RustProcessHost`.** `rg
   'RustProcessHost|rust_process' crates/dreamvm-sched/src/` is empty.
   `spawn_rust_process` returns the host to the caller and documents
   "the full Scheduler loop does not yet know how to drive a
   `RustProcessHost`" (`crates/dreamvm-rust-process/src/spawn.rs:20-28`).
   An inbound `'$gen_call'` sitting in the host's mailbox is never served.

The corrected conclusion: a `SupervisedFileHost` clone of
`SupervisedPgHost` cannot work, because pg's whole architecture sidesteps
the three things `file_server_2` needs (a name in DREAM's own table, a
reply delivered into a DREAM mailbox, a driven host loop). The seam is a
real design chunk, not a port.

## The interface DREAM must implement

`erly_node_substrate::NodeSubstrate` (read at
`~/projects/erly/crates/erly-node-substrate/src/substrate.rs`). It is
**sans-io**: every op is a non-blocking state mutation; *all waiting is
driver-supplied*. One synchronous trait serves the blocking, tokio, and
cooperative-scheduler drivers alike -- the crate's own module doc names
"a bring-your-own cooperative scheduler (DREAM)" as a target implementor
(`erly-node-substrate/src/lib.rs:20-23`). The two associated types:

- `type Mailbox` -- the inbound-event handle a spawned local pid owns;
  the host treats it opaquely, the driver reads it to produce
  `SubstrateEvent`s.
- `type Error: std::error::Error + Send + Sync + 'static`.

### Method-by-method mapping over `ProcessTable`

The mapping below is the heart of the design. `DreamSubstrate` holds the
state the op needs (detailed in "The two-half split" -- some ops touch
`ProcessTable` directly, some defer across a channel). Citations are to
`crates/dreamvm-process/src/table.rs` unless noted.

| `NodeSubstrate` method | DREAM mapping |
| --- | --- |
| `local_pid()` | `pid_gen.next()` -- a fresh `ErlPid` from the table's `PidGenerator`. |
| `local_ref()` | The table's ref generator (the same mint `erlang:make_ref/0` / timer refs use, carrying the live node name). |
| `spawn_local(opts)` | `ProcessTable::spawn(SpawnOpts)` -> `ErlPid`; the `Mailbox` is a handle that reads that pid's `Process::mailbox`. `opts.trap_exit` maps onto `SpawnOpts` trap-exit. |
| `spawn_local_named(name, opts)` | `spawn` then `register_name(name_idx, pid)` (`table.rs:2020`), atomically before the pid is observable -- so DREAM's `whereis` resolves `file_server_2`. `name_idx` is the `AtomIndex` for the erly `Atom` interned in the shared `AtomTable`. |
| `terminate_local(pid)` | `ProcessTable::exit_process(pid, Normal)` -- unregisters the name, fires EXIT to links + DOWN to monitors, removes the slot (the table's exit sequence, `table.rs:18-28`). Idempotent on an unknown pid. |
| `send(target, msg)` | `LocalPid`/`LocalName` -> `deliver_send` / `send` after `etf_to_dream`; `RemotePid`/`RemoteName`/`AliasRef` -> the existing `pending_dist_sends` queue (`DistSendTarget`). The dist path already exists; the substrate just routes into it. |
| `monitor(from, target)` | The table's monitor primitive: insert into `monitors_in` keyed on a fresh ref; remote-pid target uses `pending_dist_monitors`. |
| `demonitor(from, ref_)` | Remove the monitor; remote uses `pending_dist_demonitors`. |
| `link(from, to)` / `unlink` | The table's link primitives (`Process::links`); remote uses the dist link path. |
| `exit(to, reason)` | Deliver an exit signal (the `Signal::Exit` path), distinct from `terminate_local` (which reclaims the slot). |
| `register(name, pid)` / `unregister(name)` | `register_name` (`table.rs:2020`) / `unregister_name` (`table.rs:2069`). |
| `whereis(name)` | `whereis_name(name_idx)` -> `Some(pid)` for `RegName::Pid` (`table.rs:2086`). |
| `is_process_alive(pid)` | `ProcessTable::is_alive(pid)` for a local pid (`table.rs:1359`); `true` for a non-local pid (the owning node is authoritative, matching the trait contract + `global:where/1`). |
| `is_local_pid(pid)` | `PidGenerator::is_local(pid)`: node name AND creation (incarnation) must both match this node, per OTP's `(sysname, creation)` identity rule. A same-name pid from a prior incarnation is not local. |
| **`reply_gen_call(envelope, reply)`** | **The crux -- see below.** Enqueue `{Tag, Reply}` (or `[alias|Mref]`-tagged) into `envelope.from_pid`'s mailbox via `ProcessTable::send`. |
| `reply_spawn_request(ref, requester, response)` | Maps onto the existing `pending_dist_spawn_req_replies` queue (`table.rs:483`) -- the SPAWN_REPLY dispatch DREAM already does for `erpc`. The `requester` (Decision 2b, erly ADR 0035) fills `PendingDistSpawnReply.to` with the real OTP `DOP_SPAWN_REPLY` `To`. Inert for `file_server_2`; load-bearing for the erpc host (C9). |

Term-type bridge: the trait speaks `erly_etf::Term`; `ProcessTable`
speaks `dreamvm_term::Term`. The conversion already exists --
`dreamvm_etf::conv::{etf_to_dream, dream_to_etf}`
(`crates/dreamvm-etf/src/conv.rs:85,272`), which `dreamvm-bif-pg` and
`dreamvm-distribution::term_conv` already use across this exact boundary.
The substrate interns/uninterns atoms against the same shared
`Arc<AtomTable>` the table holds (`table.rs:868`).

## `reply_gen_call` -> mailbox (the crux)

OTP's `gen_server:call(Name, Req)` (`lib/stdlib/src/gen.erl:240-282`)
sends `{'$gen_call', {From, Tag}, Req}` to the registered process and
blocks in `receive {Tag, Reply} -> Reply`. `Tag` is a bare monitor
`Reference` (local path) or the improper list `[alias | Mref]` (remote,
OTP 24+). erly already decodes both into `GenCallEnvelope { from_pid,
tag, request }` (`erly-node-substrate/src/value_types.rs:53-112`).

`DreamSubstrate::reply_gen_call(envelope, reply)` does, in order:

1. Convert `reply` (`erly_etf::Term`) to a `dreamvm_term::Term` via
   `dream-side etf_to_dream` against the shared `AtomTable`.
2. Build the wire reply term:
   - `GenCallTag::Mref(r)` -> `{r, Reply}` (the 2-tuple OTP's
     `gen.erl` reply path builds).
   - `GenCallTag::Alias(r)` -> deliver to the alias: route the
     `{r, Reply}` through the alias-ref send path so it reaches the
     caller even if the monitor timed out (the OTP 24+ alias contract;
     DREAM's `deliver_send` already handles `Repr::Ref` alias targets,
     `table.rs:991`).
3. Enqueue it into `envelope.from_pid`'s mailbox via
   `ProcessTable::send(&from_pid, reply_term)` (`table.rs:1414`) -- the
   local-delivery analogue of erly's peer-transport dispatch. `send`
   pushes into the target `Process::mailbox` and returns `false` (a
   benign no-op) if the caller already exited, matching BEAM's
   "`gen_server:call` reply to a dead caller is dropped."
4. Record the target pid for wakeup so the parked caller's `receive`
   re-runs (`pending_wakeups`, the same mechanism `deliver_send` uses).

That is the entire reply path: no dist transport, no peer node, no
`Trap`. The reply is an ordinary local message into an ordinary local
mailbox, which is exactly what the parked BEAM caller is waiting on.

## The two-half split (the drive model + ADR-0014 reconciliation)

The decisive constraint comes from ADR 0014: **`ProcessTable` is owned by
the `Scheduler` by value (`crates/dreamvm-sched/src/lib.rs:338`), one per
scheduler thread, lock-free, never shared** (mirroring OTP's
`ErtsSchedulerData`). The erly host loop, by the proven topology, runs as
a **tokio task** (the pg host does exactly this -- ADR 0014 keeps tokio as
a separate async runtime for trap futures + host tasks, with scheduler
threads `Handle::enter`'d but never running a scheduler loop on tokio).

Therefore a tokio host task **cannot hold `&mut ProcessTable`**. The
substrate splits into two halves that meet at a channel -- the same
async-task-feeds-a-`std::mpsc` bridge A7's socket delivery and the pg
host's `PgHostEvents` already use:

```text
  TOKIO HOST TASK (erly FileHost, !owns ProcessTable)
    drive loop:  host.mailbox().recv().await   (driver-supplied wait)
                   -> SubstrateEvent::GenCall { envelope }
                   -> FileHost::handle_event(&mut tx_substrate, ev)
                        serves the fs op, then calls:
                        tx_substrate.reply_gen_call(envelope, reply)
                          -> push HostReply { to: from_pid, term, tag }
                             through HostOpSender            (no &mut table)
                             and notify the parked scheduler
       |
       |  std::mpsc + idle notify
       v
  SCHEDULER THREAD (owns ProcessTable)
    run_one() slot boundary, new drain step:
       for reply in host_reply_rx.drain():
          table.send(&reply.to, reply.term)   // the actual mailbox enqueue
          table.pending_wakeups.push(reply.to)
```

So `DreamSubstrate` is **two cooperating types**:

- **`DreamSubstrateTx`** (lives in the tokio host task): implements
  `NodeSubstrate`. Its ops that *mutate node state* (`reply_gen_call`,
  `send`, `register`, `monitor`, `terminate_local`, ...) push a typed
  `HostOp` through `HostOpSender`, whose `std::sync::mpsc` channel preserves
  effect order and whose notify wakes an idle scheduler. Its *pure-alloc /
  read* ops (`local_pid`, `local_ref`, `is_local_pid`, `whereis`) are
  served from `Send + Sync` snapshots the task owns: pid/ref generators
  are cloneable and node-scoped; `whereis`/`is_process_alive` for the
  host's own registered names are answerable from a small task-local map
  the scheduler keeps in sync (the host registers exactly one name and
  monitors a bounded set, so the snapshot is tiny). Where an op genuinely
  needs an authoritative table read mid-turn, it is expressed as a
  request/`oneshot` pair (the pg `PgHostHandle` shape) -- but
  `file_server_2`'s request set needs none of these mid-turn, so the v1
  impl is push-only and adds the request/reply channel only if a later
  host (global / supervisor) requires it.

- **`HostOp` drain** (lives in the scheduler): a new per-slot drain step
  in `run_one` (alongside `deliver_async_io_messages` /
  `drain_dist_inbox`, `crates/dreamvm-sched/src/run_loop/mod.rs:191-207`)
  that applies each `HostOp` against the `&mut ProcessTable` it owns:
  `HostOp::Reply{to, term}` -> `table.send` + wakeup; `HostOp::Send` ->
  `deliver_send`; `HostOp::Register` -> `register_name`; etc.

This is the **only** ADR-0014-safe shape: the reply crosses from the
tokio host task to the owning scheduler's `ProcessTable` as a queued
effect applied under that scheduler's `&mut`, exactly as ADR 0014
specifies cross-runtime effects are applied ("an enqueue onto the
destination scheduler's inbox, applied under that scheduler's `&mut`",
ADR 0014 §4). It also means the multi-scheduler future needs no rework:
if the caller lives on scheduler B and the host's drain runs on scheduler
A, `HostOp::Reply` routes onto B's cross-scheduler inbox (ADR 0014 §3) by
the caller pid's home id -- the same `pending_dist_sends`-style routing,
generalised. For the v0.6 N=1 runtime the drain and the table are on the
same thread, so it is a direct `table.send`.

### Why the host task model and not "host as a schedulable BEAM entity"

A `RustProcessHost` *could* be made a first-class run-queue entity driven
inline on the scheduler thread (the `rust-first-class` vision in the
scope doc). That is strictly more invasive: it requires the host loop to
be re-entrant at reduction boundaries and to yield, and it forces the
erly host (written `async`, awaiting its mailbox) to be restructured. The
tokio-task model reuses the *proven* `SupervisedPgHost` supervision shape
(tokio task whose lifecycle is owned by a `RustProcess`) and the *proven*
slot-boundary drain. We take the host-task model for v0.6 and leave the
schedulable-entity model to the `rust-first-class` axis, which is
sequenced-later in the scope doc and needs its own trigger.

### `RustProcess` / `RustProcessHost` plumbing

The host-task model means the erly `FileHost` is *not* itself a
`RustProcess`; the `RustProcess` is the **supervisor** of the host task
(exactly `SupervisedPgHost`'s role -- it owns the tokio `JoinHandle` and
tears it down on exit). So the investigation's "secondary gap"
(`RustProcess::handle_message` has no reply target) is resolved not by
widening `handle_message` but by *bypassing* it: the reply path is the
`HostOp` channel, not a `handle_message` return value. `RustProcess`
keeps its minimal v0.4 surface; the supervising process uses it only for
lifecycle (start / link / monitor / shutdown).

`spawn_rust_process` (`crates/dreamvm-rust-process/src/spawn.rs:66`)
already registers a real `ErlPid` in the table; the supervised
file-host process is spawned the same way the pg host is. The *named*
registration of `file_server_2` is done by the host task through the
substrate's `spawn_local_named` -> `HostOp::Register` -> the scheduler's
`register_name`, so the name lands in the **scheduler's** `ProcessTable`
(the disjoint-name-table bug #2 is closed by construction).

## End-to-end caller park/resume trace

The K1 caller-side decision (settled in the host-runtime scope doc: the
caller parks on `receive`, no `BifReturn::Trap`) holds. The full trace
for `file:read_file("/x")` from a BEAM process P:

1. P runs `file.erl`, which calls `gen_server:call(file_server_2, {read_file, "/x"})`.
2. `gen.erl` mints `Mref = monitor(process, file_server_2)`, sends
   `{'$gen_call', {P, Mref}, {read_file, "/x"}}` to the registered name,
   and executes `receive {Mref, Reply} -> ... end`. P has no matching
   message, so it **parks** (status `Waiting`) -- ordinary `receive`
   scheduling, no trap.
3. The send resolves `file_server_2` via `ProcessTable::whereis_name` to
   the host-supervisor pid and enqueues the envelope into its mailbox;
   the host-supervisor's tokio task is reading that mailbox.
4. The tokio host task's `recv().await` returns the envelope;
   `handle_mailbox_event` lifts it to `SubstrateEvent::GenCall` and calls
   `FileHost::handle_event(&mut tx_substrate, ev)`, which decodes
   `{read_file, "/x"}`, runs `std::fs::read` against the sandbox
   `FileRoot`, encodes the OTP wire reply `{ok, <<bytes>>}`, and calls
   `tx_substrate.reply_gen_call(envelope, {ok, Bin})`.
5. `reply_gen_call` pushes `HostOp::Reply { to: P, term: {Mref, {ok, Bin}} }`
   onto the `std::mpsc` channel (no `&mut table` on the tokio side).
6. Next scheduler slot, `run_one`'s new drain step pops the `HostOp`,
   calls `table.send(&P, {Mref, {ok, Bin}})` (`table.rs:1414`), and
   pushes P onto `pending_wakeups`.
7. `drain_table_signal_wakeups` (`run_loop/mod.rs:185`) flips P
   `Waiting -> Runnable` and enqueues it. P's `receive {Mref, Reply}`
   now matches; `gen.erl` demonitors and returns `{ok, Bin}` up through
   `file.erl`. P resumes normally.

No step blocks the scheduler thread; the `std::fs` read happens on the
tokio task (off the scheduler), honouring the
`Handle::block_on`-in-a-BIF ban (`docs/stewardship/resilience.md`).
Small boot-path reads may run inline on the tokio task; large
positioned/streaming reads offload to the tokio blocking pool -- the same
trade `dreamvm-bif-file` already documents.

## Generality: the same seam serves every in-process host

The seam is **not** file-specific. `erly-node-substrate`'s module doc
lists the host crates it serves: "supervisor, gen_server, pg, global,
code, io, net_kernel, erpc" (`erly-node-substrate/src/lib.rs:5-6`). Each
is, like `file_server_2`, a named `gen_server` that receives
`'$gen_call'` (and `'$gen_cast'`, `sys`, monitor-down) events and replies
via `reply_gen_call`. The `SubstrateEvent` enum already covers the full
inbound surface -- `GenCall`, `Cast`, `SysCall`, `MonitorDown`, `Exit`,
`SpawnRequest`, `NodeUp`/`NodeDown`
(`erly-node-substrate/src/event.rs:104-184`) -- and `DreamSubstrate`
implements every `NodeSubstrate` op, not just `reply_gen_call`. So:

- **code server** (`code_server` / `erl_prim_loader`): same `'$gen_call'`
  reply path; unblocks dynamic code loading via the OTP path.
- **global**: `is_process_alive` + `monitor` + `reply_gen_call`; the
  trait's `is_process_alive` doc explicitly cites the `global:where/1`
  liveness gate.
- **io** (`user` / `standard_io` server): `'$gen_call'`-shaped io_requests.
- **supervisor / gen_server hosts**: the de-risk spike the scope doc
  names (one unmodified host loop driven from both `erly-node-blocking`
  and DREAM's scheduler).
- **erpc**: `SpawnRequest` -> `reply_spawn_request`, mapping onto the
  `pending_dist_spawn_req_replies` queue DREAM already has.

This is the load-bearing justification for building the generic seam
rather than a one-off `SupervisedFileHost` adapter: the marginal cost of
`file_server_2` over the generic substrate is the file *host
registration + drive task*, and every subsequent host is the same
registration + a different erly host crate. ADR-0034 (erly) built the
trait for exactly this fan-out; DREAM's impl is the other half.

## erly boundary (ADR 0004 / erly-boundary.md)

- **DREAM implements the substrate and owns `ProcessTable`.** The trait,
  the host loops, and the OTP semantics (the `file_server_2` request set,
  the `gen_server` reply protocol) live in erly. DREAM owns the scheduler,
  the process table, the mailbox, and the supervision wrapper. No fork:
  identity types stay canonical in `erly-symbols` (ADR 0004); DREAM's
  `dreamvm-term` wraps them for in-VM packing, and the substrate converts
  at the boundary via the existing `dreamvm-etf` conv.
- If implementing `DreamSubstrate` surfaces a genuine gap in
  `erly-node-substrate`'s trait surface (the investigation judged it
  sufficient), route the erly change through the erly agent-pool
  (`~/projects/erly/.claude/agent-pool/slot-{1..4}`) per the erly-pool
  pattern -- do not fork erly.

## Crate + layer

`dreamvm-node-substrate`, a **new crate** (the scope doc already exists
per ADR 0005). Layer placement:

- It adapts `dreamvm-process` (`ProcessTable`, layer 6/7) and is driven
  from `dreamvm-sched` (layer 7) and the host-task supervision in
  `dreamvm-host-runtime` (layer 8).
- The `DreamSubstrateTx` half (the `NodeSubstrate` impl + the `HostOp`
  channel + term conv) depends only on `dreamvm-term`, `dreamvm-etf`,
  `dreamvm-process`, `erly-node-substrate`, `erly-symbols` -- it does
  **not** name `dreamvm-sched` (the scheduler *drains* the channel, the
  consumer-side edge, exactly as `dreamvm-host-runtime` avoids a
  `dreamvm-sched` edge by exposing a receiver the scheduler holds).
- That puts `dreamvm-node-substrate` at **layer 7** (alongside
  `dreamvm-rust-process`), with the scheduler drain (layer 7) and the
  host supervision (layer 8) as its consumers. Finalize against
  `crates/xtask/src/main.rs::layer_map` at implementation time and update
  the scope doc's "projected 7+" to the concrete number.

The erly file host wiring (the tokio drive task + `RustProcess`
supervisor) lives in `dreamvm-host-runtime` (layer 8), reusing the
`SupervisedPgHost` supervision shape, and consumes `dreamvm-node-substrate`
for the substrate impl.

## Implementation chunk sequence

Each chunk is one cohesive commit, preflight-green, real-`.beam` fixture
where bytecode executes (ADR 0008). Ordered so every step compiles and
the round-trip is provable before the file host lands.

1. **C1 -- `dreamvm-node-substrate` crate + `DreamSubstrateTx` skeleton.**
   New crate, scope-doc layer finalized. `NodeSubstrate` impl with the
   `HostOp` enum + `std::mpsc` channel; the pure-alloc/read ops
   (`local_pid`, `local_ref`, `is_local_pid`, `whereis` from snapshot)
   and the push-only mutating ops. `reply_gen_call` builds the
   `{Tag, Reply}` term (Mref + alias forms) and pushes `HostOp::Reply`.
   Unit tests on the term construction (both tags) + the channel push.
   No scheduler wiring yet.

2. **C2 -- scheduler `HostOp` drain. LANDED.** A new per-slot drain step
   `drain_host_ops` in `run_one` (`run_loop/mod.rs`, ordered alongside
   `drain_dist_inbox`) that applies `HostOp::{Reply, Send, Register,
   Unregister, TerminateLocal, Monitor, Demonitor, Link, Unlink, Exit,
   SpawnReply}` against `&mut ProcessTable` via `apply_host_op`, with
   `pending_wakeups` for `Reply`/`Send`. The scheduler holds the `HostOp`
   receiver on `SchedulerIo` (`host_op_tx`/`host_op_rx`, a
   `std::sync::mpsc` pair) and exposes a notifying `HostOpSender` via
   `Scheduler::host_op_sender()` for C3 to build a `DreamSubstrateTx`
   around (mirroring `dist_inbox_sender`). Each op maps onto an existing
   `ProcessTable` / dist-queue primitive -- no new table method was
   needed. A successful host send also pokes the scheduler's shared host-op
   notify, because a callback can finish after the scheduler parks. The N>1
   cross-scheduler-routing point is marked in
   the `drain_host_ops` doc-comment (the `Reply` / local-`Send` arms in
   `apply_host_op`). Tests (constructed-input, no erly host yet): a
   `HostOp::Reply` to a parked process delivers `{Tag, Reply}` into its
   mailbox and flips it Waiting -> Runnable; `HostOp::Send{LocalPid}`
   delivers; `HostOp::Register` binds the name so `whereis_name` resolves
   it; an empty channel is a no-op.

   Two op arms are reserved seams (inert for `file_server_2`, completed by
   a later host): remote `HostOp::Send` and `HostOp::SpawnReply` need a
   sender / requester pid the `NodeSubstrate` trait does not carry at the
   seam, so they route onto the dist queues with a node-local sentinel
   `from`/`to` and a loud comment. The erpc-host chunk that activates
   `SpawnReply` threads the requester pid through (widening the `HostOp`).

3. **C3 -- the file host drive task + supervisor in `dreamvm-host-runtime`.
   LANDED.** `SupervisedFileHost` is a `RustProcess` whose `ProcessTable` pid
   is the identity `file_server_2` resolves to; its mailbox receives the
   inbound `'$gen_call'` envelopes. A tokio drive task owns the erly
   `FileHost::with_substrate(&mut tx, FileRoot, cfg)` and the
   `inbound_rx.recv().await` + `GenCallEnvelope::try_from_term` +
   `handle_event(GenCall)` loop. The two halves meet at an inbound
   `tokio::sync::mpsc` (the mirror of the outbound `HostOp` `std::mpsc`):
   `SupervisedFileHost::handle_message` (driven by `RustProcessHost::drive` on
   the scheduler thread) pushes each envelope term onto it; the drive task
   `recv`s, converts DREAM->etf, decodes the envelope, runs the fs op on the
   tokio task (honouring the `Handle::block_on` ban), and replies via
   `tx.reply_gen_call -> HostOp::Reply`, which C2 delivers into the caller's
   mailbox + unparks it.

   Construction is two steps so the name binds to the driven mailbox:
   `SupervisedFileHost::new()` returns the `RustProcess` + the inbound
   receiver; after `spawn_rust_process` yields the supervisor pid,
   `SupervisedFileHost::start(supervisor_pid, inbound, wiring, root, cfg,
   runtime)` pushes the authoritative `HostOp::Register {file_server_2 ->
   supervisor_pid}` and spawns the drive task. The host's own
   `spawn_local_named("file_server_2", _)` (inside `with_substrate`) queues a
   duplicate `HostOp::Register` to its minted self-pid that loses the race
   (C2's `register_name` returns `Err` for the duplicate, dropped by
   `apply_host_op`), so the name stays on the supervisor pid -- the
   mint-then-Register window is closed by ordering. Kernel boot registers it.
   The C3 proof is a constructed-input integration test
   (`crates/dreamvm-host-runtime/tests/file_server_2_roundtrip.rs`): a parked
   caller's `{'$gen_call', {From, Mref}, {read_file, "hello.txt"}}` round-trips
   through the real scheduler + real `FileHost` + real `tempfile` sandbox; the
   `{Mref, {ok, <<bytes>>}}` reply lands in the caller's mailbox and flips it
   `Waiting -> Runnable`. The real-`.beam` differential is C4.

4. **C4 -- real-`.beam` differential anchor. LANDED.** A committed
   `file_diff_oracle.erl` fixture (compiled against the `mise.toml`-pinned
   OTP 29.0.1) exercises the boot-path-critical `file:*` surface --
   `file:read_file/1`, `file:read_file_info/2` (all three `{time, T}`
   modes: `local`/`universal` -> calendar tuple, `posix` -> integer),
   `file:list_dir/1`, `file:get_cwd/0`, and the `enoent`-vs-`badarg` error
   ordering. The test (`crates/dreamvm/tests/file_diff_oracle.rs`) runs the
   identical `.beam` on real OTP `erl` (the oracle, captured as
   `term_to_binary/1` and decoded into a DREAM term) AND through the full
   DREAM VM (kernel-booted, fixture loaded, driven to exit), against the
   SAME on-disk sandbox, and asserts the two result terms are structurally
   equal (ADR 0008). DREAM matched OTP byte-for-byte on every shape; no
   divergence surfaced. This closes Chain A's file foundation: a real
   `.beam`'s `file:*` results are OTP-faithful end-to-end.

   **C4 scope correction (2026-06-12).** The original C4 framing -- "wire
   the native `SupervisedFileHost` into kernel boot under `file_server_2`
   and route `file:read_file/1` through the C3 drive task; un-ignore
   `file_io_server_probe.rs` (nothing registers `file_server_2`)" -- rested
   on three stale premises, all corrected here:
   - **OTP's own `file_server` already provides `file_server_2`.** DREAM
     boots the real OTP kernel (`BootExecutor` -> OTP `kernel.erl`'s
     `kernel_sup`), and `kernel_sup`'s child `#{id => file_server_2, start
     => {file_server, start_link, []}, ...}` (`lib/kernel/src/kernel.erl`)
     registers the `file_server_2` name. `file_io_server_probe.rs` is NOT
     `#[ignore]`d and passes today through that OTP-native path
     (`file:open/2` -> `file_server` -> `file_io_server`). Registering the
     native `SupervisedFileHost` under the same name during boot would
     collide with `kernel_sup`'s child (a duplicate `file_server_2`
     registration) and destabilise a working boot.
   - **`file:read_file/1` does not route through `file_server_2` at all.**
     DREAM's interp intercepts `file:read_file/1`, `read_file_info/1,2`,
     `list_dir/1`, `get_cwd/0` in `dispatch_file_bif` and delegates
     directly to the `prim_file:*` BIFs (the stateless whole-file path);
     only `file:open/2`, `file:write/2`, `file:close/1` reach
     `gen_server:call(file_server_2, _)`. So a real `.beam`'s
     `file:read_file/1` cannot round-trip through the C3 drive task without
     retiring that interp intercept -- an interp-lane change out of this
     chunk's scope, and a regression of the working `prim_file` path.
   - **The C3 native host stays the north-star seam, un-booted for now.**
     `SupervisedFileHost` + the `NodeSubstrate`-over-`ProcessTable` machinery
     (C1-C3) are intact and proven by the C3 constructed-input round-trip;
     they are the convergence seam for when DREAM eventually runs erly's
     Rust-native `FileHost` *instead of* OTP's BEAM `file_server` (retiring
     the interp intercept + the OTP `file_server` boot child together, as a
     deliberate sequenced swap). C4 does not perform that swap; it proves the
     file foundation is OTP-faithful on the path real code takes today.

5. **C5 (LANDED) -- the conformance hook.** Wired `DreamSubstrateTx`
   into `erly-node-substrate-conformance` so DREAM's impl is held to the
   same behavioural contract as `erly-node-{blocking,tokio}`. The
   conformance subject (`dreamvm-node-substrate/tests/conformance.rs`,
   `DreamConformance`) drives the seam END TO END: it owns a real
   `Scheduler` + a real `DreamSubstrateTx`, every mutating op goes
   through the Tx -> `HostOp` -> the real `drain_host_ops` (C2), read-back
   comes from the authoritative `ProcessTable`, and the signal pump
   mirrors the interpreter's `LoopRec` `drain_signals` so a substrate
   process (which runs no bytecode) gets its queued signals turned into
   mailbox messages the battery can observe. `dreamvm-sched` +
   `erly-node-substrate-conformance` are dev-dependencies of
   `dreamvm-node-substrate` (the consumer-side `sched` edge is dev-only,
   exempt from check-layers exactly as C3's host-runtime -> sched edge).

   **Tiers proven green:** identity / liveness / registry, the reply tier
   (`reply_gen_call` Mref + Alias, `reply_spawn_request` Accepted +
   Refused), and the full pid-target signal surface -- exit (normal /
   abnormal / kill->killed rewrite), kill-is-untrappable, link
   (normal-no-propagate, nonnormal-kills, to-trapping-delivers-EXIT),
   unlink, monitor DOWN (on terminate + on exit), demonitor (pid AND the
   name-resolution path), and send in every routing form (local pid,
   local name, unregistered-name-fails, remote pid / remote name / alias).

   **Gaps surfaced (documented; one closed, one pinned by a
   `*_is_a_known_gap` test that flips when the gap closes):**

   - *Creation-blind `is_local_pid`.* **RESOLVED.** `PidGenerator` now
     carries the running node's creation (incarnation) -- OTP's
     `erts_this_node->creation` -- defaulting to `0` for a non-distributed
     node and adopting the EPMD value via `set_creation()` at `setnode/2`.
     Every minted pid stamps it, and `PidGenerator::is_local` (which
     `DreamSubstrateTx::is_local_pid` defers to) checks BOTH node name AND
     creation, per OTP's `(sysname, creation)` identity rule. A same-name
     pid from a different incarnation now classifies not-local. The C5
     conformance battery's `stale_incarnation_classifies_not_local` runs as
     a real assertion in the identity tier (the `*_is_a_known_gap` test was
     deleted). The creation-`0` default leaves the distribution ETF
     encoder's wire-time creation-stamp path
     (`dreamvm-distribution::local_identity`) unchanged.
   - *Name-target monitor DOWN object + noproc.* **RESOLVED (C10).** The
     original gap: `HostOp::Monitor { Name }` resolved the name to a pid in
     `drain_host_ops` and recorded a pid-keyed monitor, so the DOWN carried a
     pid object (not the OTP `{Name, node()}` 2-tuple), and an
     unregistered-name monitor was a silent no-op (no immediate
     `DOWN(noproc)`). The fix (owned by C10, the first host that monitors by
     name) records the registered name on the target
     (`Process::name_monitors_in`) via `ProcessTable::monitor_by_name`, so the
     exit-walk delivers `{Name, node()}` as the DOWN object (a direct mailbox
     message, leaving the pid-target `Signal::Down` shape untouched), and an
     unregistered name fires the synchronous `DOWN(noproc)` via
     `ProcessTable::deliver_immediate_named_down`. The conformance battery's two
     name-target scenarios are re-enabled and the `*_is_a_known_gap` test is
     flipped to assert the resolved behaviour.

   Neither gap blocks C7/C8 (Tier 1 pure-`'$gen_call'` hosts never monitor
   by name and run single-incarnation), so the gate is GREEN for the next
   host.

   **R7 fold-in (the release-handling conformance assertion).** The C5
   battery file now also carries
   `dist_ac_failover_takeover_rides_existing_seam_ops` -- the R7 chunk of
   `docs/design/release-handling-and-dist-applications.md`. It proves §3.3's
   "the seam needs no new capability for release handling" claim at the
   seam level: the `dist_ac` boot-time-placement + failover/takeover
   membership exchange rides ONLY the existing seam ops. It drives the real
   scheduler's nodeup/nodedown forwarding (`apply_dist_events`, the C11
   seam) into a `monitor_nodes` subscriber and a registered-name AC reply
   through the trait `send`, asserting the `{nodeup,Node}`/`{nodedown,Node}`
   triggers and the `{ac_start_application_reply, ...}` land in the real
   mailboxes (authoritative read-back, the C5 discipline). The seam-op
   subset dist_ac uses is enumerated as the `DIST_AC_SEAM_OPS` const beside
   the test -- four existing mechanisms (monitor_nodes-via-Mailbox, trait
   `send`, Mailbox `observe`, local node identity), none new -- with a
   structural assertion guarding against a fifth (new-capability) op
   creeping in. It adds genuine seam-level coverage over R5b/R6's daemon
   e2e: those prove the failover *behaviour* against C BEAM; R7 proves it
   rides the *seam*.

Chunks 1-4 deliver `file_server_2` and unblock Chain A; chunk 5 hardens
the seam for the remaining hosts. Each is independently reviewable and
green.

## Top risks

- **The two-half channel adds a one-slot latency to every gen_call
  reply.** A `gen_server:call` to `file_server_2` completes one scheduler
  slot after the host task replies, not synchronously. This is correct
  and BEAM-faithful (the reply *is* an async message), and identical to
  the latency the pg outbound / socket-delivery drains already accept,
  but it must not be "optimised" into a `Handle::block_on` on the
  scheduler thread (the stewardship ban). Documented so no one regresses
  it.
- **`whereis` / `is_process_alive` snapshot staleness on the tokio side.**
  The push-only design answers a host's own-name reads from a snapshot;
  if a future host needs an authoritative cross-process table read
  mid-turn, it needs the request/`oneshot` channel (the `PgHostHandle`
  shape). `file_server_2` does not, so v1 is push-only -- but the design
  must keep the request/reply escape hatch visible so the next host adds
  it cleanly rather than reaching for a lock.
- **Multi-scheduler reply routing (ADR 0014).** At N>1, an `HostOp::Reply`
  whose target caller lives on a different scheduler than the host's
  drain must route onto the caller's cross-scheduler inbox, not the local
  table. v0.6 N=1 makes this a direct `table.send`; the design notes the
  routing point so the multi-scheduler chunk series generalises it the
  same way it generalises `pending_dist_sends`.
- **Term-conversion fidelity at the boundary.** Every reply crosses
  `erly_etf::Term` <-> `dreamvm_term::Term`. The conv is shared and
  already exercised by pg + dist, but the file reply set (binaries,
  `{error, Posix}` atoms, `#file_info{}` records) must round-trip
  exactly; the C4 differential fixture is the guard. **C4 LANDED green:**
  `file_diff_oracle.rs` proves DREAM's `file:*` result terms are
  structurally identical to OTP 29.0.1's on read_file binaries, the three
  `read_file_info` time-mode shapes, list_dir, get_cwd, and the
  enoent/badarg error tags. (Known open: `read_file_info/2` with an
  *unknown* `{time, T}` value coerces to `local` instead of OTP's
  stat-first `{error, badarg}` -- tracked in backlog under file I/O, not
  exercised by this fixture, which uses only the three valid modes.)
- **Name-table ownership regressions.** The whole bug class #2 is "the
  name landed in the wrong table." The design routes registration through
  `HostOp::Register` -> the scheduler's `register_name` specifically so
  `file_server_2` is in DREAM's table; a future shortcut that registers
  on an erly node instead would silently reintroduce the hang. The C4
  test (a real `gen_server:call` resolving the name) catches it.

## Seam-hardening decisions (post-C4, 2026-06-12)

Three open questions surfaced once C1-C4 landed `file_server_2` and the
seam was exercised by real code. Each is decided here and codified in
ADR 0015's amendment. The through-line: the seam was *correct* for
`file_server_2`'s narrow needs (one named host, local replies, no
self-pid identity, no remote sends, no spawn replies), but two
shortcuts it took -- a separate pid generator and two sentinel-`from`
dist arms -- are latent traps the moment a host with broader needs
lands. We fix the cheap one now and spec the one that needs erly.

### Decision 1 -- the host shares the table's `PidGenerator` (fix now)

**The hazard.** `DreamSubstrateTx` holds a `pid_gen: Arc<PidGenerator>`
(`crates/dreamvm-node-substrate/src/lib.rs:97`) used by `local_pid`,
`local_ref`, `spawn_local`, `spawn_local_named`, and `is_local_pid`.
But `ProcessTable` owns its generator **by value** (`pid_gen:
PidGenerator`, `crates/dreamvm-process/src/table.rs:556`), built once in
the scheduler (`ProcessTable::with_pid_gen(PidGenerator::new(node), ..)`,
`crates/dreamvm-sched/src/lib.rs:465`). `SubstrateWiring` today is fed a
**freshly constructed** `Arc::new(PidGenerator::new(node))` (the C3 test
does exactly this, `tests/file_server_2_roundtrip.rs`), *not* the one
the table owns.

`PidGenerator` carries its own `AtomicU32` `id`/`serial` counters with no
shared global state (`crates/dreamvm-process/src/pid_gen.rs`), so two
instances for the same node atom **both start at `id=1, serial=0` and
mint colliding `ErlPid`s.** Today it is inert: `file_server_2` never uses
its minted self-pid for identity -- the name binds to the *supervisor*
pid (a real table-spawned pid) via `HostOp::Register`, and
`reply_gen_call` targets the caller pid carried in the envelope. The
host's own `local_pid()` output is discarded. So no collision is
*observable* yet.

It stops being inert the instant a host relies on its minted self-pid as
a real identity -- e.g. a host that `monitor`s a client and stores the
returned ref against its own pid, registers a *second* helper process
under a name, or hands its pid to a peer in a message. The erpc host
(`local_pid()` to spawn a work-result identity,
`erly-erpc-host-blocking/src/host.rs:256`) and any future supervisor-style
host that spawns children both mint identities they then use. A
table-spawned process minting the same `id=1` pid would alias them --
two distinct logical processes with one pid, the classic
duplicate-identity corruption (`whereis`, monitors, links, and
`is_process_alive` all key on the pid).

**The decision: the host shares the table's generator, fixed now.** It is
a small, low-risk change in code we are actively shaping, and it closes a
latent identity-corruption class before any host can trip it -- exactly
the "fix it while you're in there" call the simplicity discipline
sanctions for low-risk cleanups. We do **not** wait for a trigger,
because the trigger (a host that uses its self-pid) is the *next* host we
bring up, and a duplicate-pid bug is the kind of silent corruption that
is expensive to diagnose after the fact.

**The mechanism (given ADR 0014's by-value, lock-free table).**
`PidGenerator::next(&self)` already takes `&self` and mutates only
through atomics, so a single instance is safely shared by `Arc` across
the scheduler thread and the tokio host task with no locking and no API
change. The table's by-value ownership is *not* in tension with this:
ADR 0014 forbids sharing the *`ProcessTable`* (slots, name table,
mailboxes -- the mutable runtime state) across threads, but the pid
generator is a pure monotonic counter, not runtime state. Sharing the
counter is identical in spirit to the shared `Arc<AtomTable>` the table
already holds and already hands to `DreamSubstrateTx` via
`SubstrateWiring` (`arc_atom_table()`). Concretely:

1. Change `ProcessTable`'s field to `pid_gen: Arc<PidGenerator>` (the
   table's own `next_pid` path is unchanged -- `self.pid_gen.next()`
   still works through the `Arc`).
2. Add `ProcessTable::arc_pid_gen(&self) -> Arc<PidGenerator>` (a clone of
   the `Arc`), mirroring the existing `arc_atom_table()`.
3. Expose `Scheduler::arc_pid_gen(&self)` (mirroring
   `arc_atom_table()` / `host_op_sender()`).
4. `SubstrateWiring` sources `pid_gen` from `sched.arc_pid_gen()` instead
   of a fresh `PidGenerator::new(..)`. The C3 test and any host wiring use
   the scheduler's handle.

After this, a self-pid minted on the host task is drawn from the *same*
monotonic counter the table draws from; the next table spawn cannot
re-mint it. The change is mechanical and entirely additive at the call
sites; it does not alter the two-half drive model or any `HostOp`.

> Implementation note for the code lane: this touches `dreamvm-process`,
> `dreamvm-sched`, and `dreamvm-host-runtime`. It is a single cohesive chunk
> (**C6** in the sequence below), independent of the host-ordering work.
> **Landed:** `ProcessTable` holds `Arc<PidGenerator>`,
> `ProcessTable::arc_pid_gen()` / `Scheduler::arc_pid_gen()` mirror
> `arc_atom_table()`, and `SubstrateWiring` sources its generator from
> `sched.arc_pid_gen()`. A `dreamvm-process` table-test interleaves host
> mints (via `arc_pid_gen()`) with table spawns and asserts no collision.
> `ProcessTable::with_arc_pid_gen` is the `Arc` constructor; the by-value
> `with_pid_gen` still works (it wraps in an `Arc` internally).

### Decision 2 -- widen the seams; the trait changes only for spawn reply

The C2 drain reserved two arms with sentinel `from`/`to` pids
(`crates/dreamvm-sched/src/run_loop/drain.rs`): remote `HostOp::Send`
(sentinel `from = ErlPid::new(local_node, 0, 0, 0)`) and
`HostOp::SpawnReply` (sentinel `to = ErlPid::new(request_ref.node(), 0,
0, 0)`). The reason is the same in both: the `NodeSubstrate` trait method
does not carry the pid the dist wire frame needs. They are **not** the
same severity, and the fixes differ.

**Remote `HostOp::Send` -- widen the `HostOp`, no erly change.** The dist
SEND frame's `From` field is load-bearing for the *remote* node's
tracing and `process_info(_, registered_name)`, but the erly trait's
`send(&mut self, target, message)`
(`erly-node-substrate/src/substrate.rs:98`) deliberately carries no
sender -- and **rightly so**: every host that relies on a reply already
embeds the reply target *inside the message payload* it sends, not in a
transport-level `From`. The code host sends `{code_server, Reply}` and
the io host sends `{io_reply, MRef, Status}`; the receiver matches on the
payload, never on the dist `From`. So the *trait* is correct as-is.

The `From` that belongs on the wire is the **host's own pid** (the
sender *is* the host process), which `DreamSubstrateTx` already knows.
The fix is to widen `HostOp::Send` to carry an explicit `from: Pid` that
`DreamSubstrateTx::send` fills with the host's own pid, replacing the
node-`0,0,0,0` sentinel in `queue_host_dist_send`. No host with a *local*
target is affected (the local arm needs no `from`). This is a pure DREAM
change; erly is untouched.

**LANDED (C8).** `HostOp::Send` now carries `from: Pid`.
`DreamSubstrateTx` records the host's self-pid the first time the host
`spawn_local`s (which `IoHost::with_substrate` does before it can receive
any event), via `record_self_pid`, and `send` stamps it through
`send_from()`. The C2 drain's `apply_host_send` takes the `from` and
threads it into `queue_host_dist_send` for the remote arms, retiring the
node-local sentinel for the host case; the local mailbox arm ignores it.
A host that `send`s before any self-spawn falls back to the old sentinel
(no v0.6 host does -- the self-spawn always precedes the first inbound
event). Unit-anchored by `send_carries_the_host_self_pid_as_from` in
`dreamvm-node-substrate`.

**`HostOp::SpawnReply` -- the trait must change; erpc forces it.** This
is the one that genuinely needs erly. The OTP dist control message is
`{DOP_SPAWN_REPLY, Ref, To, Flags, From}`
(`erts/emulator/beam/dist.c:3029`, built by `erts_dsig_send_spawn_reply`,
`dist.c:1881`), where **`To` is the requester pid** -- the process on the
*remote* node that issued `spawn_request` and is now blocked in `receive
{spawn_reply, ReqId, ...}` (`lib/kernel/src/erpc.erl:308`). The sentinel
`(request_ref.node(), 0, 0, 0)` is not a benign placeholder: a
SPAWN_REPLY addressed to pid `<node.0.0>` is delivered to a non-existent
process, the real requester's `receive` never matches, and the erpc call
hangs -- the *exact* failure mode this whole seam was built to kill,
reintroduced on the cluster path.

The requester pid is **not recoverable from the ref alone**: the ref is a
correlation key, not an address. erly captures it correctly at decode
time -- `SpawnRequest { from: Pid, ref_: Ref, .. }`
(`erly-node-substrate/src/spawn.rs:46`) -- and the erpc host *has it in
hand* (it stores `from: request.from.clone()`,
`erly-erpc-host-blocking/src/host.rs:351`). But the reply method
`reply_spawn_request(&mut self, request_ref: &Ref, response:
SpawnResponse)` (`substrate.rs:170`) drops it: the host calls
`substrate.reply_spawn_request(&request.ref_, Accepted { pid })`
(`host.rs:274`) and the requester pid never crosses the seam.

A substrate *could* stash a `Ref -> requester Pid` map internally
(populate on the surfaced `SubstrateEvent::SpawnRequest`, consult on
reply). We **reject** that: it pushes correlation state into every
substrate impl, it is invisible at the call site (the reader cannot see
that `reply_spawn_request` depends on a side table populated three
events ago), and it is exactly the kind of hidden coupling the simplicity
discipline rejects. The host already holds the requester pid in its
per-request context; the clean design threads it explicitly through the
one method that needs it. **Decision: change the erly trait signature** so
the requester pid is an explicit parameter:

```rust
// erly-node-substrate/src/substrate.rs -- CURRENT
fn reply_spawn_request(
    &mut self,
    request_ref: &Ref,
    response: SpawnResponse,
) -> Result<(), Self::Error>;

// PROPOSED (the requester pid the DOP_SPAWN_REPLY `To` field needs)
fn reply_spawn_request(
    &mut self,
    request_ref: &Ref,
    requester: &Pid,
    response: SpawnResponse,
) -> Result<(), Self::Error>;
```

The erpc host's three call sites
(`erly-erpc-host-blocking/src/host.rs:250,269,274`, plus the tokio
twin) pass `&request.from`, which they already hold. `DreamSubstrateTx`
forwards it into a widened `HostOp::SpawnReply { request_ref, requester,
response }`, and the drain fills `PendingDistSpawnReply.to` with the real
requester pid instead of the sentinel. This is the only trait-surface
change the seam-hardening requires.

> **erly agent-pool work item (do NOT edit erly from this worktree).**
> Route through `~/projects/erly/.claude/agent-pool/slot-{1..4}` per the
> erly-pool pattern. The change: add a `requester: &Pid` parameter to
> `NodeSubstrate::reply_spawn_request` in
> `erly-node-substrate/src/substrate.rs`, update the conformance harness
> (`erly-node-substrate-conformance`) and both erpc host call sites
> (`erly-erpc-host-{blocking,tokio}`), and bump the trait doc to say the
> requester is the `DOP_SPAWN_REPLY` `To`. This is a pre-1.0 erly trait
> change with no backcompat obligation. It is sequenced with the DREAM
> erpc-host chunk (C9 below) -- they land together so the seam is never
> half-widened.

### Decision 3 -- downstream host ordering (the C5+ roadmap)

erly serves nine hosts: supervisor, gen_server, pg, global, code, io,
net_kernel, erpc, file. file is CLOSED (C1-C4). pg is already served at
the **BIF layer** (`dreamvm-bif-pg` intercepts `pg:*` and calls
`PgHostHandle` over a command channel + `oneshot`; it never crosses the
mailbox-reply boundary, so it does **not** need this seam and is not in
this roadmap). The remaining seven are sequenced below by *unblocking
value per unit of seam work*, with each host's seam requirements called
out. The ordering principle: bring up the hosts that need **only the
already-built surface** first (they prove generality at near-zero
marginal cost), defer the ones that force new seam capability until the
capability they force is the next thing worth building.

**Tier 0 -- the conformance spike (gates everything below).**

- **C5 (LANDED) -- `erly-node-substrate-conformance` hook.** (Already
  named as C5 in the chunk sequence; restated here as the gate.) Wired
  `DreamSubstrateTx` into the erly conformance crate so DREAM's impl is
  held to the same behavioural contract as `erly-node-{blocking,tokio}`.
  The de-risk spike for the supervisor/gen_server host loops and the
  regression guard for every host below. No new seam capability; pure
  proof. **Gate is GREEN for C7** -- identity / reply / full pid-target
  signal tiers pass. Of the two gaps it surfaced, creation-blind
  `is_local_pid` is now RESOLVED (creation-aware classification, see the
  C5 gap note above); the remaining gap (name-target monitor DOWN object +
  noproc) is inert for the Tier 1 pure-`'$gen_call'` hosts and documented +
  pinned above.

**Tier 1 -- pure `'$gen_call'` hosts (no new seam capability).** These
are exactly `file_server_2`'s shape: a named `gen_server` that receives
`'$gen_call'` and replies via `reply_gen_call` (which the seam already
delivers into the caller's mailbox). The marginal cost of each is its
erly host crate + a drive task in `dreamvm-host-runtime` + a name
registration -- no `HostOp` change, no trait change.

- **C7 -- code host (`erly-code-host-core`). LANDED**
  (`dreamvm-host-runtime/src/code_host.rs`,
  `SupervisedCodeHost`). The supervisor + drive-task topology mirrors
  `SupervisedFileHost` exactly: a `RustProcess` whose pid `code_server`
  binds to, a tokio drive task owning the erly `CodeHost` + a
  `DreamSubstrateTx`, replies via `HostOp::Send`
  (`{code_server, Reply}` for the `{code_call, ...}` protocol) and
  `HostOp::Reply` (gen_call). It calls `is_local_pid` + `send` +
  `reply_gen_call` -- all built. Seam needs: **none new.**

  **What it serves vs the original scope note.** The erly `CodeHost` is
  the **read-only** *query* half of OTP's `code_server`:
  `get_object_code/{Module}` -> `{Module, Binary, Filename}` | `error`,
  the bare-atom `all_loaded` -> `[{Module, Filename}]`, over BOTH the
  internal `{code_call, CallerPid, Req}` protocol (the exact
  `code_server:call/1` path, `code_server.erl:160-170`) and a
  `gen_server:call` `'$gen_call'` envelope. `is_loaded` is deliberately
  no-reply over both protocols (OTP serves it as a direct ETS lookup,
  `code.erl:755` -> `code_server.erl:75-79`; the gen/code-call paths hit
  the `:373-375` catch-all). This is the `rpc:call` / peer code-query
  protocol DREAM previously had **no `code_server` process to answer** --
  the gap C7 closes.

  **The dynamic-load front door stays scheduler-side (ADR 0010
  reconciled).** The original C7 note above optimistically listed
  `code:load_binary/3` / `code:delete/1` / `code:purge/1` /
  `code:soft_purge/1` / `code:ensure_loaded` as host work. They are NOT,
  and cannot be, served by this host as built, for two compounding
  reasons: (1) erly's `CodeHost` core is read-only and explicitly defers
  dynamic loading (`erly-code-host-core.md`, "Deferred: dynamic loading /
  unloading; trigger: a consumer needing hot-load via a custom
  protocol") -- adding dynamic ops is an erly-pool change; (2) the actual
  DREAM loading machinery (parse -> `dreamvm_ir::lower` -> dispatch-table
  `register_module` -> the on_load run-loop chain, plus
  soft/hard purge) is irreducibly scheduler-thread work needing
  `&mut Scheduler` (ADR 0014: the `ProcessTable` and run loop are owned
  by-value, never off a tokio task). DREAM **already** has a complete
  dynamic-load front door: the scheduler-owned
  `Arc<Mutex<dreamvm_code_server::CodeServer>>`, reached BIF-side
  (`Scheduler::ensure_module_loaded`, the `code:*` BIFs, the boot path).
  The right design, taken: **the `CodeServer` is the authoritative
  backend; this host is the gen_server/`code_call` *query* facade**,
  reading from a `ModuleEntry` snapshot projected out of that registry.
  No second code-loading path is introduced; `load_binary`/`delete`/
  `ensure_loaded` keep their existing correct BIF-side path. Moving the
  *dynamic* surface onto the host (so meck/cover/escript hot-load could
  drive it through `gen_server:call`) is gated on (a) the erly dynamic-op
  extension and (b) the **C10 `SubstrateQuery` scheduler-callback escape
  hatch** (so the drive task can ask the scheduler to lower + register
  under `&mut` and get the result back -- the push-only `HostOp` channel
  cannot). Both are flagged, neither faked.

  **`soft_purge` / `check_process_code` -> O4d.** The erly `CodeHost`
  exposes no purge op, so C7 wires no purge path and neither regresses
  nor relies on `CodeServer::soft_purge`'s known-non-conservative
  `spawn_intent` proxy (`registry.rs` module doc). The live-frame-correct
  scan that purge depends on is **O4d** (the introspection substrate);
  when the dynamic surface eventually moves onto the host per the C10
  hatch, the purge path wires the O4d call. Until then, purge stays on
  the BIF-side `CodeServer` path with today's proxy.

  Real-`.beam` proof: `code_server_roundtrip.rs` compiles a module with
  the pinned `erlc`, serves its bytes through the host over the
  `{code_call, ...}` protocol, then parses + lowers + registers + RUNS
  the served bytes (`c7_target:answer/0 -> 42`), proving the host returns
  runnable bytecode; a second leg drives `all_loaded` through
  `reply_gen_call`.

- **C8 -- io host (`erly-io-host-core`). LANDED.** The `group_leader` /
  `standard_io` device server. The io protocol is a **plain `!` message**,
  NOT a `'$gen_call'`: peers send `{io_request, From, MRef, Request}` to
  the device pid, and the device replies with a SEND of `{io_reply, MRef,
  Status}` back to `From`. So unlike C3/C7 the reply does NOT route through
  `reply_gen_call`; it routes through `send` -> `HostOp::Send`. The host
  calls `is_local_pid(from)` + `send(target, reply)`
  (`erly-io-host-core/src/host.rs:254,260`) -- the reply target (`From`)
  is decoded from the payload, not the trait.

  - **Wiring.** `SupervisedIoHost` mirrors `SupervisedCodeHost`: a
    `RustProcess` supervisor whose `ProcessTable` pid is what `group_leader`
    resolves to (the mint-then-Register window binds the name to the
    supervisor pid, winning the race against the host's own
    `register("group_leader", _)`). The tokio drive task owns the erly
    `IoHost` + a `DreamSubstrateTx`, lifts each inbound mailbox term to a
    `SubstrateEvent::Message` (no gen_call decode), and `IoHost::handle_event`
    decodes the envelope, renders the chardata to a consumer-supplied
    `IoSink` (the device backend), and replies via `tx.send`. The sink is a
    `Box<dyn IoSink>` (wrapped in a small `BoxedSink` delegating newtype
    since `Box<dyn IoSink>` does not auto-implement `IoSink`).

  - **The Decision-2a `HostOp::Send { from }` widening (this chunk's one
    seam delta).** `HostOp::Send` now carries `from: Pid` filled with the
    host's own (group_leader) pid. The `NodeSubstrate::send(target, message)`
    trait stays correctly senderless -- the reply target lives in the
    payload's `From`, so **no erly change**. `DreamSubstrateTx` records the
    host's self-pid on its first `spawn_local` (what `IoHost::with_substrate`
    does) and stamps every `send` with it via `send_from()`. The C2 drain's
    `apply_host_send` now takes `from`: local mailbox delivery ignores it (a
    `!`'d message records no sender), and the remote arms thread it through
    `queue_host_dist_send` as the dist `From` of the wire frame, **replacing
    the node-local sentinel** the drain used before this widening (so a
    cross-node `{io_reply, ...}` names the real sending device process).

  - **prim_tty reconciliation (additive device front door).** DREAM's
    existing `io:format` output (`dreamvm-bif-erlang::io_format`) has a fast
    path (direct stdout/stderr for processes with no custom GL) and a
    best-effort "custom GL path" that sends `{io_request, From, From, ...}`
    to a custom group leader WITHOUT awaiting `{io_reply, ...}` (a documented
    divergence in that module). The `prim_tty` NIF surface is the terminal
    *device backend*, unchanged here. C8 makes this host the **device front
    door for the group_leader I/O protocol**: a process whose GL resolves to
    this device pid now has its `{io_request, ...}` decoded by the real erly
    io host and answered with a real `{io_reply, ...}`. It is ADDITIVE -- the
    BIF fast path for GL-less processes is untouched, so there are not two
    conflicting output paths (fast path = no-custom-GL shortcut; this host =
    the protocol device a custom GL routes through). Migrating the BIF
    custom-GL send to *await* this device's `{io_reply, ...}` (the
    synchronous round-trip the `io_format` doc defers) is a follow-on needing
    the BIF to trap (`BifReturn::Trap`) on the reply -- the same
    scheduler-callback shape C9/C10 sequence. C8 wires the device + records
    the migration, exactly as C7 wired the code query host alongside the
    existing ADR-0010 dynamic-load front door.

  - **Proof.** `crates/dreamvm-host-runtime/tests/io_device_roundtrip.rs`:
    a parked caller `!`s `{io_request, From, MRef, {put_chars, unicode,
    "Ahoy"}}` to the device pid against a REAL `Scheduler` + REAL erly
    `IoHost` + REAL `DreamSubstrateTx`; the test asserts the capturing
    `IoSink` rendered "Ahoy" AND `{io_reply, MRef, ok}` round-tripped into
    the caller's mailbox + unparked it.

  - Seam needs: **none new beyond Decision 2a's `HostOp::Send { from }`**.

**Tier 2 -- cluster-service hosts (force new seam capability).** These
need the seam widenings from Decision 2 and live cross-node delivery, so
they come after Tier 1 has proven the generic path and the conformance
hook guards it.

- **C9 -- erpc host (`erly-erpc-host-tokio`) + the SpawnReply
  widening. LANDED** (`dreamvm-host-runtime/src/erpc_host.rs`,
  `SupervisedErpcHost`; the widened `HostOp::SpawnReply { requester }` +
  3-arg `reply_spawn_request` + the real-requester C2 drain arm). The C-series
  closer; the tokio host variant fits the tokio drive-task topology of every
  sibling host (its substrate-neutral `handle_event` / `drain_results` runs
  against `DreamSubstrateTx`). Forces Decision 2's trait change. It handles
  `SubstrateEvent::SpawnRequest`, allocates a work-result pid via
  `local_pid` (Decision 1's shared generator matters here), runs the
  call, and replies via `reply_spawn_request` (-> `HostOp::SpawnReply`,
  -> `PendingDistSpawnReply` with the **real requester `to`**) and
  `exit(pid, {Ref, return, Result})` for the monitor-down result
  delivery (`erly-erpc-host-blocking/src/host.rs:229,256,274`). Seam
  needs: **the widened `HostOp::SpawnReply { requester }` + the erly
  `reply_spawn_request` signature change** (the paired erly-pool work
  item above). This is a cluster-path host -- it needs live cross-node
  dist delivery working (it does, the dist queues exist), so it is
  gated on a functioning two-node test, not just the local seam.

- **C10 -- global host (`erly-global-host-core`). LANDED**
  (`dreamvm-host-runtime/src/global_host.rs`, `SupervisedGlobalHost`). The
  local `global` name registry, the first host that forces the
  authoritative-read query hatch. It is a pure registry consumer:
  `register_name` / `unregister_name` / `whereis_name` / `send`, all gating on
  `is_process_alive` (OTP's `global:where/1` liveness gate,
  `global.erl:2070-2082`: a name registered to a since-dead pid reads as free)
  and `is_local_pid` for routing.

  **The `SubstrateQuery` authoritative-read hatch (the one new seam
  capability, built generically here).** The push-only `HostOp` channel
  cannot answer a host's `is_process_alive` / `whereis` for an arbitrary
  pid/name -- those need a *read* of the authoritative `ProcessTable` the
  tokio host task cannot hold (ADR 0014). So the hatch is a **request/reply
  channel, the mirror of the `HostOp` effect drain**:
  `dreamvm_node_substrate::SubstrateQuery` (`IsProcessAlive { pid, reply }` /
  `Whereis { name, reply }`) carries a `std::sync::mpsc` one-shot reply
  `Sender`. `DreamSubstrateTx::with_query` wires the Tx with a
  `Sender<SubstrateQuery>`; its `is_process_alive` / `whereis` send a query and
  **block the drive-task thread** on the reply. The scheduler holds the
  receiver (`SchedulerIo::query_rx`, exposed via
  `Scheduler::substrate_query_sender`) and answers each in a new slot-boundary
  drain `drain_substrate_queries` (ordered right after `drain_host_ops`),
  reading the table under `&mut` and filling the reply. Because the answerer
  (the scheduler thread) is distinct from the blocked host (the tokio thread),
  there is no deadlock -- the same cross-thread handshake the `HostOp` channel
  uses, just bidirectional. A push-only host (file / code / io) passes
  `query_tx: None` and keeps the snapshot path; only the global host wires the
  hatch. Proven by `dreamvm-node-substrate/tests/substrate_query.rs` (the
  hatch returns liveness/whereis the snapshot would get *wrong*) and
  `dreamvm-host-runtime/tests/global_name_server_roundtrip.rs` (the
  re-register-a-live-name `no` reply drives the `where/1` gate over the hatch
  end to end).

  **Why this host owns the gen_server-protocol decode.** Unlike the file /
  code / io hosts (which expose a `with_substrate` + `handle_event` loop),
  erly's `GlobalHost` is a pure registry *struct* with direct methods
  (`register_name` etc.). So the C10 drive task decodes the `global`
  gen_server `'$gen_call'` protocol itself (`{register, Name, Pid}` -> `yes` /
  `no`; `{unregister, Name}` -> `ok`; `{whereis_name, Name}` -> pid |
  `undefined`; `{send, Name, Msg}`), dispatches to the core (passing the
  query-wired Tx as the substrate the core consults for liveness/routing), and
  replies via `reply_gen_call`. **Deferred (documented, not faked):** erly's
  core is local-node only, so the cluster-wide distributed-lock protocol
  (`{registrar, Fun}` / `trans_all_known` / `lock_set` / name-collision
  resolution, `global.erl:1058-1075`) and the cluster-state introspection
  calls (`get_known` / `get_synced` / `sync` / high-level-trace) are NOT
  served -- they are an erly-side extension gated on the erly cluster-global
  work. An unsupported request replies `{error, not_supported}` (loud, never a
  silent drop or hang).

  **C5 GAP 2 RESOLVED (the name-target monitor DOWN object + noproc).** A
  host-driven monitor-by-name now records the registered name beside the
  monitor (`Process::name_monitors_in`, ref -> name) via the new
  `ProcessTable::monitor_by_name`, so the exit-walk delivers
  `{'DOWN', Ref, process, {Name, node()}, Reason}` (the OTP name-target
  object) rather than the resolved pid -- built as a direct mailbox message in
  the exit-walk (keeping the pid-target `Signal::Down` shape unchanged, no
  cross-crate ripple through every Down producer/consumer). An unregistered
  name takes the miss arm and the drain calls
  `ProcessTable::deliver_immediate_named_down`, which fires the synchronous
  `DOWN(noproc)` with the same `{Name, node()}` object. The C5 conformance
  battery's two held-out name-target scenarios
  (`monitor_by_unregistered_name_fires_noproc`,
  `monitor_by_registered_name_fires_down_on_target_exit`) are re-enabled in
  `dream_substrate_passes_signal_tier`, and the old
  `name_target_down_object_is_a_known_gap` test is flipped to
  `name_target_down_object_carries_name_node` (asserting the resolved
  behaviour). Seam needs: **the `SubstrateQuery` hatch + the monitor-by-name
  DOWN fix** -- both landed here.

- **C11 -- net_kernel host -- LANDED.** The connection-state query +
  `nodeup`/`nodedown` host. It consumes `SubstrateEvent::{NodeUp,
  NodeDown}` and serves a host-level `monitor_nodes` subscription.
  DREAM already runs distribution (the dist daemon, epmd, the handshake)
  outside this seam; net_kernel-as-a-host is the convergence step that
  moves the OTP `net_kernel` gen_server onto the substrate rather than
  DREAM's bespoke dist control.

  **What landed (the C11 seam delta -- nodeup/nodedown forwarding):**
  there is NO `erly-net-kernel-host-core` crate (erly's `erly-net-kernel`
  is a sans-io *codec*, not a substrate host loop), so the net_kernel
  gen_server protocol lives in the DREAM drive task (the global-host
  pattern -- the host owns its protocol decode). `SupervisedNetKernelHost`
  (`dreamvm-host-runtime/src/net_kernel_host.rs`) mirrors the global / io
  supervisors: a `RustProcess` registered as `net_kernel`, a tokio drive
  task owning a `DreamSubstrateTx` + the live-node set + the host's
  `monitor_nodes` subscribers. **The producer wiring:** the scheduler's
  `DistEvent::NodeUp`/`NodeDown` drain arm
  (`dreamvm-sched/src/run_loop/drain.rs`) now ALSO calls
  `forward_node_event_to_net_kernel` (in `helpers.rs`), which delivers a
  `{'$nodeup', Node}` / `{'$nodedown', Node, Reason}` sentinel into the
  registered `net_kernel` mailbox -- additive to (not replacing) the
  existing emulator `monitor_nodes` fan-out, and a no-op when no host is
  registered. The sentinel tags are the shared contract on the seam crate
  (`dreamvm_node_substrate::{NODEUP_FORWARD_SENTINEL,
  NODEDOWN_FORWARD_SENTINEL}`) so producer + consumer cannot drift. The
  host lifts the sentinel to a `SubstrateEvent::NodeUp`/`NodeDown`, updates
  its node set, and fans `{nodeup, Node}` / `{nodedown, Node}` to each
  host subscriber via `HostOp::Send`. Forwarding reuses the existing
  mailbox-delivery primitive (delivered under `&mut ProcessTable` at the
  existing drain arm), so it adds no new scheduler channel and stays
  ADR-0014-safe. The state-query surface `nodename` / `get_state` /
  `ticktime` / `get_net_ticktime` / `longnames` is served from host
  config. Proof: `crates/dreamvm-host-runtime/tests/net_kernel_roundtrip.rs`
  drives the real scheduler `apply_dist_events([NodeUp/NodeDown])` ->
  forward -> host -> `{nodeup/nodedown, peer}` to a real subscriber.

  `{connect, ...}` now parks a dial on the VM's connect queue and replies when
  the native distribution loop resolves it. `{new_ticktime, Current, _}`
  returns `unchanged`, which is the idempotent synchronization used by remote
  shells. **Deferred (replied `{error, not_supported}`, never faked or hung):**
  `{disconnect, Node}`, tick-time mutation, `setopts`, `getopts`, `{allow,
  Nodes}`, and the kernel-spawn calls. DREAM's existing distribution control
  owns connection lifecycle and live timers; the host must not report a change
  until that state can be updated. The
  `{nodeup, Node, Info}` / `{nodedown, Node, Info}` info-list form
  (`monitor_nodes/2` options) stays on the EMULATOR path (the scheduler's
  `apply_nodeup_to_subscribers` info fan-out) and is not re-implemented at
  the host layer -- `monitor_nodes` is an emulator feature in OTP
  (`net_kernel.erl:468`), so the host form is DREAM's additive
  substrate-side subscription, not a replacement.

**Tier 3 -- the host-loop convergence (post-Tier-1 proof).**

- **C12 -- supervisor + gen_server (the convergence payoff). LANDED as a
  convergence-VALIDATION chunk.** Scope determination (the decisive C12
  question, resolved against the erly source + OTP source):

  `supervisor` and `gen_server` are **not** `NodeSubstrate` service hosts.
  They are pure-Erlang OTP *behaviours* -- `supervisor.erl` / `gen_server.erl`
  -- that run as loaded `.beam` on DREAM's interpreter, using the
  `spawn_link` / `monitor` / `link` / `trap_exit` BIFs. DREAM already runs
  them: that is what a BEAM VM does. erly's `erly-supervisor-host-core` /
  `erly-genserver-core` host crates are a *different* thing: a Rust API for
  writing **Rust-native** supervised processes (a Rust author implements
  `impl GenServer` / supplies a `SupervisorHost` `start_fn` closure). They
  exist so that Rust SERVICE processes can be structured/supervised in Rust;
  they do not, and are not meant to, replace the pure-BEAM behaviours a user's
  `.beam` invokes.

  Critically, **there is no DREAM consumer for a Rust-native erly-supervised
  gen_server.** Every DREAM service host (file / code / io / global /
  net_kernel) is its own bespoke `SupervisedXHost` `RustProcess`; none consume
  erly's `SupervisorHost` or `GenServer`. Wiring those host crates with no
  consumer would be a single-user costume (the simplicity-stewardship
  anti-pattern: "single-user abstraction = costume"; "we might need this
  someday = reason not to extract"). Additionally, the tokio bridge
  (`erly-supervisor-host-tokio`) is bound to a concrete `erly_node_tokio::Node`
  (`with_node`, closures take `&Node`), not generic over `NodeSubstrate`; only
  the `-core` crates are substrate-generic. So even the wiring would require a
  net-new DREAM bridge with nothing to drive.

  Therefore C12 is the **validation** of the convergence claim, not new host
  wiring: the real-`.beam` proof that DREAM faithfully runs the OTP
  `supervisor` + child `gen_server` behaviours end-to-end. The proof is
  `c12_sup_gen_server_driver` (the `c12_supervisor_gen_server_convergence_end_to_end`
  test in `crates/dreamvm/src/lib.rs`): an `one_for_one` supervisor
  (`g1_supervisor_drv`) supervises a child `gen_server` (`g1_counter`) through
  a full **start -> call -> kill -> restart -> call** cycle -- `gen_server:call`
  to the child before the kill (increment x2 -> `get_count` 2), `exit(Pid, kill)`,
  the supervisor restarts it, then `gen_server:call` to the restarted child
  (`get_count` 0 = fresh init state -> increment -> `get_count` 1, with
  `Pid2 =/= Pid1`). It returns `pass`, matching OTP 29.0.1 verbatim (the same
  scenario on real `erl` returns `pass` after the expected
  child_terminated/killed SUPERVISOR REPORT). This extends the pre-existing
  `g1d_supervisor_restart_end_to_end` (restart via pid inequality only) with
  the call-across-restart legs that prove the restarted child is a *working*
  gen_server, not just a new pid.

  **The seam is for the SERVICE hosts, not the user-facing behaviours.** When
  DREAM eventually needs a *Rust-native* supervised service (an erly host that
  is itself structured as a supervised gen_server), erly's
  `erly-supervisor-host-core` / `erly-genserver-core` link directly onto
  `DreamSubstrateTx` with **no new seam capability** (Decision 5's
  generic-by-construction guarantee + C5's conformance hook already cover the
  full lifecycle surface). That revival is consumer-gated: it lands when a
  concrete Rust service needs it, with the bespoke `SupervisedXHost` shape (the
  `RustProcess`-owns-a-tokio-task topology) the natural starting point. Until
  then, faking a consumerless host would be costume, and the honest C12
  deliverable is the validation proof above.

**Roadmap summary (sequence + seam delta):**

| Chunk | Host | New seam capability | Gated on |
| --- | --- | --- | --- |
| C5 (done) | conformance hook | none | C4 (done) |
| C6 (done) | (pidgen fix, Decision 1) | shared `Arc<PidGenerator>` | C4 |
| C7 (done) | code (read-only query host) | none | C5 |
| C8 (done) | io (group_leader device) | `HostOp::Send { from }` (Decision 2a) -- LANDED | C5 |
| C9 | erpc | `reply_spawn_request(requester)` (Decision 2b, erly) | C5 + 2-node test |
| C10 (done) | global | `SubstrateQuery` hatch + name-target monitor DOWN (C5 gap) -- LANDED | C5 |
| C11 (done) | net_kernel | `NodeUp`/`NodeDown` forwarding -- LANDED | C10 |
| C12 (done) | supervisor + gen_server (validation -- not a host; pure-BEAM behaviours) | none | C5, C7, C8 |

C6 (pidgen) is independent of the conformance hook and can land in
parallel with C5. C7/C8 prove generality at zero seam cost. C9-C11 each
build exactly one new seam capability. C12 is the convergence payoff -- which
the scope determination resolved to a real-`.beam` VALIDATION proof (the OTP
`supervisor`/`gen_server` behaviours run faithfully on DREAM as loaded `.beam`),
not consumerless host wiring; the seam is for the SERVICE hosts. pg
stays at the BIF layer and is not in this roadmap.

**C5 follow-on gaps:** the conformance run surfaced two divergences, both now
RESOLVED. (1) The **name-target monitor DOWN object + noproc** gap was closed
by **C10** (global). Rather than widen `HostOp::Monitor`'s wire shape, the fix
records the registered name on the target (`Process::name_monitors_in`) via
`ProcessTable::monitor_by_name` so the exit-walk delivers the `{Name, node()}`
object as a direct mailbox message, and an unregistered name fires the
synchronous `DOWN(noproc)` via `ProcessTable::deliver_immediate_named_down`.
The `*_is_a_known_gap` test flipped to assert the resolved behaviour and the
battery's two name-target scenarios are re-enabled. (2) The **creation-blind
`is_local_pid`** gap was resolved earlier by threading the node creation into
`PidGenerator` + the Tx comparison (see the C5 gap note above).
