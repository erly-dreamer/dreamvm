# erly-node-tokio

**Status**: ready (v0.1)

**Layer**: 7 (composes erly-symbols L1, erly-erldist L4,
erly-erldist-tokio L5)

**Tier**: node tier (async)

## Scope

Tokio async BEAM distribution node. The async counterpart to
`erly-node-blocking`, per ADR 0028. Ownership model:
`Arc<tokio::sync::Mutex<NodeCore>>` making `Node` `Send + Sync +
Clone`. Per-peer state machines run in dedicated tokio tasks;
the core mutex is held briefly for routing and registration, never
across `poll().await`.

### v0.1: Mode A/B/C connection substrate

v0.1 ships the async node connection substrate: Mode A outbound,
Mode B inbound without EPMD (test / externally-managed
registration), and Mode C EPMD registration with an inbound accept
loop.

**In scope for v0.1**:

- `Node::new(NodeConfig)` -- builds a Mode-A async node.
- `Node::start(NodeConfig)`: builds a Mode-C node, binds a
  listener, registers with EPMD, and accepts inbound peers in a
  background task.
- `Node::start_no_epmd(NodeConfig)`: hidden test helper for Mode B,
  binds a listener and accepts inbound peers without EPMD.
- `NodeConfig::default()` supplies structural defaults only; callers must set
  `cookie` explicitly before constructing a node.
- `NodeConfig::outbound_queue_capacity: usize` bounds each connected peer's
  pending distribution messages. The default is 64; zero is invalid.
- `NodeConfig::spawn_defer_timeout: Option<Duration>` bounds retained inbound
  spawn-request reply state when configured. Stale requests are refused with
  `system_limit`; `None` preserves OTP's unanswered-request behavior.
- `Node::connect_to(peer)` -- EPMD lookup + async dist handshake +
  spawned per-peer drive task. Returns a `NodePeerHandle`.
- `Node::connect_to_addr(peer, addr)` -- direct address variant
  (bypasses EPMD; used in tests).
- `Node::start_rpc(peer)` allocates a real local pid and mailbox, then
  returns `(Rpc, NodeClientAdapter, Pid, AsyncMailbox)` over the existing
  peer connection.
- `Node::start_<family>_tokio(peer)` starts any owned-adapter tokio
  capability client over the existing peer connection and returns
  `(Client, Pid, AsyncMailbox)`. The shipped families are app-runtime,
  anchor, cluster, code, cover, cprof, eprof, file, fprof, global,
  instrument, msacc, net-kernel, persistent-term, pg, port-info,
  process-info, supervisor, sys, system-info, and trace.
- `Node::local_pid()` / `Node::local_ref()` -- identity allocation.
- `Node::is_local_pid(pid)` -- creation-aware locality check (node atom
  AND creation must match). `Node::is_process_alive(pid)` -- erly's
  analog of OTP `is_process_alive/1`: local pid alive iff it has a
  subscribed mailbox, remote pid alive by convention.
- `Node::register_name()` / `Node::unregister_name()` /
  `Node::whereis()` / `Node::registered_names()` -- name registry.
- `Node::subscribe(pid)` / `Node::subscribe_with_options(pid, opts)` --
  async mailbox subscribe. Returns `AsyncMailbox` with
  `recv().await` and `try_recv()`.
- `Node::spawn_local(opts)` -- allocate pid + subscribe mailbox
  atomically.
- `Node::spawn_local_named(name, opts)` -- allocate pid + subscribe +
  register name atomically.
- `Node::send(target, msg)` -- fire-and-forget send to local pid,
  local name, remote pid, or remote registered name. Remote-pid
  sends use `DOP_SEND_SENDER` when the peer negotiated
  `DFLAG_SEND_SENDER`, and fall back to legacy `DOP_SEND` otherwise.
- `Node::reply_gen_call(envelope, reply)` -- reply to a decoded
  `'$gen_call'` message. Legacy mref replies follow the same
  `DFLAG_SEND_SENDER` envelope selection as ordinary pid sends.
  Alias-routed replies route by the nested alias reference while echoing the
  complete received tag, including `gen_server:multi_call/4`'s outer monitor
  reference.
- Structured inbound decode: `'$gen_call'` and `{system, ...}` messages
  addressed to a subscribed local pid are decoded at the dist boundary into
  `MailboxEvent::GenCall { envelope }` / `MailboxEvent::SysCall { from_pid,
  tag, message }` before mailbox delivery (mirroring `erly-node-blocking`);
  unsubscribed pids fall through to a raw `MailboxEvent::Message`. The shared
  decode helpers live in `erly-node-substrate`.
- Inbound exit-signal routing: all six Exit and MonitorPExit opcodes are
  routed. `Exit` (op 3), `Exit2` (op 8), `PayloadExit` (op 24),
  `PayloadExit2` (op 26) all dispatch via `deliver_inbound_exit` (the
  OTP uniform exit-signal rule). `MonitorPExit` (op 21) and
  `PayloadMonitorPExit` (op 28) dispatch via `deliver_inbound_monitor_down`.
  `DFLAG_EXIT_PAYLOAD` is set by default, so a default-configured OTP
  peer exclusively uses the Payload variants (ops 24 / 26 / 28); the
  plain variants (ops 3 / 8 / 21) cover non-default or older peers.
- Inbound `LINK` (op 1): if `to` is alive, records to the `LinkRegistry`
  (`record_inbound_link`). If `to` is dead (not subscribed), sends an
  immediate noproc EXIT back via the peer sender and records nothing.
  Matches `dist.c:2244-2271`, whose `erts_dsig_send_exit` reply is
  dflag-aware (`dist.c:1771-1784`): `DOP_PAYLOAD_EXIT { from: to, to:
  from }` with `noproc` on the message payload when the peer
  negotiated `DFLAG_EXIT_PAYLOAD`, `DOP_EXIT { from: to, to: from,
  reason: noproc }` otherwise. See also `docs/by-design.md` "Inbound
  Link to dead local pid".
- Inbound `UNLINK_ID` (op 35) removes the link and sends back the `UNLINK_ID_ACK`.
- Inbound `GROUP_LEADER` (op 7) surfaces as
  `NodeEvent::IncomingGroupLeader { from, to }` so the caller can update
  its own process state. erly-node-tokio does not maintain internal
  per-process group-leader state.
- Inbound `MONITOR_P` (op 19) records the entry in the monitor registry
  (`record_inbound_monitor` / `record_inbound_named_monitor`). Pid targets are
  indexed directly; Name targets are resolved via `named_processes.whereis` and
  indexed by the resolved pid in a secondary `inbound_named_by_pid` map so
  `fire_monitor_down_for_pid` fires on that pid's death. An unresolvable Name
  target sends an immediate `noproc` `MonitorPExit` / `PayloadMonitorPExit`
  back to the peer and records nothing. `DemonitorP` (op 20) removes the entry
  via `remove_inbound_monitor`.
- `monitor` / `monitor_named` across a peer this core has not connected to:
  an immediate `noconnection` DOWN to the caller, and nothing recorded.
  Nothing here connects on demand, and `on_peer_disconnect` is the only thing
  that turns a recorded remote monitor into `noconnection` -- so a row
  recorded for a peer that never connected can never fire, and the caller
  waits on the ref forever. OTP answers on the spot: `monitor/2`'s
  `remote_process:` label runs `erts_dsig_prepare`, and on
  `ERTS_DSIG_PREP_NOT_ALIVE` / `ERTS_DSIG_PREP_NOT_CONNECTED` calls
  `erts_monitor_set_dead_dist` then `erts_proc_sig_send_monitor_down(NULL,
  id, &mdp->u.target, am_noconnection)`. The `{Name, Node}` tuple form
  reaches the same label. The DOWN object for the named form carries the
  *target* node, not this one. Mirrors `erly-node-blocking`.
- Outbound EXIT on local pid death: `propagate_links_on_death` sends the
  EXIT family signal to the peer for each remote linked pid, honouring the
  negotiated flag (`PayloadExit` op 24 when `DFlag::ExitPayload` is set,
  otherwise plain `Exit` op 3). Mirrors `erly-node-blocking`'s
  `propagate_exit_from_kill` remote branch.
- Outbound EXIT2 (`exit/2` to a remote pid): `NodeCore::exit` sends the
  EXIT2 family signal, honouring the negotiated flag (`PayloadExit2` op 26
  when `DFlag::ExitPayload` is set, otherwise plain `Exit2` op 8). Mirrors
  `erly-node-blocking::NodeCore::exit` and OTP `erts_dsig_send_exit2`
  (`dist.c:1786-1802`).
- `From<MailboxEvent> for SubstrateEvent` (`substrate_event.rs`) -- the
  driver-supplied bridge lifting a drained `MailboxEvent` into the
  substrate-neutral `SubstrateEvent` a generic host consumes. `Killed` maps to
  `Exit` (OTP's kill signal is the same `{'EXIT', From, Reason}` 3-tuple);
  peer lifecycle is delivered on the separate `NodeEvent` stream, not the
  mailbox, so there are no `NodeUp` / `NodeDown` arms.
- `Node::monitor(from, target)`: allocates ref, sends `MonitorP`
  to the remote peer for a remote pid target, and records in the
  monitor registry. A saturated remote queue returns
  `NodeError::OutboundQueueFull` before monitor state is recorded.
  A target that does not exist -- a local pid this node has no trace of,
  or an unregistered name -- fires an immediate `noproc` DOWN and
  records nothing. OTP's `monitor/2` BIF (`bif.c`, the `monitor` static
  function) routes both shapes through its `local_process:` label: it
  creates the monitor, tries to install it at the target with
  `erts_proc_sig_send_monitor`, and on failure calls
  `erts_proc_sig_send_monitor_down(NULL, id, &mdp->u.target, am_noproc)`;
  the named form arrives there via `erts_whereis_name_to_id` returning
  `undefined`. OTP's origin-side entry is torn down when the caller
  processes the DOWN, so "record nothing" is the same observable end
  state. A watcher with no subscribed mailbox drops the DOWN -- it can
  observe nothing.

  The liveness predicate for the pid case is `NodeCore::knows_local_pid`
  (mailbox subscription, client route, link registry, or monitor
  registry), not the narrower `is_process_alive` (mailbox or client
  route). A host-spawned pid accepted for a `SPAWN_REQUEST` carries no
  mailbox but is a real process, and giving it a fabricated `noproc`
  would be worse than the stranded row this closes. What keeps such a
  pid visible is the accept-time bookkeeping in `send_spawn_reply`: the
  monitor when the request carried `monitor`, and the link when it
  carried `link`. OTP records the link on the spawning side too --
  `erts_parse_spawn_opts` turns the option into `SPO_LINK`
  (`erl_process.c:12256-12259`) and `erl_create_process`'s `SPO_LINK`
  branch (`erl_process.c:13061-13069`) inserts a
  `ERTS_LNK_TYPE_DIST_PROC` link to the requester before the reply goes
  out with `ERTS_DIST_SPAWN_FLAG_LINK` (`erl_process.c:13100-13106`). A
  pid cannot die between the check and the record: `monitor` runs under
  the `NodeCore` mutex for its whole body, so no exit, peer event, or
  teardown can interleave.

  A pid carrying this node's name with a *different* creation -- one
  issued by a previous incarnation of this node -- takes the same
  immediate-`noproc` path. `is_local_pid` compares node atom AND
  creation, so such a pid is not local; without the special case it
  would fall to the remote branch, where our own name is never a
  connected peer, `send_to_peer_if_connected` is a silent `Ok`, and the
  recorded row could never fire. OTP reaches the same end state through
  a separate branch (`bif.c:802-816`: an external pid whose dist entry
  is `erts_this_dist_entry` gets
  `erts_proc_sig_send_monitor_down(..., am_noproc)` with no wire
  traffic). Note `is_process_alive` does *not* follow suit: it keeps the
  remote convention and reports such a pid alive, because liveness of a
  non-local pid is the owning node's business.

  Caller-visible consequence: a bare `Node::local_pid()` identity is not a
  process. Minting one and monitoring it without `spawn_local`-ing or
  linking it now yields `noproc` rather than a silent unfireable monitor. A
  host whose children are real node processes is unaffected; a host that
  hands out identities for entities the node does not manage has to say so
  by giving them a mailbox or a link.
- `Node::take_pending_events()` -- drain caller-facing lifecycle
  events (`PeerConnected`, `PeerDisconnected`,
  `InboundHandshakeFailed`).
- `Node::peers()` / `Node::peer_count()` -- connected peer info.
- `Node::enable_outbound_capture()` / `Node::drain_captured_outbound()`
  -- the Mode-A caller-transport seam. With capture enabled, a remote
  `send` that finds no live peer sender is queued as a `CapturedSend`
  (`ToPid` / `ToName`) instead of dropped, so a caller running its own
  distribution transport underneath a Mode-A node (e.g. a BYO-substrate runtime hosting an
  `erly-pg-host-tokio` `PgHost`) can re-emit the host's self-initiated
  `discover` / `local_data` / `update` sends over that transport. Opt-in
  and inert on Mode B/C (it only intercepts the no-peer path). See
  `outbound_capture.rs`.
- `Node::listen_addr()`: bound listener address for Mode B/C
  nodes.
- `Node::substrate()` (async) -- awaits the `Arc<Mutex<NodeCore>>`
  lock and returns a `NodeSubstrateGuard<'_>`, the `NodeSubstrate`
  entry point. The caller awaits the lock once in its drive loop,
  then calls the sync trait ops on the guard. All waiting stays in
  the driver; no trait method is async.
- `Node::reply_spawn_request(ref_, response)` -- answer a stashed
  inbound `SPAWN_REQUEST` by ref; async wrapper over the guard method.
  On accept, the node records what the original request asked for,
  mirroring OTP's `erl_create_process`: a monitor from the requester
  keyed by the spawn `request_id` when the request carried `monitor`
  (`erl_process.c:13071-13082`), and a link between the requester and
  the accepted pid when it carried `link`
  (`erl_process.c:13061-13069`). Both are independent;
  `spawn_opt(N, M, F, A, [link, monitor])` establishes both, and the
  requester then observes an EXIT signal and a DOWN. These entries are
  also the node's only trace of an accepted pid that never subscribes a
  mailbox -- see the `knows_local_pid` note under `Node::monitor`.
- `Node::link(from, target)` / `Node::unlink(from, target)` --
  register / deregister a local link. Local link targets must be pids
  issued by this node. Mailbox-less issued pids are accepted for hosted
  process identities; fabricated same-node pids fail with
  `NodeError::ProcessNotAlive`. Async wrappers.
- `Node::terminate_local(pid)` -- unregister name + fire EXIT to
  links + DOWN to monitors + unsubscribe mailbox; async wrapper.
- `Node::exit_self(self_pid, reason)` -- model OTP `erlang:exit/2`
  self-suicide. A non-trapping pid calling `exit(self(), normal)`
  terminates anyway (the per-signal `ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS`
  flag is set, `bif.c:1748-1763`); a trapping pid still receives
  `{'EXIT', Self, Reason}` and stays alive (the trap-exit arm runs
  before the normal-ignore arm). Distinct from `Node::exit`, which
  preserves the default "`normal` is silently ignored for non-trapping
  receivers" semantics. Returns `PidNotLocal` for a non-local pid.
- `NodePeerHandle` -- handle to a connected peer; `send_raw()`,
  `is_connected()`. `send_raw()` returns `PeerConnError::OutboundQueueFull`
  when the per-peer queue has no capacity.
- `AsyncMailbox` -- per-pid async receive handle; `recv().await`,
  `try_recv()`.
- `NodeConfig`, `NodeMode`, `NodeError`, `NodeEvent`, `NodeDownCause`,
  `SendTarget`, `MailboxEvent`, `MailboxOptions`, `MailboxOverflowPolicy`,
  `GenCallEnvelope`, `GenCallTag`, `decode_gen_call`,
  `SpawnRequest`, `SpawnResponse`, `SpawnMfa`, `SpawnOpts`,
  `CapturedSend`, `CapturedMessage`,
  `NodeSubstrate` (re-export from `erly-node-substrate`),
  `NodeSubstrateGuard`, `LinkTarget` (re-export).
- `NodeClientAdapter` is the async adapter owned by a Node-bound capability
  client. Each adapter has a real Node pid and private inbound event route,
  while all adapters for a peer share that peer task's ordered outbound
  queue. Ordinary messages and peer-side group-leader IO go to the returned
  `AsyncMailbox`; RPC alias, spawn, and monitor replies go to the adapter.
  Client close or drop performs normal process teardown; peer disconnect
  sends a typed close event and removes every route and mailbox for that peer.

**Route from sans-io**: uses `erly_erldist_tokio::connect` /
`connect_at` for outbound handshakes and
`erly_erldist_tokio::bind` / `bind_without_epmd` for inbound
listeners. Every established connection is driven by the same
`tokio::select!` loop per peer that interleaves outbound MPSC
intake and `AsyncAdapter::poll().await`.

### Out of scope

**Out-of-domain**:

- TLS distribution. A different protocol on top of the plaintext
  dist handshake; the TLS path composes `erly-erldist-tls-tokio`
  and belongs in a TLS-aware node, not this crate.

**Deferred**:

- **Backpressure-aware mailbox policy** (`MailboxOverflowPolicy::
  DropNewest`): bounded-drop semantics require `AsyncMailbox` and
  `MailboxSlot` to carry a bounded channel (`mpsc::Receiver` rather
  than `mpsc::UnboundedReceiver`), plus a per-task flow-control
  signal back to the drive loop to propagate backpressure to the
  inbound TCP stream. The variant has been removed from
  `MailboxOverflowPolicy` until that design lands; only `Unbounded`
  is wired. **Trigger**: a caller with a real bounded-mailbox
  backpressure workload.
- **General alias-targeted signal delivery** (alias registry for ordinary
  Node mailboxes): Node-bound capability clients own private alias-aware
  routes and receive their RPC replies through `NodeClientAdapter`. The
  remaining deferred work is routing caller-minted aliases to ordinary
  `AsyncMailbox` pids. node-tokio has no public alias-minting API and no
  general alias registry, so an inbound signal whose target is an alias
  reference and does not match a capability route is dropped. This covers
  both wire shapes:
  - `AliasSend` (op 33), the OTP-24+ alias path.
  - `AltactSigSend` (op 37) with `AltactTarget::Alias`, the
    OTP-28+ path negotiated by default via `DFLAG_ALTACT_SIG`.

  Pid- and registered-name-targeted `AltactSigSend` (message and
  exit) **are** routed (mirroring `Send` / `RegSend` / `Exit2`);
  only the general alias target is deferred. This blocks OTP-28+
  alias-targeted `rpc:call` / `gen_server:call` reply delivery
  **on the ordinary mailbox path**. A reply addressed
  to a local pid's alias arrives as `AltactSigSend(Alias, ..)` and
  is dropped if no capability route owns it.

  **Trigger**: build the alias registry (alias-minting API +
  alias -> pid index), then route unmatched `AliasSend` /
  `AltactSigSend` alias targets through it.
## Design notes

### Ownership model (ADR 0028)

`Arc<tokio::sync::Mutex<NodeCore>>` was chosen over the actor
pattern. Rationale: simpler to reason about, lock contention is
acceptable for the drive-loop pattern (the mutex is released before
every `adapter.poll().await`), and it can be swapped for a more
sophisticated shape later without changing the public API surface.

### Rewrite, not a port

`erly-node-blocking` holds state in `Rc<RefCell<NodeCore>>` making
it `!Send` by design. `erly-node-tokio` is a rewrite per ADR 0028
with `Arc<tokio::sync::Mutex<NodeCore>>`, making `Node` `Send +
Sync + Clone`. The public API mirrors `erly-node-blocking` where
feasible (same type names, same method names) but every method is
`async`.

### Drive loop

Each peer has a dedicated tokio task running `run_peer_task`. The
task owns the `DistConnection` (the live `AsyncAdapter` impl) and
`tokio::select!`s between:

1. The bounded outbound MPSC channel (`cmd_rx`): messages enqueued by
   `NodeCore::send_to_peer_tx`. `NodeConfig::outbound_queue_capacity`
   configures the per-peer message limit. Because `NodeSubstrate` operations
   are synchronous and non-blocking, they use `try_send`: a connected full
   queue returns `NodeError::OutboundQueueFull`, while an absent peer retains
   the existing fire-and-forget drop behavior. Callers yield and retry after
   saturation. This is the non-blocking substrate equivalent of OTP's
   distribution busy limit: `dist.c::erts_dsig_send` suspends ordinary BEAM
   senders while a distribution queue is busy, and OTP's process reference
   manual requires fully asynchronous senders to supply their own flow control.
   Protocol-generated control traffic has no retrying caller, so saturation
   disconnects the peer explicitly instead of silently dropping the signal.
2. `adapter.poll().await`: inbound events from the peer.

On `DistEvent::Closed` or adapter error, the task calls
`core.deregister_peer()` (under the mutex), emits a
`PeerDisconnected` event, and exits.

### Accept loop

Mode B/C nodes own a background accept task. The task holds the
`DistListener`, so the EPMD registration owned by
`erly-erldist-tokio::DistListener` stays alive for the node
lifetime. Each accepted TCP socket is split into an
`AcceptedDistHandshake` and completed in its own task; successful
handshakes register the peer as `PeerDirection::Inbound` and reuse
the same per-peer drive loop as outbound connections.

Dropping the last `Node` clone aborts the accept loop and drops the
core registry, which aborts established peer tasks. Replacing a peer
entry marks the displaced task's per-connection liveness flag false
before aborting it. Outbound sends check that atomic flag without
reacquiring the core mutex; inbound routing still verifies the
connection token under the mutex it already needs for state mutation.

### Inbound spawn-request model (ADR 0035)

Every inbound `SPAWN_REQUEST` auto-defers: the node stashes a reply
slot keyed by `request.ref_` and surfaces
`NodeEvent::SpawnRequest { request: Box<SpawnRequest> }`. The caller
decides accept / refuse / dispatch and replies via
`Node::reply_spawn_request(&request.ref_, response)` (or the equivalent
guard method from a `Node::substrate().await` drive loop). The public
`SpawnHandler` trait, `SpawnDecision` enum, `NodeReplyHandle` struct,
and `NodeConfig::spawn_handler` field are deleted (ADR 0035 completed;
`erly-erpc-host-tokio` drives the event loop). This matches
`erly-node-blocking`'s model exactly.

Accepted spawn replies with the monitor flag set record the requesting
remote pid as a monitor of the accepted local pid. `Node::exit` on that pid
emits `MONITOR_P_EXIT` / `PAYLOAD_MONITOR_P_EXIT`, which is the result path
used by OTP `erpc:call/4`.

`NodeConfig::spawn_defer_timeout` optionally bounds reply-slot retention when
a caller fails to answer a surfaced request. Each peer task parks on a sweep
timer at `timeout / 4` (with a 1 ms floor), while a core-level deadline
coalesces timers from multiple peers into one pending-map scan. Expired slots
use the normal refusal path with OTP's `system_limit` reason and zero reply
flags. The default is `None`, matching OTP's behavior for an unanswered
request; peer disconnect cleanup remains unconditional. `NodeConfig::validate`
rejects durations that cannot form platform timer deadlines with
`NodeError::InvalidConfig`, and both timer sites use checked deadline
arithmetic.

### `NodeSubstrate` implementation

`NodeSubstrate` is implemented on `NodeSubstrateGuard<'a>`, which wraps
`tokio::sync::MutexGuard<'a, NodeCore>`. The caller's drive loop awaits
`Node::substrate()` once to acquire the guard, then calls the sync trait ops
on it directly. All waiting (the `await`) lives in `Node::substrate()`, never
behind a trait method -- so the sync `NodeSubstrate` trait serves the
`Arc<Mutex<NodeCore>>` async node unchanged, exactly as ADR 0034 predicted.

Key validation: the `erly-node-tokio` retrofit forced **no new trait method
or `SubstrateEvent` variant** on `erly-node-substrate`. The sync trait
served the async node without modification. This is the strongest seam
validation to date (the blocking node + the spike stub were the prior
evidence; a real async node under the same trait is the definitive test).

Contract test: `crates/erly-node-tokio/tests/substrate.rs` drives the
guard through the full `NodeSubstrate` surface, parallel to the blocking
node's contract test at `crates/erly-node-blocking/tests/substrate.rs`.

### Re-exports

Beyond the substrate and protocol types already re-exported
(`LinkTarget`, `MonitorTarget`, `NodeSubstrate`, `SendTarget`,
`SpawnOptions`, `SystemMessage`, `TimerError` -- `SpawnOptions` and
`TimerError` because `NodeSubstrate` is re-exported here as an
*authoring* surface, so every type its own methods mention has to be
spellable from this root), the crate root names:

- `DistMessage` (`Node::send_raw`), `MonitorDownTarget`
  (`MailboxEvent::MonitorDown`), `Term` (`decode_gen_call`), and
  `Atom` / `NodeName` / `Pid` / `Ref` from `erly-symbols` -- the
  identity types on `NodeConfig`, `NodeError` and the client-host
  surface.
- Every capability client a `Node::start_*` method hands back: `Rpc`,
  `AsyncAnchorClient`, `AppRuntimeClient`, `ClusterTokioClient`,
  `CodeTokioClient`, `CoverTokioClient`, `CprofTokioClient`,
  `EprofTokioClient`, `FileTokioClient`, `FprofTokioClient`,
  `GlobalClient`, `InstrumentTokioClient`, `MsaccTokioClient`,
  `NetKernelClient`, `PersistentTermTokioClient`, `PgClient`,
  `PortInfoTokioClient`, `ProcessInfoTokioClient`, `SupervisorClient`,
  `SysTokioClient`, `SystemInfoTokioClient`, `TraceTokioClient`. A
  caller that stores a started client in a struct, or names it in a
  helper's signature, would otherwise need a direct dependency on each
  capability crate purely to spell what the node handed it.

## Definition of done for v0.1

- The full public surface implemented per the *Scope* section.
  `#![forbid(unsafe_code)]` in `lib.rs`; no `panic!` on user
  input; no `unwrap` on user-supplied terms in non-test code.
- `Node::new(NodeConfig)` builds a Mode-A node; `Node::start`
  binds a listener, registers with EPMD, and spawns the accept
  loop; `Node::start_no_epmd` is the Mode-B test helper.
- `Node::connect_to` / `Node::connect_to_addr` complete the async
  dist handshake and spawn a per-peer drive task; the returned
  `NodePeerHandle` is live. Direct-address connects are covered by
  `mode_bc.rs`; EPMD lookup via `Node::connect_to` is covered by
  `realotp_exit_signals.rs`.
- Mode B and Mode C both functional:
  - Mode B advertises `DFLAG_PUBLISHED = 0`; handshake completes
    with a peer tokio node; covered by
    `mode_b_accepts_inbound_peer_without_epmd`.
  - Mode C registers with EPMD and accepts a lookup-connect from
    a second peer; covered by
    `mode_c_registers_with_epmd_and_accepts_lookup_connect`.
- `NodeSubstrate` conformance battery
  (`erly-node-substrate-conformance::run_all`) passes against a
  real `NodeSubstrateGuard`. Covered by `conformance.rs`.
- All six Exit and MonitorPExit opcodes routed:
  `PayloadMonitorPExit` (op 28), `PayloadExit` (op 24),
  `PayloadExit2` (op 26) routed to local mailboxes; plain
  `Exit` (op 3) and `Exit2` (op 8) inherited via shared
  `deliver_inbound_exit`. Regression-tested in
  `realotp_exit_signals.rs` (ops 28/24 via injected frames;
  op 26 via a real OTP `erlang:exit/2`).
- Inbound `MONITOR_P` (op 19) / `DEMONITOR_P` (op 20) recorded /
  removed. Outbound link EXIT on local pid death wired
  (`propagate_links_on_death`). Both covered by
  `realotp_inbound_monitor.rs` against a real OTP fixture. The inbound
  unresolvable-name monitor path is covered by
  `mode_b_inbound_monitor_p_unresolvable_name_replies_noproc`.
  Completion of a remote registered-name monitor removes both its
  primary entry and target-node index while still delivering the
  named `DOWN`; covered by
  `named_remote_monitor_down_clears_target_node_index`.
- `NodeEvent::SpawnRequest` surfaces on inbound `SPAWN_REQUEST`;
  `reply_spawn_request` dispatches the matching `SPAWN_REPLY`.
  Covered by `mode_b_surfaces_spawn_request_without_handler` and
  `mode_b_spawn_request_consumer_replies_via_reply_spawn_request`.
  Core regressions cover stale auto-refusal and preservation of fresh slots
  when `spawn_defer_timeout` is configured; the raw-peer
  `mode_b_spawn_defer_timeout_refuses_unanswered_request` test proves the
  async timer emits the refusal while the connection is otherwise idle.
- `NodeEvent::IncomingGroupLeader` surfaces inbound `GROUP_LEADER`;
  covered by `mode_b_group_leader_surfaces_as_event`.
- `substrate.rs` drives the full `NodeSubstrate` surface
  (identity allocation, `spawn_local_named`, `send`, `reply_gen_call`,
  `reply_spawn_request` for unknown ref) against a guard.
- `MailboxOverflowPolicy::Unbounded` exercised in `mode_a.rs`
  (subscribe / send round-trips). Bounded-drop policy deferred
  (see *Deferred*).
- `AltactSigSend` (op 37) Pid-targeted message and exit routed;
  covered by `mode_b_routes_altact_sig_send_message_to_local_pid`
  and `mode_b_routes_altact_sig_send_exit_to_local_pid`.
- `NodeError` variants reachable from the public API exercised:
  `InvalidConfig` (creation=0, empty cookie, zero outbound queue capacity,
  and an unrepresentable spawn-defer timeout), `OutboundQueueFull`,
  `AlreadySubscribed`,
  `NameAlreadyRegistered` / `NameNotRegistered`,
  `PidNotLocal`, `ProcessNotAlive`, `PidAlreadyRegistered`
  all covered in `mode_a.rs`; `reply_gen_call`'s fire-and-forget
  contract (silent drop of a reply to an absent or unparseable-node
  caller, returning `Ok(())`) is covered by
  `reply_gen_call_drops_invalid_peer_node_atom_silently` in
  `substrate.rs`. Variants tied to live I/O (`BindFailed`,
  `ConnectFailed`) surface naturally through the realotp paths
  and are not individually constructed in unit tests.
  `ApplyUnsupported` is the `NodeSubstrate::request_apply` answer
  (the tokio node hosts no VM, so it cannot evaluate an arbitrary
  loaded-bytecode MFA); the native file device's `get_until`
  apply-trampoline is VM-backed only, so a tokio-node file host is
  never driven with a `get_until` request and the path is not
  unit-tested.
- Layer 7 entry in `crates/xtask/src/main.rs::layer_map` --
  confirmed at line 2410.
- All five `just gate` gates green: `cargo fmt --check --all`,
  `cargo build --workspace`, `cargo clippy --workspace
  --all-targets -- -D warnings`, `cargo xtask check-layers`,
  `cargo test -p erly-node-tokio`.

## Performance budget

- **Workload.** Long-running async node with steady-state
  inbound + outbound peers and continuous dist-protocol traffic.
  Tool-builder profile: a hosted BEAM cluster service, a
  substrate under `erly-erpc-host-tokio`, or a custom BEAM VM node
  driving many peer tasks concurrently. Not a high-throughput
  message bus.
- **Cold path.** `Node::start` involves a tokio-async EPMD
  registration round trip plus TCP bind; `Node::new` (Mode A)
  is allocation-only. Both are one-per-process. Budget is
  dominated by network round-trip latency. "Don't be
  embarrassing" -- sub-second on a healthy host.
- **Warm path -- mutex.** `Node::send` and identity ops
  (`local_pid`, `local_ref`) acquire the `Arc<tokio::sync::
  Mutex<NodeCore>>` for one operation then release it. No I/O
  behind the lock. Target: sub-microsecond per call on a
  lightly-contended node. Locality checks compare the canonical
  node atom and creation directly; they do not parse or allocate a
  `NodeName` on the message path. Node-originated synthetic sender
  pids likewise clone the registry's canonical atom instead of
  parsing and interning the node name for each message. Inbound
  messages check that their target mailbox is live before decoding
  structured `system` or `$gen_call` envelopes. Named-process
  teardown uses the registry's reverse index and is O(1); the
  registry enforces the one-name-per-pid invariant at registration.
  Link removal uses one occupied-entry lookup per endpoint and drops
  empty adjacency buckets through that same lookup.
  Direct pid monitors are also reverse-indexed by target, so process
  exit visits only monitors that can fire rather than scanning the
  full registry. Monitors are reverse-indexed by source pid as well,
  so terminating a watcher visits only monitors that process created.
  Name-targeted monitors retain both a resolved-pid index for process
  exit and a ref-to-pid index for removal, so demonitor and peer
  disconnect update only the affected target bucket.
  Peer-disconnect cleanup compares each tracked pid's canonical node
  atom directly with the disconnected node name; it does not parse
  and allocate a `NodeName` per link or monitor.
  Outbound peer tasks check a per-connection atomic liveness flag
  before writing; they do not reacquire this mutex for every message.
- **Warm path -- per-peer task.** Each peer drive task parks in
  `tokio::select!` between the bounded outbound MPSC channel,
  `AsyncAdapter::poll().await`, and the optional spawn-defer sweep
  timer. With the default `spawn_defer_timeout = None`, the timer
  branch is disabled. When configured, tasks wake at `timeout / 4`,
  but a shared deadline permits only one pending-map scan per
  interval. Idle CPU is otherwise proportional to tick rate only;
  the scheduler parks the task between ticks. At most
  `outbound_queue_capacity` pending `DistMessage` values are retained ahead
  of each adapter send; the default bound is 64 per peer. The adapter
  separately enforces its encoded-byte write-buffer limit.
  Target: idle CPU near zero (matching the blocking pool's
  stewardship-level Pi-class constraint, per
  `docs/stewardship/performance-bar.md`).
- **Accept loop.** Each accepted TCP socket gets a
  handshake-completion task; slow handshakes do not block TCP
  accept. Idle CPU near zero.
- **Cancellation safety.** Every async public API is
  cancellation-state-safe: dropping a future leaves
  `NodeCore` state consistent (the mutex is either not held
  or released cleanly by the `Drop` of the guard). This is a
  correctness property, not a throughput claim.
- **Benchmarks.** Deferred-with-trigger per ADR 0015.
  Trigger: a caller workload where per-message dispatch
  latency or per-peer task scheduling overhead becomes
  visible (  e.g. a BYO-substrate runtime node driving tens of peers with
  thousands of messages per second, or a
  `erly-erpc-host-tokio` deployment where latency measurements
  under load surface a bottleneck in the tokio drive path).
  The blocking node's same-trigger benchmark (if it
  lands first) provides a cross-runtime baseline.

## Runtime stance

Async only. Tokio runtime required (tasks spawned by
`Node::start` / `connect_to`). `Node` is `Send + Sync +
Clone` (`Arc<tokio::sync::Mutex<NodeCore>>`); caller
can share the handle freely across tasks. `!Send` is
deliberately rejected: the ownership model is the
rewrite-vs-port distinction from ADR 0028.

No salsa. `tracing` events emitted at lifecycle transitions
(peer connect / disconnect, accept-loop events) per ADR 0028's
"pool tier and above may log" allowance. No `mio`; all I/O via
tokio.

## Test strategy

- **Unit tests.** `mode_a.rs`: `NodeConfig` validation
  (creation=0 and outbound queue capacity=0 -> `InvalidConfig`);
  identity allocation
  (monotonic Pid + Reference); peer registry add / remove;
  name registry insert / collision / unregister / whereis;
  mailbox enqueue / drain; `spawn_local` / `spawn_local_named`
  atomic allocation; outbound-capture enable / drain; bounded outbound queue
  saturation, recovery, and monitor-state rollback; stale and
  fresh deferred-spawn request sweeps; exit semantics (`trap_exit`,
  `kill`, `normal` filter).
- **Mock-driven / inter-node tests (no OTP).** `mode_bc.rs`:
  two tokio nodes talking to each other over loopback without
  a real OTP fixture. Covers inbound accept, reg-send delivery,
  spawn-request surface and deferred timeout, monitor disconnect
  DOWN, AltactSigSend routing, gen_call decode.
- **NodeSubstrate conformance.** `conformance.rs` runs
  `erly-node-substrate-conformance::run_all` against a real
  `NodeSubstrateGuard`, proving the async node satisfies the
  cross-substrate executable spec.
- **NodeSubstrate surface tests.** `substrate.rs` (8 tests)
  drives the full `NodeSubstrate` surface -- identity
  allocation, `spawn_local_named`, `send`, `reply_gen_call`,
  `reply_spawn_request` -- against a real `NodeSubstrateGuard`.
  Mirrors `crates/erly-node-blocking/tests/substrate.rs`.
- **Pending-events wakeup tests.** `pending_events_notify.rs`
  (4 tests) pins the `Node::pending_events_notified` wakeup
  contract: basic wakeup, lost-wakeup-window (notify fires
  before arm; subsequent take still sees events), coalescing
  (two pushes between notify calls produce one notification),
  and pre-arm-push (events pushed before notify is armed are
  visible on first take).
- **Real-OTP integration tests (live by default).**
  `realotp_exit_signals.rs` and `realotp_inbound_monitor.rs`:
  injected dist frames (ops 28/24) plus live OTP fixture paths
  (op 26 via `erlang:exit/2`; inbound `MonitorP` + outbound
  link EXIT via dedicated per-test OTP helpers). Tests
  self-skip when `epmd` / `erl` are absent; no `#[ignore]`
  gates -- self-skip is the project discipline.
- **No oracle file.** Per ADR 0016 (adapter-crate oracle
  carve-out), wire-format oracles live one layer down in
  `erly-erldist`. The integration tests are the live
  differential for this crate's lifecycle and dispatch
  contracts.

## References

- ADR 0028 (async runtime strategy + ownership model choice)
- ADR 0022 (standalone vs Node-bound constructors)
- ADR 0025 (Node-owned Node-bound constructors)
- `docs/crates/erly-node-blocking.md` -- blocking counterpart
- `docs/design/06-concurrency-direction.md`
