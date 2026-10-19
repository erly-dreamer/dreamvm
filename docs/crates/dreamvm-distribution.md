# dreamvm-distribution

Layer: 8 (see `crates/xtask/src/main.rs::layer_map`)

## Purpose

`dreamvm-distribution` is DREAM's Erlang distribution wire layer. It connects
DREAM nodes to other DREAM or OTP nodes, translates between DREAM terms and the
external term format, and turns distribution control messages into events that
the node and scheduler layers can apply.

The crate deliberately stops at connection primitives and wire state. It does
not own a node's accept loop, peer topology, reconnect policy, scheduler, or
process lifecycle. Those concerns live in `dreamvm-node` and the runtime crates
above it.

The protocol implementation comes from the erly distribution crates. DREAM
adds the VM-specific term conversion, process-signal projection, local-node
identity handling, accounting, and backpressure needed to connect that protocol
to the rest of the runtime.

Group-leader controls use the same connection encoder and output byte account
as other distribution messages. Their admission distinguishes an uninstalled
resource refusal from a transport failure after enqueue. The former retains
the caller-owned FIFO head; the latter consumes it once. Notification storage
is reserved before enqueue. Unlike system-originated control traffic, this
operation carries the issuing process identity and joins the existing
park/resume list even when the output queue was already busy.

The canonical connection VM binding also qualifies its existing distribution
controller Port before pooling or scheduler notification publication. Wire-local
node fields alone do not establish in-VM provenance. The binding preserves the
same output queue, watermark, queued bytes, sender lists, and pending notification
order; every retained busy notification names that one exact VM-owned controller.
A foreign VM rebind is rejected before mutation, and failed controller admission
leaves the original queue and connection binding unchanged.

The cookie resolver's `None` defers to the construction cookie;
`Some("")` is an explicit empty authentication value. Both directions use
the existing digest handshake, including for empty cookies. `DistServer` passes
the configured source into every plaintext and TLS listener, with or without
EPMD. The original handshake selects the inbound cookie once after the final
peer name is known and before its challenge, retaining it for reply and ack.
Selection may await the original cookie owner within that same handshake
deadline. A typed selection failure closes the handshake without a challenge
or construction-cookie fallback. Cancellation drops the selection future;
it does not retract an auth request already admitted by the VM callback.

## Responsibilities

### Connections and handshakes

- `DistClient` resolves peers through EPMD or a caller-supplied address and
  performs the initiator side of the distribution handshake.
- `DistClient::dynamic` requests OTP's peer-assigned NameMe identity and adopts
  the node name and creation returned by the first peer. That returned pair is
  already on the wire and is therefore immutable. Before it sends a challenge
  reply, the initiator reserves that exact pair in the shared identity
  registry. A collision closes the connection without replying. On success,
  the reservation travels with the `PeerConnection` until `dreamvm-node`
  commits it to VM state before pooling or routing the connection. Handshake
  failure, timeout, cancellation, or pre-adoption drop releases it. While that
  reservation is pending, the connection is quarantined: its transport is not
  exposed and every send, poll, route, and flush primitive returns a typed
  adoption-pending error. Only a successful exact-domain commit clears the
  quarantine.
- `DistServer` binds an acceptor, optionally registers it with EPMD, and
  performs the receiver side of the handshake.
- `DistClient::with_net_ticktime` and `DistServer::with_net_ticktime` apply the
  same maximum-silence interval to future outbound and inbound connections.
  Both default to OTP's 60-second interval. Their `with_tick_intensity`
  builders pass the selected divisor into every TCP and TLS option set.
- `PeerConnection::set_tick_configuration` applies the coordinator's admitted
  time and divisor together, preserving the original deadline fraction and
  refusing invalid values before mutation.
- `PeerConnection::set_net_ticktime` changes that interval on an established
  plaintext or TLS connection while preserving its configured tick intensity;
  the matching getters expose the live deadline and cadence.
- `PeerConnection::enqueue_aux_tick` applies OTP's transition rule without
  performing socket I/O: it skips a visible peer with pending output, queues
  for an idle visible peer or any hidden peer, and lets the ordinary
  non-blocking backstop flush drive the frame later.
- `DistTransport` and `DistListenerHandle` present the same interface for plain
  TCP and TLS distribution. A coordinator can finalize the listener creation
  uniformly before the first accept, including after an EPMD registration.
- `DistTlsConfig` and `PeerVerifyMode` build the rustls configuration for
  server-authenticated or mutually authenticated distribution. With the
  default node-name pin enabled, the initiator checks the server certificate
  against its target node during TLS, while a mutual-auth acceptor checks the
  retained client certificate against the final name from the distribution
  handshake before admitting the peer. The pin accepts a DNS or IP SAN naming
  the node's host, a Subject CN naming that host, or a Subject CN carrying the
  complete `name@host` node name. The last form is the narrowest of the three:
  it names one node rather than every node on a host. Wildcards are not
  expanded.
- The handshake advertises the flags DREAM actually implements, including
  modern creations, unlink IDs, atom-cache headers, fragmentation, and
  alternative-action signals.

`DistClient::connect_peer` and `DistServer::accept_peer` return an established
`PeerConnection` without inserting it into a global pool. That lets
`dreamvm-node` own one peer table regardless of which side initiated the
connection.

A standalone `DistClient::dynamic` cannot safely own the VM-wide identity
transition, so its ordinary `connect`, `connect_peer`, and direct-address
connection paths reject with `DynamicNameAdoptionOwnerRequired` before opening
a transport. `DreamNode` reserves the VM incarnation and uses the
coordinator-only adoption path. Even that path returns a quarantined
connection; the coordinator must atomically commit its retained identity
before any routing surface becomes available.

Every established `PeerConnection` also retains one lease for the peer's exact
node name and creation. The same ownership applies to plaintext and TLS,
initiator and acceptor connections, standalone client/server maps, and the node
pool. The final connection owner releases the pair. Historical
last-seen-creation records do not retain leases because they are restart
history, not live peer identities.

Public connection maps, peer keys, and connect/disconnect methods use
`erly_symbols::NodeName`. Text is parsed once at an application or CLI
boundary; the wire layer converts the validated identity to an atom only where
ETF or the distribution transport requires one. Errors that name a valid peer
retain the same typed identity.

### Message routing

The router decodes distribution control messages into scheduler-facing
`DistEvent` values. Supported traffic includes:

- sends to pids, registered names, and aliases;
- links, unlink acknowledgements, exits, monitors, demonitoring, and `DOWN`;
- group-leader changes;
- distributed spawn requests and replies, carrying the whole wire option list;
- sequential-trace tokens and priority-message metadata; and
- OTP 28's alternative-action signal form for pid, name, and alias targets.

A proper spawn option list may span consecutive ETF `LIST_EXT` segments.
The canonical erly decoder follows the complete tail spine in order before
classifying its final tail. A list-valued tail continues the same list;
only a final non-list tail remains improper and reaches the ordinary `badopt`
reply. Unsupported option elements remain intact for scheduler validation.
This matches the cons-tail walk in OTP's `erts_parse_spawn_opts`.

The scheduler-facing event path is the production and direct-crate default.
The node coordinator installs every gathered transport batch into its exact
peer before sequential routing. Each peer retains the refused head, unread
suffix, and prepared event under one destination VM stamp. Polling does not
read past that source. Identity, relationship, and inbox reservations finish
before an infallible source commit publishes the event. Public
`route_events_to_inbox` returns `RouteEventsFailure` with any unadmitted
incoming batch intact; an admitted source remains in its peer for retry.
A different destination VM cannot publish the retained projection. The
coordinator flushes connection-owned replies after the scheduler applies
retained events.

Each peer retains at most one optional projected `DistEvent` while its inbound
head waits for destination admission. Inbox admission reserves queue capacity
for a present event before committing relationship bookkeeping under the queue
lock. A refusal leaves the event available for retry and does not run the
commit hook; an empty projection still commits bookkeeping under that lock.
This keeps source relationships, the destination FIFO, acknowledgements, and
monitor retirement coordinated across retries.

The per-peer local-origin monitor table starts in a `Vec`, attempts promotion
to an ordered `IndexMap` once it has at least 32 entries, and attempts demotion
to a `Vec` at two or fewer. Both conversions are best-effort: reservation
failure leaves the current complete representation active. Between three and
31 entries, representation depends on whether a conversion succeeded earlier.
Replacing a reference removes its prior entry and appends the new one, so
node-down and watcher-exit fan-outs retain their existing order. Demotion
preserves entry order and releases duplicate map-key references in the caller's
context.

The inbound remote-monitor table keeps its `Vec` as the row and ordering
authority. The private, default-off `indexed-inbound-monitors` comparison adds
only a derived per-reference first-row/count map for membership, first-match
name binding, and queued terminal lookup. Public append and prepared PID
idempotence remain distinct; duplicate name rows, remove-all, stable local
retirement, swap-remove order, and wire fan-out order remain defined by the
`Vec`. Prepared insertions reserve both containers before inbox publication;
stable removals rebuild the derived map while retaining its existing capacity.
This direct-crate comparison is maintainer-only and does not change the product
default. Its fixed-work `exit_fanout` consumer exercises loopback name- and
PID-target monitor admission, inbound `DEMONITOR_P` against a populated table,
and repeated name-monitor cohorts on one peer pair. Each row validates inbox
order, terminal frames, and an empty receiver table at the cohort barrier. The
consumer measures the full command and covers one peer; it is not a TLS or
cross-peer contention comparison. Its inbox is bound to a standalone VM
identity distinct from the loopback handshake names: both endpoints run in one
host process, whose live-node identity registry correctly prevents the
sender's external peer lease from being claimed again as a local distribution
identity. The component fixture therefore exercises the real wire codec,
inbox admission, and per-peer relationship table, while bypassing production
node peer selection and registered-name lookup. It is not an end-to-end
named-VM or OTP distribution qualification.

The per-peer local-origin link table uses a small vector and promotes to an
ordered index set at 32 entries, then attempts to demote at two or fewer.
Promotion and demotion are best-effort: a reservation failure keeps the
complete current representation active. Between three and 31 entries, the
representation therefore depends on whether promotion previously succeeded.
Stable unlink preserves order; process exit uses swap removal, and owner drain
preserves the existing table order. The indexed representation uses
FxBuildHasher for internal indexing. It does not provide collision resistance
for adversarial keys; the distribution layer makes no such guarantee.

Reverse local-exit fan-out constructs each link message and then each
monitor message as the existing non-blocking peer dispatch attempts it. It
preserves table order, stops at the first refused send, and removes matching
entries from both relationship tables only after the full fan-out succeeds.
The successful path still clones the exit reason once per recipient; it avoids
staging the messages in two vectors, and a refused send does not construct the
unattempted suffix. The wire messages and refusal behavior are unchanged.

The selected runtime has one scheduler-facing ingress. Ordinary `SEND`,
`SEND_SENDER`, `REG_SEND`, `ALIAS_SEND`, and message-form alternative-action
signals compile the structurally validated ETF payload into a bounded,
immutable destination recipe. A carried sequence token is decoded into typed
scalar metadata plus a separately compiled label recipe. Neither carrier owns
a process heap or stores `Term`, `OffHeapTerm`, or an execution word. The
scheduler consumes one durable inbox head at a time and materializes both
recipes only under the exact destination inventory. The direct `ProcessTable`
polling and apply APIs are removed, so there is no second message-delivery
authority.
Each compiled message retains the authenticated peer node atom as its
`ERL_MESSAGE_FROM`, including `SEND_SENDER`: OTP overwrites the wire sender
with the peer node before receive tracing.

Selected exit producers apply the same boundary to `EXIT`, `EXIT2`, their
payload forms, alternative-action exits, and monitor-down reasons. Canonical
`normal` and `kill` reasons stay scalar. Every arbitrary reason and carried
sequence-token label becomes an immutable semantic recipe before enqueue, so
the retained event contains no `Term`, `OffHeapTerm`, or execution word and
can remain at the exact FIFO head until a destination-owned transaction is
ready.

`dreamvm-distribution` records the wire-side halves of links and monitors so a
node coordinator can send the correct reverse signal when a local process
exits, and can synthesize `noconnection` outcomes when a peer disappears. Every
connection-loss cause produces the same `noconnection` link and monitor
outcome, matching OTP; the specific cause reaches only `monitor_nodes`
subscribers, through the `nodedown_reason` info-field. Node-down also fires
every `erlang:monitor_node/{2,3}` watch on that node: one bare
`{nodedown, Node}` per outstanding watch, after which the watch is consumed, so
a reconnect needs a fresh one. The
coordinator owns the trigger because this crate cannot observe process exits on
its own. Connection teardown also exposes every inbound monitor's local target
and reference so the coordinator can remove stale `monitors_in` relationships;
the remote watcher is gone and receives no notification.

An inbound link or monitor is recorded before its process signal reaches the
owning scheduler. If that queued signal loses to an older process exit, the
connection removes the exact pair or reference and sends `noproc`. Only the
records left afterward participate in the ordinary actual-reason exit fanout.
`DreamNode` drains that ordering automatically before `notify_local_exit`.

The modern nonzero `UNLINK_ID` acknowledgement remains connection-owned. The
connection retires the exact `(local, remote)` link pair before handing the
unlink event to the scheduler, then emits one `UNLINK_ID_ACK` after the event
is accepted by the persistent inbox. While a segmented send owns the write
head the acknowledgement stays queued on the connection and is written by the
next `backstop_flush`; a busy output queue never closes the connection. The
scheduler applies the local unlink
but emits no second acknowledgement, including when a later process exit
releases that queued signal. A future process-owned cutover must migrate both
the live and exit-queued paths together rather than add an exit-only carrier.

The local side of a connection's link and monitor tables retains a
provenance-bearing DREAM pid and derives its `(id, serial)` key only after
validating the receiving VM domain. The remote side keeps its complete node,
creation, and external-incarnation lease.

Each local-origin monitor entry records its exact wire target and whether the
local completion belongs to a BEAM process or an off-VM channel alias. The
connection classifies `MONITOR_P_EXIT` before routing it and retires the entry
only after decoding produced an inbox event; decode failure leaves node-down
fan-out available. Channel rollback is keyed by the monitor reference, rebuilds
`DEMONITOR_P` from the stored wire identity, and always retires the local entry
even when the write fails. It cannot remove a process-owned monitor.

Registered-name identity for a distributed monitor stays in this connection
entry through exit, demonitor, and disconnect. Scheduler-local target routing
may retain the selected pid for cleanup, but it does not copy that remote name
into the process's local registered-name monitor map.

Monitor references follow the same provenance rule as pids and message
payloads. Exact-current local references retain the VM domain; outbound
`MONITOR_P` and `DEMONITOR_P` controls project that domain's current registered
node and creation. Remote and stale references remain External, so they cannot
acquire local monitor or alias rights.

### Identity provenance

DREAM may mint a local pid, port, or reference before EPMD assigns the running
node's creation. The value retains its `VmIdentityDomain`, so later
distribution encoding projects the domain's current node and creation at the
wire seam. Compound terms, closure environments, and native-record fields need
no separate identity rewrite: each nested wrapper projects itself.

Inbound routing requires an explicit `PeerConnection::bind_inbound_domain`
join to the canonical owning VM before its first batch. The node coordinator
binds each folded peer and validates the inbox before polling any transport.
Standalone compositions bind their own peer before calling the router. A
binding cannot be replaced by another VM, even after a batch completes.

Inbound distribution decodes under the inbox's explicit VM domain. Only an
exact match for the current node and creation becomes Internal; stale and
foreign identities remain External. Runtime routing validates that provenance
before deriving local process, monitor, or alias keys.

Control-field validation is role-sensitive. OTP binds the source pid of link,
unlink, monitor, demonitor, and exit controls to the peer connection that
carried the frame, so DREAM rejects a mismatched source before recording any
relationship or enqueueing an event. Sender-like fields that OTP treats as
semantic data are not blanket-bound to the peer: group leaders, spawn parents,
message senders, monitor-exit objects, and alternative-action senders can
legitimately name another node.

A distributed spawn request therefore carries two distinct identities through
the scheduler inbox: its semantic parent pid and the peer connection that
delivered it. Replies and connection-side link/monitor bookkeeping return
through that retained peer; they never infer a connection from the parent pid.

Context-free `dreamvm-etf` decoding remains source-erased and therefore
External. VM-bound ETF entry points, including `binary_to_term`, Rustler
external-term decoding, and distribution ingress, receive an explicit domain
and apply the same exact-current classification rule.

Rustler resources travel over distribution as ordinary reference identities,
not as Rust allocations. Outbound conversion publishes a weak association in
the source VM. A foreign VM sees an ordinary reference, but if that identity is
returned unchanged, the source VM can recover the original allocation while
another owner still keeps it live. Bytes and generic ETF trees are not owners;
expired, stale-incarnation, foreign, and context-free decodes remain ordinary
references, and terminal VM identity is rejected.

The selected identity transport regression uses the real shared distribution
codec in both negotiated wire forms: cache-disabled pass-through and a warmed
distribution-header atom cache. Current, stale, and foreign pid, port, and
reference identities retain their exact node and creation in the decoded ETF
payload. The selected router accepts that payload as one immutable destination
recipe. ETF's deeper container and source-domain classification contracts live
in `dreamvm-etf` and `dreamvm-term` tests; this crate tests the wire join.

### Flow control and accounting

Each peer owns a `DistOutQueue`. It tracks queued wire bytes against the
VM-configured distribution-buffer busy limit and exposes the transitions that
the scheduler uses to suspend and resume sending processes. The low watermark
matches OTP's half-limit behavior. Setting the limit to zero disables this
backpressure, as it does in OTP.

Every outbound frame reaches the wire through the accumulating producer: encode
and queue it without flushing, count its wire bytes against the busy limit, then
attempt one non-blocking partial flush and reconcile the counter to the
transport's real pending bytes. A fast peer takes the whole frame in that flush
and nothing accumulates; a peer that has stopped reading leaves bytes queued,
crosses the busy watermark, and parks its senders. No path awaits a blocking
socket write, because a connection is shared node state: the node coordinator
drives every peer's outbound flush on the same task that drives the scheduler,
so awaiting a full socket would stop every process on the node rather than the
one that sent.

Control signals participate in the same queue but park no sender. A link, exit,
monitor, spawn request, or spawn reply has no live BEAM process to suspend, and
OTP treats them the same way: `dsig_send_ctl` enqueues on the connection's
output queue regardless of its busy flag and never returns a continuation. Their
bytes still count toward the watermark, so control traffic contributes to the
busy edge that parks ordinary senders exactly as `qsize` does in OTP.

Plain and TLS transports report complete framed reads and writes through the
VM's shared `IoAccounting`. Distribution traffic therefore contributes to the
owning VM's `statistics(io)` values without relying on ambient thread-local
state. A prepared segmented frame records its complete wire length once at
admission. Its output-queue watermark remains owned by the explicit prepared
send transaction, so accounting does not double-drive backpressure state.

The client and server pass their configured net tick time and intensity into
every plain or TLS transport they create, including direct-address and
EPMD-free paths. The node coordinator stamps newly folded peers with both
current values before pool publication, including a handshake whose listener
captured earlier construction options. The admitted kernel claim also updates
existing peers. The coordinator drives the live per-connection setters when
`net_kernel:set_net_ticktime/1,2` changes
the fleet. It owns OTP's rounding and transition protocol; this crate owns the
transport-blind plaintext/TLS mutation primitive and non-blocking auxiliary
tick enqueue. The deadline query forwards the same TCP or TLS tick owner's
eligible absolute deadline, including its actual write phase and current
visible/hidden traffic predicate, without queuing a tick.

## Ownership boundaries

The canonical envelope and owned-source conversion paths are ordinary crate
APIs. No Cargo selector retains an alternate owning-term decoder or callback.

`dreamvm-distribution` owns:

- handshake configuration and established transports;
- encode/decode at the DREAM-to-distribution boundary;
- per-connection link, monitor, and output-queue state;
- bounded polling and transport-close reasons; and
- the conversion between wire messages and scheduler-facing events.

Direct exit operations accept one move-only
`OwnedTerm` reason. A `PeerConnection` validates its routing and negotiated
opcode support before consuming that owner, converts it through
`dreamvm-etf`, and only then mutates relationship or output state. A missing
node peer is resolved above this layer and drops the best-effort exit without
conversion. The selected native-fiber route supplies a preencoded reason and
optional sequence-trace token only after both conversions succeed, so the
chosen `EXIT2` or alternate-action control message cannot publish a partial
token state. Reverse link-death fanout receives an already converted ETF
reason and optional trace-token tuple so every peer observes the same value
and a conversion failure emits no partial peer set.

`dreamvm-node` owns:

- EPMD service policy and the lifetime of listener registrations;
- the accept task and peer pool;
- simultaneous-connect arbitration;
- reconnect cadence and seed-node policy;
- routing events into a particular VM; and
- ordered listener, peer, scheduler, and EPMD shutdown.

The process and scheduler crates own mailbox delivery, wakeups, exit handling,
alias and monitor registries, and execution of distributed spawn requests.
Keeping those responsibilities above the wire crate avoids an upward dependency
from layer 8.

## EPMD and fixed-port operation

The normal visible-node path registers the listener with EPMD and keeps the
registration alive through the returned listener handle. Hidden nodes still
register but omit `DFLAG_PUBLISHED`.

The no-EPMD listener and direct-connect APIs support DREAM's fixed-port
deployment mode. This is an additive DREAM composition choice, not an OTP 29
`ERL_DIST_PORT` feature. OTP's standard extension point is a custom
`-epmd_module` implementing registration and port lookup. In both cases the
distribution handshake and post-handshake wire protocol are unchanged; only
name-to-port discovery differs.

Application-facing selection between embedded EPMD, external EPMD, fixed
addresses, and custom lookup belongs in `dreamvm-node` and the SDK facade.

## Compatibility rules

BEAM compatibility is the contract. For a supported control message, DREAM
must match OTP's delivery, ordering, link/monitor, error, and stale-identity
behavior. An unknown or malformed peer message must produce a typed error or a
documented protocol close; it must not leave partially applied process state.

A `SPAWN_REQUEST` takes its argument count from the argument list, as OTP's
`dist_spawn_init/1` does with `erlang:apply/3`; the MFA arity field is ignored.
A frame OTP cannot emit, an argument list that is not a proper list, is an
intentional deviation: OTP spawns a child that exits `badarg`, and DREAM closes
the carrying connection as a bad frame (recorded in `otp-parity-gaps.md`).

Focused generic-conversion tests exercise resource send, byte encoding,
same-VM return, context-free and foreign isolation, expiration, distribution
restart, and terminal teardown through the same wrappers used by the router
and connection send paths.

Important invariants include:

- a link-propagated exit is distinct from `exit/2`'s `EXIT2` signal;
- unlink remains in effect until the unlink-ID acknowledgement is applied;
- monitors of a missing registered name report that name, not a fabricated pid;
- a peer's stale creation cannot address a process, alias, or monitor from the
  current incarnation;
- fragmented and atom-cached frames are transparent to the router; and
- every priority remote-pid or registered-name send, and every alias-targeted
  send, uses `DOP_ALTACT_SIG_SEND` when the peer negotiated
  `DFLAG_ALTACT_SIG`; its priority bit reflects the original send option.
  Non-priority pid and registered-name sends retain their legacy forms, while
  alias peers with only `DFLAG_ALIAS` receive the legacy alias-send form; and
- an active sequential-trace token rides every wire form that has one, in both
  directions and for every target shape a form addresses. Whether a token is
  present decides the opcode: the token-carrying variant of the legacy ops, or
  the token flag plus a fifth control-tuple element on the alternative-action
  form. An inbound message signal installs a carried token on its receiver and
  resets the receiver's token when the wire carried none; an inbound exit signal
  carries the token onto the exit it delivers; and
- which exit forms have a token is decided by the OTP emitter, not by which
  opcodes have a `_TT` spelling. Outbound, exactly one does: the reverse
  link-death exit carries the dying process's active token, promoting each
  frame to `DOP_EXIT_TT` or `DOP_PAYLOAD_EXIT_TT`. `exit/2`, the reverse
  monitor-death exit, and the queued-relationship `noproc` reply are all
  emitted tokenless, because the OTP functions behind them take no token
  argument and, for monitor death, no `_TT` opcode exists at all. Inbound,
  every `_TT` form is decoded regardless; and
- every outbound exit signal (`exit/2`, reverse link-death, reverse
  monitor-death, and queued-relationship `noproc`) is emitted as the
  `DOP_PAYLOAD_*` variant when the peer negotiated `DFLAG_EXIT_PAYLOAD` and the
  legacy inline-reason op otherwise; the shared codec assigns a fixed opcode per
  variant, so the sender chooses; and
- a registered local identity is stamped on every node-bearing value sent over
  distribution, including values nested inside compound terms.

The in-process runtime is not a hostile-tenant boundary. Cookies and
distribution TLS authenticate cluster membership; they do not authorize
individual RPC calls or sandbox code received from a trusted peer.

## Public API shape

The crate root exports the pieces normally composed by `dreamvm-node`:

- `DistClient`, `DistServer`, `PeerConnection`, and `PollOutcome`;
- `DistTransport`, `DistListenerHandle`, `DistTlsConfig`, and
  `PeerVerifyMode`;
- `DistLinkTable`, `DistMonitorTable`, `DistLocalMonitorTable`, and the
  local-monitor entry and recipient types;
- `DistOutQueue`, `DistOutQueueShared`, and the default busy limit;
- `collect_dist_events` and its recipient-aware sibling; and
- `DistError` and `NodeDownCause`.

This is an internal composition crate rather than the Rust application facade.
Application code should normally use the named-node and local-cluster builders
from `dreamvm-native`.

## Runtime and layering

The crate is asynchronous and expects the caller to provide a Tokio runtime.
It does not create an executor or scheduler thread. Its DREAM dependencies are
lower-layer term, resource, error, and process-model crates; its wire
and transport dependencies are the corresponding erly crates plus rustls.

Do not move topology policy or a long-running drive loop into this crate. New
wire primitives belong here when they can be expressed without depending on a
higher-level runtime owner.

## Verification

Distribution changes need tests at the boundary they affect:

- term conversion and routing invariants use focused unit and property tests;
- connection behavior uses real loopback sockets and private EPMD instances;
- TLS tests use real handshakes and generated test certificates;
- DREAM-to-OTP behavior uses the `mise.toml`-pinned `erl`, never a mocked VM;
- deterministic ETF shapes use exact round-trip oracles; and
- transport behavior that contains random handshake challenges is checked by a
  live peer rather than a fabricated byte transcript.

`tests/cbeam_peer.rs` exercises both handshake roles against a real OTP node,
including pid creations, atom-cache reuse, and payloads large enough to
fragment. The broader node and acceptance suites cover multi-peer lifecycle,
remote links and monitors, TLS meshes, reconnect, and daemon integration.

Run the normal gate for every change:

```console
just gate
```

Use `just preflight` when a change affects live OTP interop, feature wiring, or
the tests included in the release sweep. The durable remaining work belongs in
[`docs/process/backlog.md`](../process/backlog.md); measured distribution
performance belongs in [`docs/perf/status.md`](../perf/status.md), not in this
scope document.
