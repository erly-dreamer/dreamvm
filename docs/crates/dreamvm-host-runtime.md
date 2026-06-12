# dreamvm-host-runtime

Status: ready
Milestone: v0.5 (C6; C7 wires enable_peer_broadcast + the REG_SEND bridge)
Layer: 8 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The adapter that runs `erly-pg-host-tokio`'s host-side pg scope server as a
tokio task supervised by a DREAM Rust process. This is "pg integration Option
A" from the v0.5 plan: rather than teaching the interpreter to host a pg scope
in pure BEAM, DREAM owns a real tokio task (the pg host) and supervises it
through a `dreamvm-rust-process` so its lifecycle is tied to a DREAM process
(restart, link, monitor, shutdown) exactly like any other supervised child.

`dreamvm-bif-pg` (layer 8) consumes this crate: at v0.4 the pg BIFs are
client-only (read-only RPC to a remote C BEAM pg host); v0.5 makes DREAM a real
pg host, and the host-side scope server plus its cross-node peer-broadcast wiring
(chunk C7, built on the ERLY-1 peer-broadcast work in `erly-pg-host-tokio`) live
behind this adapter. The host runtime is the seam between the async erly host
task and DREAM's synchronous process/scheduler world.

### Layer decision (8) and reasoning

The layer is constrained from both directions:

- **Lower bound (its dependencies):** it depends on `dreamvm-rust-process` and
  `dreamvm-sched` (both layer 7) to own and supervise the host task, plus
  `erly-pg-host-tokio` (an erly crate, below the DREAM graph). Dependencies are
  downward, so this crate must sit at layer >= 7.
- **Upper bound (its consumer):** `dreamvm-bif-pg` is at layer 8 and consumes
  this crate. A consumer cannot depend upward, so this crate must sit at layer
  <= 8.

That bounds it to layer 7 or layer 8. Layer 8 is the correct choice and is
**not ambiguous**: it places `dreamvm-host-runtime` alongside the other
distribution-tier crates (`dreamvm-distribution`, `dreamvm-jit-cranelift`,
`dreamvm-bif-pg` are all layer 8), depends cleanly downward on the layer-7
process/scheduler crates, and lets `dreamvm-bif-pg` (8) consume it as a
same-layer dependency (the same-layer DAG is allowed per the erly-equivalent
rule, ADR 0001). Layer 9 is explicitly wrong: `dreamvm-bif-pg` (8) would then
have to depend upward on a layer-9 crate, a layer violation. Layer 7 would also
satisfy the bounds, but layer 8 keeps it grouped with the cross-node/
distribution adapter tier it belongs to conceptually, and reserves layer 7 for
the core runtime + process/scheduler crates rather than network-host adapters.

So: **layer 8, unambiguous.** (The plan's "8/9" note reflected pre-analysis
uncertainty; the consumer at 8 forecloses 9.)

Option B (a generic `erly-host-trait`-based adapter) is revisited only if
`erly-host-trait` lands; until then Option A (concrete `erly-pg-host-tokio`
wrapper) is the shape.

## Scope

- Spawn `erly-pg-host-tokio`'s host scope server as a tokio task on DREAM's
  runtime.
- Supervise that task via a `dreamvm-rust-process`: the host task's lifecycle
  (start, link/monitor, shutdown, restart-on-crash) is owned by a DREAM process
  so it participates in DREAM supervision semantics.
- Bridge between the async host task and the synchronous BIF/scheduler world
  (the `block_on` / channel seam, mirroring `dreamvm-bif-pg`'s `PgScope`
  bridge but on the host side).
- Provide the handle that `dreamvm-bif-pg` (C7) uses to wire the host-side pg
  scope server, local pg BIFs (`join/3`, `leave/3`, `monitor_scope/1`,
  `monitor/2`, `demonitor/2`), and the cross-node peer-broadcast fan-out
  (consuming ERLY-1's sync protocol in `erly-pg-host-tokio`).
- Lifecycle integration with `dreamvm-node`'s peer pool (C3) and nodedown
  fan-out (C4) so peer connect/disconnect drives the host's remote-view sync.

## Out of scope

### Out of domain

- **The pg wire protocol and sync state machine.** Lives in `erly-pg` (codec)
  and `erly-pg-host-tokio` (host membership + the ERLY-1 cross-node sync). This
  crate adapts and supervises that host; it does not implement pg semantics.
- **The pg BIF surface.** `dreamvm-bif-pg` owns `join`/`leave`/`monitor`/
  `which_groups`/`get_members`; this crate provides the host handle those BIFs
  drive (C7).
- **Distribution transport / EPMD / handshake.** `dreamvm-distribution` and
  `dreamvm-node` own the peer connections; this crate consumes the peer
  connect/disconnect events.

### Deferred (with engineering reason)

- **Generic host-trait adapter (Option B).** Engineering reason: a generic
  `erly-host-trait`-based adapter only earns its abstraction once a second host
  consumer exists; with pg as the sole host this milestone, a generic trait
  would be a single-user abstraction (a "costume" per simplicity.md). Revisit
  when a second `erly-*-host-tokio` needs the same supervision wrapper.
  **The second consumer is now named: the `file_server_2` host** (Chain A; see
  the decided seam below). When that lands, the supervision shape (tokio task +
  `RustProcess` lifecycle + async<->sync mpsc/oneshot bridge) is shared between
  pg and file; whether that justifies extracting a generic trait or stays two
  concrete adapters is a judgment to make *at* the file-host chunk, not before.

### `file_server_2` host seam -- DECIDED (2026-06-12)

The `erly-file-host` open question (plan.md) is settled. The erly
`FileHost` (`erly-file-host-core`, ADR-0034 substrate-generic over
`NodeSubstrate`) and DREAM's K1 async-BIF trap/resume convention do
**not** conflict; they meet at two different boundaries:

- **Host-loop side (this crate).** erly's `FileHost` is a
  driver-supplied-waiting host: its drive loop is
  `host.mailbox().recv().await` then `host.handle_event(&mut sub, ev)`
  (`erly-file-host-tokio::handle_mailbox_event`). That loop runs inside a
  tokio task supervised by a DREAM `RustProcess`, registered as the
  `file_server_2` named process -- the **exact pg-host pattern this crate
  already implements** (`task::run` + `SupervisedPgHost`). DREAM
  implements `NodeSubstrate` once (already done here for pg via
  `erly-node-tokio`'s Mode-A node) and the file host wires in for free.
  Inbound `'$gen_call'` envelopes arrive on the host's `AsyncMailbox`;
  the host serves them against a sandbox `FileRoot` via `std::fs` and
  replies via `NodeSubstrate::reply_gen_call`. erly does **not** expose a
  future-shaped surface DREAM `Trap`s on, and it does not need to: the
  host loop owns its own waiting.

- **Caller side (interp + sched, unchanged).** A BEAM process executing
  `gen_server:call(file_server_2, {open, Name, Modes})` blocks on the
  *reply message*, which is ordinary mailbox-receive scheduling -- it
  parks on `receive` like any `gen_server:call`, **not** on a
  `BifReturn::Trap`. The trap/resume model is for a BIF body that owns an
  in-flight future (socket recv, pg query); `file_server_2` is a
  registered gen_server, so its concurrency is the process model's, not a
  trap's. No new trap future is introduced for the registered-process
  path.

So the adapter is: **this crate (`dreamvm-host-runtime`) grows a
`SupervisedFileHost` alongside `SupervisedPgHost`** -- same tokio-task +
`RustProcess` + async<->sync bridge. The pure `prim_file:*` BIFs in
`dreamvm-bif-file` (whole-file read/write, stat) keep their existing
direct-`fs_ops` path (no registered process needed); `file:open/2` and the
Pid-device streaming surface route through the registered `file_server_2`
process once it boots under the kernel supervisor (Chain A). Long-running
positioned/streaming I/O *inside* the host still offloads to the tokio
blocking pool exactly as the current `dreamvm-bif-file` streaming ops do
(`BifReturn::Trap` on the calling slot), so a slow `pread` does not wedge
the host task. erly-boundary doctrine holds: erly owns the host loop and
file semantics; DREAM owns only the supervision + substrate wiring.
- **Host-task overload protection / backpressure tuning.** Engineering reason:
  the acceptance workload (counter + PubSub + Presence, DB-free) does not push
  the pg host into overload; a backpressure policy with no load to validate it
  against would be untested. Folds into the v0.6 cluster-ops hardening pass.

## Dependencies (v0.5)

- `dreamvm-term` (workspace, layer 4) -- `Term`, the `RustProcess::handle_message`
  signature surface on `SupervisedPgHost`.
- `dreamvm-rust-process` (workspace, layer 7) -- the supervising DREAM process
  (`RustProcess` impl; `spawn_rust_process` registers it in the `ProcessTable`).
- `dreamvm-atom-table` (workspace, layer 5) -- the VM's shared `AtomTable`, held
  by `SupervisedPgHost` so `handle_message` resolves the inbound REG_SEND DREAM
  term against the same interned atoms the coordinator's router used.
- `dreamvm-distribution` (workspace, layer 8) -- `term_conv::dream_to_etf`, the
  DREAM-term -> `erly_etf::Term` conversion `SupervisedPgHost::handle_message`
  runs before feeding an inbound REG_SEND into the host's peer-broadcast state
  machine. Same-layer edge (both at layer 8), no cycle.
- `erly-pg-host-tokio` (workspace) -- the host scope server being adapted, plus
  the erly types its API speaks: `erly-node-tokio` (`Node`, `AsyncMailbox`,
  `MailboxEvent`), `erly-etf` (`Term`), `erly-symbols` (`Pid` / `Ref` / `Atom`).
- `tokio` (workspace) -- runtime handle (`block_on` for query replies, `spawn`
  for the host task) + channels for the async<->sync bridge.
- `thiserror` (workspace) -- the `HostRuntimeError` enum.

### Reconciliation vs the S0 dep list

The S0 scope listed `dreamvm-error` and `dreamvm-sched` as deps; the C6
implementation drops both, per the simplicity discipline (no deps we do not
use):

- `dreamvm-error` (`Exception`) is not used: errors at this seam are the
  crate-local `HostRuntimeError` (the host is a supervision/bridge adapter, not
  an interpreter surface that raises `Exception`). Conversion to a BEAM
  exception, if any, is C7's job at the BIF boundary.
- `dreamvm-sched` is not used: the bridge is a `std::sync::mpsc` the scheduler
  *drains* (`PgHostEvents::drain`), so the dependency edge runs scheduler ->
  host-runtime (downward, the consumer side), not host-runtime -> sched. A
  host-runtime -> sched edge would be a needless coupling and would not change
  the layer (both at the consumer's reach). The scheduler holds the
  `PgHostEvents` and drains it; this crate exposes the receiver and never names
  `dreamvm-sched`.

`erly-node-tokio` / `erly-etf` / `erly-symbols` are added as explicit deps: they
appear in `erly-pg-host-tokio`'s public API (`Node`, `Term`, `Pid`/`Ref`/`Atom`)
that the handle/task surfaces speak, so they are direct, not transitive-only.

## Definition of done

- [x] `erly-pg-host-tokio` host scope server runs as a supervised tokio task
      (`PgHostHandle::spawn` builds a Mode-A `Node` + `PgHost` and spawns
      `task::run` onto the runtime).
- [x] Host-task lifecycle owned by a `dreamvm-rust-process`
      (`SupervisedPgHost`: a `RustProcess` whose `Drop` sends `Shutdown`, tying
      the task's lifetime to the DREAM process -- start via `spawn_rust_process`,
      shutdown on exit; restart-on-crash is the standard `dreamvm-process`
      respawn of the supervising process, which re-runs `spawn`).
- [x] Async-host <-> sync-BIF bridge implemented (commands in over a
      `tokio::sync::mpsc` + per-call `oneshot` reply the handle `block_on`s;
      events out over a `std::sync::mpsc` the scheduler drains, modelled on A7's
      `dreamvm_resources::socket_delivery`).
- [x] Handle surface consumed by `dreamvm-bif-pg` C7 (host scope + local BIFs:
      `join` / `leave` / `monitor_scope` / `monitor` / `demonitor` /
      `get_members` / `which_groups` / `get_local_members`; peer-broadcast via
      `peer_connected` / `peer_disconnected`).
- [x] **(H1) `join` / `leave` take `Vec<ErlPid>` and delegate to
      `PgHost::join_many` / `leave_many`** (OTP-atomic list semantics: validate
      locality for all pids before mutating; `not_joined` only when none were
      members). A non-local pid surfaces as the typed
      `HostRuntimeError::PidNotLocal { pid }` -- the task identifies the first
      non-local pid via the node identity (erly's `PgHostError::PidNotLocal`
      carries none) so the pg BIF builds OTP's `error:{nolocal, Pid}` without
      string-matching a flattened message (the Z3-flagged smell).
- [x] Peer connect/disconnect receive-end wiring: `peer_connected` ->
      `PgHost::handle_peer_connected`, `peer_disconnected` ->
      `PgHost::handle_peer_disconnected`, as handle entry points the node
      coordinator (C3 pool / C4 nodedown) calls. (C6 shipped this seam.)
- [x] **Remote-view sync over REG_SEND wired (C7).** C7 adds
      `PgHostHandle::enable_peer_broadcast` (flips the host into peer-broadcast
      mode + registers the scope name on the host's erly node) and
      `PgHostHandle::peer_message` (an inbound protocol term ->
      `PgHost::handle_peer_message`). `SupervisedPgHost::handle_message`
      converts an inbound REG_SEND DREAM term (delivered by
      `dreamvm_distribution::router` to the scope-name-registered host process)
      to ETF and forwards it via `peer_message`. The outbound leg is
      `DreamNode::send_pg_protocol` / `broadcast` (REG_SEND to the scope name on
      a peer); the L9 coordinator owns the optional `PgHostHandle` and drives
      `peer_connected` on dial/accept + `peer_disconnected` on nodedown.
- [x] **Self-initiated outbound capture wired (ERLY-4) -- convergence closed.**
      The host's *self-initiated* sends (its `on_discover` `local_data` reply,
      the mutual discover-back, the `broadcast_update` join/leave fan-out, the
      discover-on-connect probe) are produced inside the host's Mode-A erly node,
      which has no peer transport, so erly previously dropped them silently. The
      host task now calls `Node::enable_outbound_capture` and, each service
      cycle, drains `Node::drain_captured_outbound` (the new erly seam),
      forwarding each captured send as a [`PgOutbound`] over a `std::sync::mpsc`
      (the outbound twin of [`PgHostEvents`], surfaced as [`PgOutboundEvents`]).
      The L9 coordinator drains that receiver in its drive paths and re-emits
      each as a REG_SEND to the scope name on the peer. This closes the
      cross-node convergence loop that C7 could not prove: two live DREAM nodes
      now learn each other's pg members over the wire
      (`dreamvm-node/tests/pg_cross_node_convergence.rs`, the load-bearing
      two-node test).
- [x] Depends on ERLY-1 (peer-broadcast in `erly-pg-host-tokio`) and C3
      (multi-peer pool); sequenced after both.
- [x] All workspace gates green (fmt, clippy, build, test, check-layers).
- [x] Scope doc flipped to `Status: ready` with the ADR-0005 release-readiness
      walk clean.

## Command contract: queries vs best-effort controls

`PgHostHandle` exposes two distinct kinds of command, and they make different
promises about what their return value means.

- **Query methods** (`join`, `leave`, `monitor_scope`, `monitor`, `demonitor`,
  `get_members`, `get_local_members`, `which_groups`) carry a `oneshot` reply
  the handle `block_on`s. Their `Ok`/`Err` *is* the host-side outcome: a
  `PgHostError` (e.g. a non-local pid) surfaces as the typed
  `HostRuntimeError` the BIF turns into the OTP exception. These are the paths
  whose result the caller must inspect.

- **Peer-control methods** (`enable_peer_broadcast`, `peer_message`,
  `peer_connected`, `peer_disconnected`) are **best-effort fire-and-forget**.
  They only enqueue a `HostCommand`; there is no reply path. The
  `Result<(), HostRuntimeError>` they return signals *one* thing -- whether the
  command channel was still open (`Ok`) or the host task is gone
  (`Err(HostGone)`). It does **not** report host-side success. Once the command
  crosses into the task, any host-side error is intentionally dropped and the
  host degrades to a safe local-only state:
  - `enable_peer_broadcast`: a failed scope-name register (e.g. a duplicate)
    leaves the host local-only rather than crashing the task.
  - `peer_message`: a non-protocol or undecodable inbound term is dropped. This
    matches OTP's `data_publisher` catch-all `handle_info/2`, which returns
    `{noreply, State}` for an unrecognised message rather than crashing the
    scope `gen_server` (`lib/kernel/src/data_publisher.erl`).
  - `peer_connected` / `peer_disconnected`: a malformed node name is ignored;
    the underlying `handle_event(NodeUp)` / `handle_peer_disconnected` are the
    `{nodeup, Node}` / `{nodedown, Node}` info messages OTP's pg services as
    casts with no reply (`lib/kernel/src/pg.erl`).

  This is deliberate: these four entry points model OTP info/cast messages, not
  `gen_server:call`s, so adding a reply path would diverge from the semantics
  they mirror. The production coordinator call sites in `dreamvm-node` discard
  the result (`let _ = host.peer_connected(...)`) precisely because the only
  actionable error is `HostGone`, which the supervising process already owns.

## C4 nodedown wiring seam (for C4 / C7)

C6 is built off the C3 multi-peer pool; C4 (concurrent nodedown drive) may land
concurrently. The host-runtime cannot depend on `dreamvm-node` (layer 9, above
this crate at 8), so the wiring direction is L9 -> L8: the node coordinator (or
C7's BIF glue) calls `PgHostHandle::peer_connected` /
`peer_disconnected(node_name)` from its peer-connect / nodedown path. C3 exposes
the peer-event surface (`DreamNode::poll_all`'s `closed` collection is the C4
hook point); C4 / C7 thread each `closed` node name into
`peer_disconnected(...)`. The handle takes a plain node-name `&str`, so it is
agnostic to whether C4 has merged: the caller (coordinator) owns the
`PeerConnection` -> name extraction. This crate ships and tests the receiving
end (the commands reach the host and drive the remote-view sync) and leaves the
L9 call sites to C4 / C7.

## Monitor DOWN forwarding (member departure)

Member-pid departure is handled *inside* the host task, not via DREAM-side DOWN
plumbing: `PgHost::ensure_monitored` monitors each joined member via the host's
own erly `Node`, and a member's exit fires a `MailboxEvent::MonitorDown` the
task services (auto-removing the member + notifying subscribers). So no
DREAM-supervisor -> host-task DOWN forwarding is required for member removal.
The one remaining wire is delivering harvested `HostEvent` notifications into
DREAM subscriber mailboxes: C7 drains `PgHostEvents` each scheduler slot,
converts each `HostEvent.notification` (an `erly_etf::Term`) to a DREAM term,
and enqueues it to `HostEvent.subscriber`'s mailbox.

## Resolved questions

- **Single host process vs one per pg scope** (confirmed during C6): one host
  process owns one scope task. `PgHostHandle::spawn` takes the `scope` atom and
  spawns one task / one `PgHost` / one erly `Node` per call, supervised by one
  `SupervisedPgHost`. The acceptance workload (Phoenix.PubSub + Presence on the
  default `pg` scope) needs exactly one scope; multi-scope (Phoenix.PubSub
  shards) would be N independent `spawn` calls, each its own supervised process,
  with no shared state to coordinate -- so the single-scope shape generalises
  cleanly without a multi-scope abstraction here (which would be a single-user
  costume today, per simplicity.md).
- **Where the host's erly `Node` comes from** (decided during C6): the host task
  builds its *own* Mode-A erly `Node` (`Node::new`: no listener, no EPMD) under
  the DREAM node's name. `PgHost` is built on `erly_node_tokio::Node` (member
  monitoring, subscriber-notification delivery, peer protocol sends), and the
  DREAM coordinator (`dreamvm-node`) wraps `dreamvm-distribution` for the *wire*
  transport rather than exposing an `erly-node-tokio::Node`. The host node's
  identity matches the DREAM node's name so the local DREAM member pids the BIFs
  hand in pass `PgHost`'s `ensure_local` check (`pid.node() == node.name()`).
  The host node uses creation 1 (not the `nonode@nohost` / 0 boot sentinel), so
  the host pid + member pids that ride the wire in captured outbound sends
  (ERLY-4) pass through the coordinator's C4c encode-time resolver untouched --
  the latent "host name diverges from the coordinator's registered identity"
  footgun is the same one C4c's `PidGenerator` resolution owns (see
  `docs/crates/dreamvm-node.md` "Added at v0.5 C4c").
