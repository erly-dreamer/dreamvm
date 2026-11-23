# erly-rpc

Status: ready
Release: v0.1
Layer: 4 (same-layer DAG above `erly-erldist` per ADR 0009;
depends on `erly-symbols`, `erly-etf`, `erly-erldist`)

## What this crate is

The OTP `rpc` and `erpc` modules' wire shapes, as a sans-io
state machine that sits on top of `erly-erldist`. Encodes a
typed `rpc:call(Node, M, F, A)` / `rpc:cast(Node, M, F, A)` /
`rpc:server_call(Node, Name, ...)` / `erpc:call(Node, M, F, A)`
/ `gen_server:call({Name|Pid, Node}, Request)` into the
`DistMessage` shape `erly-erldist` already understands, and
matches inbound `DistEvent` reply messages back to the pending
caller. The legacy `rpc` family routes through the rex
`gen_server` via `RegSend`; the modern `erpc` family routes
through `SpawnRequest` / `SpawnReply` (requires the underlying
handshake to have negotiated `DFLAG_SPAWN`). Owns no sockets, no
timers, no runtime; the synchronous adapter
(`erly-erldist-blocking`, phase 4) is what drives the
underlying connection. Per ADR 0002 this is the third
protocol-crate variant of the foundation cadence, sitting at
the application-protocol tier above the wire-protocol tier.

References: `lib/kernel/src/rpc.erl` (the OTP `rex` server; our
encoded request shape `{call, M, F, A, GroupLeader}` and
`{cast, M, F, A, GroupLeader}` mirror its `handle_call` /
`handle_cast` clauses at lines 173 and 215, and the `server_call`
surface at line 619), `lib/kernel/src/erpc.erl` (the modern
`erpc:call` / `erpc:cast` path; the export of `execute_call/4`
sits at line 95, the body at line 1260 (`execute_call(Ref, M, F,
A)`), and the typed reply shape `{Ref, return, _} | {Ref, throw,
_} | {Ref, exit, _} | {Ref, error, _} | {Ref, error, _, Stack}`
is the worker's `exit(Reply)` value carried back through the
`DOP_MONITOR_P_EXIT` / `DOP_PAYLOAD_MONITOR_P_EXIT` op (21 / 28)
that the spawn-request `monitor` option arranges; the
`spawn_request` invocation at line 305 fixes the arg-list shape
as `[Res, M, F, A]` with spawn options `[{reply, error_only},
monitor]`), `lib/stdlib/src/gen.erl` (the `gen_server:call` wire
shape; the alias-mref tag `[alias | Mref]` is constructed at
line 254 and the `{Label, From, Request}` envelope is sent at
line 262, where `Label = '$gen_call'`; the alias reply path
`Alias ! {Tag, Reply}` lives at lines 549-550), and
`lib/stdlib/src/gen_server.erl` (the `cast_msg` envelope
`{'$gen_cast', Request}` at line 1826).

**OTP-23+ rpc-on-erpc note.** From OTP 23 onward `rpc:call/4,5`
delegates to `erpc:call/4,5` (`rpc.erl:492-493`,
`?RPCIFY(erpc:call(...))`); only `rpc:block_call/4,5` retains the
legacy `gen_server:call({rex, Node}, ...)` envelope
(`rpc.erl:535`). The OTP `rpc:call` *user surface* therefore
exercises the erpc / SPAWN_REQUEST wire path on modern OTP, not
the rex gen_server path. The legacy rex path is still reachable
on the wire (any caller driving `gen_server:call({rex, Node},
{call, M, F, A, GL})` produces it, and `block_call` keeps it
live), so `Rpc::call` keeps the legacy envelope as its primary
shape and `Rpc::erpc_call` exposes the modern one. Tooling that
specifically reproduces "what `rpc:call` looks like on the wire
today" reaches for `erpc_call`; tooling that hand-talks to a
named rex-like gen_server reaches for `call`.

This crate is the third in the phase-3 sequence and is by far
the smallest. It does not invent any wire shape: it composes
pre-existing `erly-erldist` `DistMessage` variants (`RegSend`
to the registered atom `rex`, `Send` for the inbound reply) with
ETF tuples that mirror what gen_server-on-OTP would produce. The
crate's value is the typed surface and the alias-matching state
table; the bytes are someone else's problem.

## Scope

A single state machine struct, `Rpc`, that holds per-call
pending state keyed on a synthesised alias-reference (legacy
path) or spawn-request reference (erpc path). The state machine
has eleven input verbs spanning three families: the legacy rex
path (`call`, `block_call`, `call_with_gleader`,
`block_call_with_gleader`, `cast`), the custom-target path
(`server_call`, `gen_server_call`), and the modern erpc path
(`erpc_call`, `erpc_call_with_options`, `erpc_cast`); one
cancellation verb (`cancel`); one event-handling verb
(`on_event`) that consumes `erly_erldist::DistEvent`s and
surfaces matched replies via `poll`; and one lifecycle verb
(`on_disconnect`) for adapter-driven nodedown handling.

### Identity sources

Per ADR 0022, every client-style crate that synthesises caller
identity exposes two constructors -- one for the **standalone**
shape (no `erly-node-blocking` present; identity is fabricated) and one
for the **Node-bound** shape (a hosting `erly-node-blocking`'s
`ProcessRegistry` is the source of truth for the local pid).

- **Standalone.** [`Rpc::new`] is the only constructor today;
  it takes a `LocalCaller { node, creation }` the caller
  fabricated and synthesises a `self_pid` against it. The pid
  is never registered with any peer, never receives mail, and
  serves only as the originator-slot value the wire format
  demands. The `block_call` Gleader divergence
  (`docs/by-design.md`) is a consequence: IO addressed to the
  fabricated pid is silently discarded.

- **Node-bound** (`Node::start_rpc`, **shipped**; hosted on
  `erly-node-blocking` per ADR 0025). When a caller is running a
  `erly_node_blocking::Node`, the Node-bound constructor allocates a real
  local pid from the Node's `ProcessRegistry`, binds erly-rpc to
  it via [`Rpc::with_self_pid`], and returns the pid + mailbox to
  the caller so they can `recv`. Reply routing lands in a real mailbox;
  `group_leader: self_pid` is no longer a no-op (IO arrives as
  messages the caller can process); peer-side
  `process_info(Pid, ...)` sees a real live pid. The constructor
  cannot live on `Rpc` itself without violating the layer rule
  (`erly-node-blocking` is layer 7, `erly-rpc` is layer 4); see ADR 0025.
  Lands when the first Node-hosted caller materialises
  (probably during Wave-4's `erly-node-blocking` buildout).

The two constructors share the rest of the public surface
(verbs, `poll`, `cancel`, `on_event`, `on_disconnect`). The
only difference is whether the state machine owns a fabricated
identity or a hosted one; state-machine logic does not branch
on which constructor was used.

### Shared types

Re-exports: the wire vocabulary `Rpc` trades in is nameable from this
crate's root, so a consumer driving the state machine does not need
direct dependencies on `erly-erldist`, `erly-etf` or `erly-symbols`:

```rust
pub use erly_erldist::{DistEvent, DistMessage, NodeDownReason};
pub use erly_etf::Term;
pub use erly_symbols::{Atom, NodeName, Pid, Ref};
```

- `pub struct RpcEnvelope { module: Atom, function: Atom, args: Term, label: &'static str }`
  -- a fully-encoded RPC call descriptor shared across all live-node
  codec siblings (`erly-net-kernel`, `erly-global`, `erly-supervisor`,
  etc.). Each sibling exposes encoder functions that return this type;
  the caller feeds it directly to `Rpc::call(env.module, env.function,
  env.args)`. Defined here so the type is identical across crates with
  no conversion overhead (ADR 0011 consolidation-sweep discipline).
- `pub trait RpcCall { type Output; type Error; fn into_envelope(self) -> RpcEnvelope; fn decode_reply(reply: Term, label: &'static str) -> Result<Self::Output, Self::Error>; }`
  and `pub trait RpcCast { fn into_envelope(self) -> RpcEnvelope; }`
  -- typed request/cast traits implemented by BIF-codec request structs so
  `BlockingClient::call` and `AsyncClient::call` drive encode + round-trip +
  decode uniformly across sync and async runtimes.
- `pub fn is_badrpc(term: &Term) -> Option<&Term>`
  -- the canonical `{badrpc, Reason}` detector. Returns `Some(reason)`
  when `term` is a 2-tuple whose first element is the atom `badrpc`;
  `None` otherwise. Every `parse_*_reply` in a live-node BIF-codec
  crate MUST call this before success-path pattern matching (per the
  `is_badrpc` pitfall in AGENTS.md). Lifted from `erly-cluster` so all
  live-node codecs share the same check rather than each duplicating it.
- `pub fn take_badrpc_reason(term: &mut Term) -> Option<Term>`
  -- the owned-reply companion. It moves `Reason` from an exact
  `{badrpc, Reason}` envelope without cloning nested term storage and
  leaves every non-envelope unchanged.

### Entry points

- `pub fn Rpc::new(local: LocalCaller, spawn_negotiated: bool) -> Rpc`
  -- builds a state machine with a synthesised local caller
  identity (the **standalone** constructor per ADR 0022). `LocalCaller { node: NodeName, creation: NonZeroU32 }` is
  what we claim on the wire as the originator pid; both fields
  must match the values negotiated by the underlying
  `Handshake`. The state machine generates fresh pids and
  references off this base; callers do not pass pids in
  themselves. `spawn_negotiated` must be `true` only when the
  underlying `Connection` negotiated `DFLAG_SPAWN` (check
  `connection.negotiated_flags().contains(DFlag::Spawn)`); the
  erpc entry points fail-fast with `SpawnNotNegotiated` when
  the flag was not present. Infallible: `LocalCaller::creation`
  is `NonZeroU32`, so the non-zero contract is enforced at the
  type level. RPC over distribution requires the EPMD-assigned
  creation so the remote `gen_server`'s reply path can find the
  calling process; `creation == 0` is the pre-distribution /
  local-encoding marker (ADR 0012) and is not a deliverable
  distribution identity; `TryFrom<&HandshakeIdentity>` rejects
  zero-creation at the `LocalCaller` construction boundary.
- `pub fn TryFrom<&HandshakeIdentity> for LocalCaller` -- the
  canonical way to produce a `LocalCaller` from a completed
  handshake. Returns `Err(ZeroCreation)` if the
  `HandshakeIdentity`'s creation field is zero; succeeds
  otherwise. The enforcement is in the caller's contract with
  `connect()`, not in `HandshakeIdentity::new` itself
  (which does not enforce non-zero; `erly-erldist` trusts the
  caller per its scope doc).
- `pub struct ZeroCreation` -- error returned by
  `TryFrom<&HandshakeIdentity> for LocalCaller` when
  `HandshakeIdentity::creation() == 0`. Unit struct; implements
  `Display` and `std::error::Error`.
- `pub fn Rpc::self_pid(&self) -> &Pid` -- exposes the
  synthesised local pid the state machine claims on the wire.
  Useful for diagnostic logging and for tests that need to
  verify which pid will appear in outbound envelopes; not
  required for normal call/cast/poll flow.
- **Node-bound construction** lives on the host crate as
  [`Node::start_rpc`](erly-node-blocking.md), per ADR 0025 (shipped). The
  signature is
  `pub fn Node::start_rpc(&mut self, peer: &NodeName, spawn_negotiated: bool) -> Result<(Rpc, NodePeerHandle, Pid, Mailbox), NodeError>`.
  It allocates a real local pid + mailbox from the Node's
  `ProcessRegistry`, binds the `Rpc` to that pid via
  [`Rpc::with_self_pid`], and returns the `Rpc`, a `NodePeerHandle`
  (the `Adapter` to drive it -- a bare `Rpc` has no transport), the
  `Pid`, and the `Mailbox` the caller `recv`s on for reply
  traffic and IO arriving via the Gleader slot. The pid is
  unregistered when the `NodePeerHandle` is dropped. The entry point cannot live on
  `Rpc` itself without violating the layer rule (`erly-node-blocking`
  is layer 7, this crate is layer 4); callers that do not own
  a Node use [`Rpc::new`] instead. The returned `Pid` has a
  real `Mailbox`, so replies land in addressable storage and
  `group_leader: self_pid` becomes meaningful (IO arrives as
  messages, not silent drops).
- `pub fn Rpc::call(&mut self, module: Atom, function: Atom, args: Term) -> (PendingId, DistMessage)`
  -- synthesises a fresh alias-reference, records pending state
  under it, and returns the `DistMessage::RegSend` ready to feed
  to `Connection::send`. The returned `PendingId` is what the
  caller polls. The wire shape is:
  - `RegSend { from: SelfPid, to_name: atom("rex"),
    message: {'$gen_call', {SelfPid, [alias | Mref]},
                          {call, M, F, A, SelfPid}} }`
  - The fifth element of the rpc request (`Gleader` in OTP) is
    set to the synthesised caller pid; use `call_with_gleader`
    to supply a specific group-leader pid.
  - The improper-list tag `[alias | Mref]` is encoded via
    `erly-etf`'s improper-list path with `Tail = Mref`.
- `pub fn Rpc::block_call(&mut self, module: Atom, function: Atom, args: Term) -> (PendingId, DistMessage)`
  -- same envelope as `call` but with the `block_call` request
  tag (`rpc.erl:201`). Instructs the remote rex server to run the
  function synchronously, blocking the gen_server loop for the
  duration. Useful for serialising work through rex when strict
  sequencing is required; callers should use `call` unless
  the global-block semantics are explicitly needed. The wire
  shape is:
  - `RegSend { from: SelfPid, to_name: atom("rex"),
    message: {'$gen_call', {SelfPid, [alias | Mref]},
                          {block_call, M, F, A, SelfPid}} }`
  - Returns `(PendingId, DistMessage)` and is polled the same way
    as `call`.
- `pub enum GleaderSlot { Pid(Pid), SendStdoutToCaller(Pid) }`
  -- the two group-leader shapes OTP's `rpc.erl` accepts for the
  fifth element of a `{call, M, F, A, Gleader}` request tuple.
  `Pid(p)` encodes as a bare pid (the standard case: rex calls
  `group_leader(p, self())`). `SendStdoutToCaller(p)` encodes as
  the 2-tuple `{send_stdout_to_caller, p}`, which OTP uses for
  hidden C-nodes: rex spawns a `cnode_call_group_leader` process
  that forwards stdout to `p` before sending the reply, ensuring
  all output is delivered before the response arrives
  (`rpc.erl:179-189`, `set_group_leader/1` at `rpc.erl:327-328`).
- `pub fn Rpc::call_with_gleader(&mut self, gleader: GleaderSlot, module: Atom, function: Atom, args: Term) -> (PendingId, DistMessage)`
  -- same envelope as `call` but the fifth element (`Gleader`
  in OTP) is encoded from the caller-supplied `gleader` slot.
  `GleaderSlot::Pid(p)` produces a bare pid; `GleaderSlot::
  SendStdoutToCaller(p)` produces `{send_stdout_to_caller, p}`
  (`rpc.erl:179-189`). The remote rex worker sets its group
  leader accordingly, routing IO to a process the caller
  controls. Returns `(PendingId, DistMessage)` and is polled
  the same way as `call`.
- `pub fn Rpc::block_call_with_gleader(&mut self, gleader: GleaderSlot, module: Atom, function: Atom, args: Term) -> (PendingId, DistMessage)`
  -- same as `block_call` but with the caller-supplied `gleader`
  slot in the Gleader position rather than `self_pid`. Mirrors
  the `call` / `call_with_gleader` split for the blocking
  variant: the remote rex worker sets its group leader from the
  encoded slot, so IO produced during the synchronous call is
  routed as the caller directs. Wire shape (`rpc.erl:201`):
  - `RegSend { from: self_pid, to_name: atom("rex"),
    message: {'$gen_call', {self_pid, [alias | Mref]},
                          {block_call, M, F, A, gleader_term}} }`
    where `gleader_term` is `Pid` or `{send_stdout_to_caller, Pid}`
    per the `GleaderSlot` variant.
  - Returns `(PendingId, DistMessage)` and is polled the same
    way as `block_call`.
- `pub fn Rpc::cast(&self, module: Atom, function: Atom, args: Term) -> DistMessage`
  -- builds the fire-and-forget cast variant. Same `RegSend`
  envelope, payload `{'$gen_cast', {cast, M, F, A, Gleader}}`.
  `Gleader` is the pid configured by `set_default_gleader`, or
  `SelfPid` when no override is configured. Returns no
  `PendingId`; the state machine has nothing to match.
- `pub fn Rpc::server_call(&mut self, server_name: Atom, reply_wrapper: Term, msg: Term) -> (PendingId, DistMessage)`
  -- direct send to a named process with the OTP `rpc:server_call`
  shape, *not* a `$gen_call` envelope. Per `rpc.erl:627-641`, the
  wire shape is the raw send `{Name, Node} ! {self(), Msg}` with
  the reply matched as `{ReplyWrapper, Node, Reply}`. The remote
  process is responsible for sending the reply in that form
  (`rpc:server_call` is OTP's lightweight pattern for talking to a
  custom server that does not use `gen_server`). The encode-side
  shape erly produces is therefore:
  - `RegSend { from: self_pid, to_name: server_name,
    message: {self_pid, msg} }`
  - The match arm watches for `Send { to: self_pid, message:
    {reply_wrapper, peer_node, reply} }` rather than the
    alias-mref envelope. The pending entry stores the
    `reply_wrapper` so the match parser can identify the reply;
    the peer node field is accepted as part of the OTP
    `rpc:server_call` reply shape but is not stored in the
    pending entry.
  - Note: the legacy gen_server / `$gen_call` variant that was
    previously documented here is *not* what `rpc:server_call`
    does -- a tool targeting an arbitrary gen_server by name
    reaches for `gen_server_call` (below) instead.
  - Returns `(PendingId, DistMessage)` and is polled the same
    way as `call`.
- `pub fn Rpc::gen_server_call(&mut self, target: GenServerTarget, request: Term) -> (PendingId, DistMessage)`
  -- direct `gen_server:call` to a named or pid-targeted process,
  bypassing the rex `{call, M, F, A, Gleader}` envelope entirely.
  The caller passes the raw `Request` term that the remote
  gen_server will receive in its `handle_call/3` callback. Useful
  for tools that need to talk to ets servers, dbg, or any custom
  gen_server without routing through rex. Wire shape (per
  `gen.erl:254-262`):
  - For `GenServerTarget::Named(name)`:
    `RegSend { from: self_pid, to_name: name,
    message: {'$gen_call', {self_pid, [alias | Mref]},
                          Request} }`
  - For `GenServerTarget::Pid(pid)`:
    `Send { to: pid,
    message: {'$gen_call', {self_pid, [alias | Mref]},
                          Request} }`
  - Returns `(PendingId, DistMessage)` and is polled the same
    way as `call`.
- `pub fn Rpc::erpc_call(&mut self, module: Atom, function: Atom, args: Vec<Term>) -> Result<(PendingId, DistMessage), SpawnNotNegotiated>`
  -- erpc-style call. Routes via `DistMessage::SpawnRequest`
  instead of the legacy rex gen_server. Lower latency on the
  happy path and surfaces guaranteed process-creation
  notification via `SpawnReply`. Requires the underlying
  connection to have negotiated `DFLAG_SPAWN` at handshake;
  otherwise returns `Err(SpawnNotNegotiated)`.

  OTP's source-level `erpc:call/4` invokes
  `spawn_request(N, ?MODULE, execute_call, [Res, M, F, A],
  [{reply, error_only}, monitor])` (per `erpc.erl:305` and the
  arity-4 entry at `erpc.erl:1260`), but `spawn_request/4`'s BIF
  body strips local-control options (`{reply, _}`, `reply_tag`)
  before the SpawnRequest hits the wire -- see
  `erts/emulator/beam/dist.c:5826-5984` and the
  `rm_opts++` accounting at line 5959. erly-rpc matches the
  *wire* shape, not the source-level shape:

  - `SpawnRequest { request_id: synthesised Reference,
    from: self_pid, group_leader: self_pid,
    module: atom("erpc"), function: atom("execute_call"),
    arity: 4,
    arg_list: [result_ref, module, function, args],
    options: [monitor] }`
  - `result_ref` is a *second* `Reference` distinct from the
    spawn `request_id`. OTP uses two refs deliberately: the
    `request_id` correlates `SpawnReply`, the `result_ref`
    correlates the worker's reply tuple. Both must be tracked
    locally and matched independently.
  - Two-stage match path (see Pending-state shape below). The
    peer ALWAYS emits a `SpawnReply::Spawned` on success
    (erly's wire shape does not carry `{reply, error_only}`,
    and even if it did the peer's parser would consume it
    locally), so the state machine advances
    `AwaitingSpawn -> AwaitingExecute` on receipt. The worker's
    `exit(Reply)` then arrives as a `MonitorPExit` carrying one
    of the typed reply tuples `{result_ref, return, V}` /
    `{result_ref, throw, T}` / `{result_ref, exit, R}` /
    `{result_ref, error, R}` / `{result_ref, error, R, Stack}`,
    which resolves the pending. `SpawnReply::Error` fires only
    when the peer rejected the spawn outright (no worker was
    created); erly resolves directly to Ready with the
    failure term. A peer-down `noconnection` arrives via the
    monitor path as `ErpcReply::Down`.
- `pub fn Rpc::erpc_call_with_options(&mut self, module: Atom, function: Atom, args: Vec<Term>, options: &ErpcOptions) -> Result<(PendingId, DistMessage), SpawnNotNegotiated>`
  -- as `erpc_call`, with caller-supplied `ErpcOptions` populating
  the `group_leader`, link flag, priority, and max-heap-size
  options on the `SpawnRequest`. Monitor is always set (mandatory
  for the erpc reply mechanism). `timeout_hint` is recorded for
  observability only; the sans-io state machine has no clock, and
  the adapter remains the timeout authority.
- `pub fn Rpc::erpc_cast(&mut self, module: Atom, function: Atom, args: Vec<Term>) -> Result<DistMessage, SpawnNotNegotiated>`
  -- fire-and-forget erpc variant. Same `SpawnRequest` envelope
  with an empty options list on the wire. OTP's source-level
  `erpc:cast/4` invokes `spawn_request` with `[{reply, no}]`
  (per `erpc.erl:1247-1248`), but the BIF strips that option
  locally before transmission (`dist.c:5959`); erly mirrors
  the wire shape, not the source shape. No pending state is
  recorded. Requires `DFLAG_SPAWN`.
- `pub fn Rpc::cancel(&mut self, id: PendingId) -> Status`
  -- mark a pending as cancelled. The state machine stops
  tracking it and returns its prior status (`Pending` if
  cancelled mid-flight, `Ready(_)` if a reply already arrived
  and was queued but not yet polled, `Unknown` otherwise). Per
  the sans-io principle the state machine cannot prevent the
  remote response from arriving; a later inbound reply whose
  alias matches a cancelled id is dropped silently. Cancellation
  is a caller-facing book-keeping affordance, not a wire-level
  action (Erlang's `gen_server` protocol has no "abort this
  call" message; the alias is the only de-multiplexing key).
  Race posture: a reply that arrives *during* the `cancel` call
  is impossible by construction in a sans-io state machine
  (single-threaded `&mut self` access); a reply that has already
  been observed via `on_event` and queued as `Ready` is what
  cancel returns as `Ready(_)`; a reply that arrives *after*
  cancel finds the pending entry already removed (the indices
  were cleaned at cancel time) and is silently dropped at the
  index-miss arm. There is no race window because there is no
  concurrent observer.
- `pub fn Rpc::on_event(&mut self, event: DistEvent) -> Option<PendingId>`
  -- inspects an inbound event from `Connection::feed_bytes`
  and matches against pending calls. The event is taken **by
  value**: every reply shape carries the caller's result term,
  and ownership lets the state machine move that term into the
  pending entry rather than deep-copy it out of a borrow on
  every reply. Adapters hand out `Vec<DistEvent>` from `poll`,
  so drive loops already own what they feed here -- iterate
  `for ev in events`, not `&events`. A loop that also needs to
  inspect the event (for `DistEvent::Closed`, typically) reads
  what it needs before the call, or uses `close_reason()`
  after it. Seven event shapes are
  recognised (see `state.rs` `Rpc::on_event`):
  1. `DistEvent::Closed` -- the dist channel has closed. The
     handler calls `self.on_disconnect()` internally, draining
     all pending state. Returns `None` (no specific pending id
     matched; all of them are now drained). Callers driving
     `Rpc` through generic `drive_pending`-style loops surface
     this as `Status::Unknown` on subsequent `poll(id)` calls
     -- the natural "peer went down" signal.
  2. `DistMessage::AliasSend { alias, message: {[alias|Mref],
     Reply}, .. }` -- the canonical OTP path. `gen:reply/2` for
     an alias-tagged `From` does `Alias ! {Tag, Reply}` (`gen.
     erl:549-550`); on the wire that is `DOP_ALIAS_SEND` (op 33),
     gated on `DFLAG_ALIAS`.
  3. `DistMessage::AltactSigSend { to: Alias(alias), is_exit:
     false, payload, .. }` -- the modern OTP-28+ path
     (`DOP_ALTACT_SIG_SEND`, op 37). When `DFLAG_ALTACT_SIG` is
     negotiated a peer delivers alias-targeted message signals as
     op 37 instead of op 33. Correlation is identical to the
     op-33 path; exit signals (`is_exit: true`) fall through to
     `None`.
  4. `DistMessage::Send { to: SelfPid, message }` -- the legacy
     path used by older OTP releases or tooling that lacks
     `DFLAG_ALIAS`. Handles two message shapes: `{[alias|Mref],
     Reply}` (alias-mref reply) and `{reply_wrapper, Node,
     Reply}` (three-tuple server_call reply). Falls through on
     any other shape.
  5. `DistMessage::SpawnReply { request_id, result, .. }` --
     the spawn-side resolution of an `erpc_call` / `erpc_cast`.
     Two cases: `SpawnReply::Spawned` advances the entry from
     `AwaitingSpawn` to `AwaitingExecute` (the worker pid is
     captured but the pending is NOT resolved yet); the actual
     reply lands later via the monitor path. `SpawnReply::Error
     { reason }` resolves the entry to `Ready(reason)` directly
     and returns the `PendingId` (the caller's `poll` will see
     the `{erpc, Reason}` shape erpc surfaces for spawn failures).
     The successful spawn is observed instead via the
     monitor-down arm below.
  6. `DistMessage::MonitorP { to: Pid(SelfPid), .. }` -- a peer
     monitors our synthesised self_pid. Because self_pid has no
     real mailbox, OTP's `noproc` behaviour is mirrored: a
     `MonitorPExit { reason: noproc }` is immediately queued to
     the outbound channel so callers like `io:format` that monitor
     the group-leader pid receive their `'DOWN'` promptly. Returns
     `None` (no pending id resolved; the auto-reply is queued via
     `take_outbound`).
  7. `DistMessage::MonitorPExit { ref: request_id, reason }` or
     `DistMessage::PayloadMonitorPExit { ref: request_id, reason
     }` -- the worker has exited; `reason` carries the
     `{result_ref, ResultTag, Reply}` (or 4-element error+stack)
     tuple the worker's `exit(Reply)` produced. Matches an
     `AwaitingExecute` (or `AwaitingSpawn` when `{reply,
     error_only}` skipped the spawn-reply success path) pending
     by `request_id`; `handle_monitor_exit` first verifies the
     embedded `result_ref` matches the entry's stored
     `result_ref` (ignoring the event when it does not, so a
     stale or unrelated MonitorPExit cannot resolve the
     pending), then resolves the entry to `Ready` carrying
     `reason` verbatim. The state machine does not decode it:
     the caller passes the term to `ErpcReply::parse`, which
     destructures it into `Return(_)`, `Throw(_)`, `Exit(_)`,
     `Error(_)`, or `Error4 { reason, stack }`. A
     `noconnection` reason (the underlying dist channel broke
     between spawn and reply) surfaces as `ErpcReply::Down(_)`.
     OTP-23+ peers can emit either op 21 (plain
     `MONITOR_P_EXIT` with the reason in the control tuple) or
     op 28 (`PAYLOAD_MONITOR_P_EXIT` with the reason in a
     separate payload term); both are handled identically here.
  Other event shapes are ignored (returns `None`); they belong
  to the caller.
- `pub fn Rpc::poll(&mut self, id: PendingId) -> Status`
  -- returns the current status of a pending. `Pending` if the
  alias is unmatched; `Ready(Term)` if a matching reply was
  observed (the entry is removed on read); `Unknown` if the id
  was never registered or has already been polled to completion.
- `pub fn Rpc::on_disconnect(&mut self) -> Vec<PendingId>`
  -- drains all in-flight awaiting entries (`Awaiting`,
  `ServerCallAwaiting`, `AwaitingSpawn`, `AwaitingExecute`),
  clears the alias and spawn indices, and returns the drained
  `PendingId`s in ascending order. `Ready` entries are
  preserved -- a reply that arrived before the disconnect
  remains pollable, mirroring OTP `gen:call`'s
  reply-wins-over-DOWN precedence (see `gen.erl:181-194`).
  Called by the adapter when the underlying connection closes
  (nodedown). Callers iterate the returned ids and clean up
  application-side state; polling a drained id returns
  `Status::Unknown`.
- `pub fn Rpc::with_self_pid(local: LocalCaller, spawn_negotiated: bool, self_pid: Pid) -> Rpc`
  -- the Node-bound constructor. Binds the state machine to a
  caller-supplied `self_pid` (a real local pid from the Node's
  `ProcessRegistry`) rather than synthesising one. Used by
  `erly-node-blocking`'s `Node::start_X` family per ADR 0025.
  The reference namespace is drawn from the same global counter
  as `Rpc::new`, so references never collide across `Rpc`s.
- `pub fn Rpc::set_default_gleader(&mut self, gleader: Option<Pid>)`
  -- sets the default group-leader pid used for the Gleader slot
  in `call` / `block_call` when the caller does not supply one
  explicitly. Wrappers that produce IO (profilers, etc.) point
  this at the peer-side `user` pid after connecting so profiler
  output is routed to the right destination. `None` restores the
  synthesised `self_pid` as the Gleader.
- `pub fn Rpc::take_outbound(&mut self) -> Option<DistMessage>`
  -- pull the next outbound auto-reply queued by the state machine.
  Driver loops call this after every `on_event` and feed each
  returned message to the adapter's `send`. The only shape
  produced today is a `MONITOR_P_EXIT` answering a peer
  `MONITOR_P` against the synthesised `self_pid`. FIFO drain.
- `pub fn Rpc::has_pending_alias(&self, alias: &Ref) -> bool`
  -- whether `alias` maps to an outstanding (not-yet-resolved)
  RPC call. Used by transport routers (e.g.
  `erly-node-blocking`'s `is_rpc_reply`) to decide whether an
  inbound `AliasSend` is an RPC reply for this client or
  unrelated alias traffic.
- `pub fn Rpc::close_reason(&self) -> Option<&NodeDownReason>`
  -- the reason the underlying connection closed, if known.
  Set by `on_event(DistEvent::Closed)`. Drive loops check this
  after processing a batch to short-circuit before feeding
  further adapter errors; post-close calls surface a consistent
  `NodeDown`-shaped error.

### Identity types

- `LocalCaller { node: NodeName, creation: NonZeroU32 }` -- the
  local identity the state machine claims on the wire. `node`
  and `creation` must match what the underlying handshake
  negotiated (`HandshakeIdentity::node_name` and
  `HandshakeEvent::HandshakeComplete::peer.creation`'s
  *acceptor-side* counterpart -- the local creation, surfaced
  via a future `Handshake::local_identity()` accessor or
  stored by the caller alongside the `Connection`). The
  `NonZeroU32` field enforces the non-zero contract at the
  type level; use `TryFrom<&HandshakeIdentity> for LocalCaller`
  to construct from a completed handshake.
- `Atom`, `Pid`, `Reference`, `Term` from `erly-symbols` and
  `erly-etf`. The state machine constructs `Pid` and
  `Reference` values internally (one Pid per `Rpc`; one
  `Reference` per pending call).
- `DistMessage` from `erly-erldist`. The state machine's
  outputs are `DistMessage::RegSend`, `DistMessage::Send`, or
  `DistMessage::SpawnRequest` values (the latter when erpc is
  in use); its inputs are
  `DistEvent::Message(DistMessage::AliasSend { .. })` (the
  canonical OTP-28 reply path for legacy `call`),
  `DistEvent::Message(DistMessage::Send { .. })` (the legacy
  `[alias|Mref]` reply path for older peers and the
  `rpc:server_call` `{ReplyWrapper, Node, Reply}` arm),
  `DistEvent::Message(DistMessage::SpawnReply { .. })` (the
  erpc spawn outcome: `Spawned` advances the pending to
  `AwaitingExecute`, `Error` resolves directly to `Ready`), and
  `DistEvent::Message(DistMessage::MonitorPExit { .. })` /
  `DistEvent::Message(DistMessage::PayloadMonitorPExit { .. })`
  (the erpc execute-reply carrier per ops 21 / 28). No raw
  bytes cross the surface; the underlying `Connection` is
  what touches the wire.
- `GenServerTarget` -- `Named(Atom) | Pid(Pid)`. Discriminates
  the wire shape `gen_server_call` produces (`RegSend` vs
  `Send`).
- `ErpcOptions { link, group_leader, priority,
  max_heap_size, timeout_hint }` -- the options bag passed to
  `erpc_call_with_options`. `monitor` is always set on the wire
  (mandatory for the erpc reply mechanism; OTP's
  `spawn_request/4` carries `monitor` unconditionally for
  `erpc:call`). `priority` is one of `normal | low | high |
  max`. `timeout_hint` is observability-only (the state machine
  has no clock; the adapter enforces).
- `ErpcReply` -- the typed result-tag surface from the
  worker's `exit(Reply)` tuple: `Return(Term) | Throw(Term) |
  Exit(Term) | Error(Term) | Error4 { reason: Term, stack:
  Term } | Down(Term)`. The five tagged variants mirror the
  shapes the OTP-side `execute_call/4` constructs at
  `erpc.erl:1262-1274`: `{Ref, return, V}`, `{Ref, throw, T}`,
  `{Ref, exit, R}`, `{Ref, error, {erpc, _}}` (arg-error path),
  and `{Ref, error, R, Stack}` (non-arg-error path; carries the
  trimmed stack). The `Down` variant covers monitor-down
  reasons that are *not* a tagged result tuple -- chiefly
  `noconnection` when the dist channel broke between spawn and
  reply.
  `ErpcReply::parse(Term) -> ErpcReply` consumes the raw
  worker-exit-reason term the state machine stored in
  `Status::Ready`. It moves the payload into the returned
  variant and hands an unrecognised shape back whole as
  `Down(Term)`; every erpc call funnels its result through
  here, so a borrowing signature would deep-copy the entire
  result and stack trace on each one. The mismatch arms need
  the original term back rather than a typed error, which is
  why the extraction is local rather than one of `erly-etf`'s
  `into_*` helpers.

### Pending-state shape

```text
Rpc {
    self_pid: Pid,               // synthesised once per Rpc from LocalCaller
    self_node_atom: Atom,        // derived from LocalCaller::node
    self_creation: NonZeroU32,   // mirrored from LocalCaller::creation
    spawn_negotiated: bool,      // DFLAG_SPAWN from handshake
    next_alias_counter: u64,     // monotonic; feeds Reference id+serial
    next_pending_id: u64,
    pending: HashMap<PendingId, PendingEntry>,
    alias_index: HashMap<Ref, PendingId>,
    spawn_index: HashMap<Ref, PendingId>,  // erpc request_id -> pending
}
// erpc `result_ref` is stored on the AwaitingSpawn / AwaitingExecute
// pending entry (validated against the embedded ref in the monitor-exit
// reason). No reverse index is kept -- the spawn_index already routes
// inbound events to the pending, and the stored result_ref is then
// validated O(1) from the entry.

enum PendingEntry {
    // Legacy gen_server / rex path. The alias is stored so cancel can
    // drop the alias_index entry in O(1) (mirrors the spawn path's
    // request_id storage).
    Awaiting { alias: Reference },
    // rpc:server_call path: awaiting a {reply_wrapper, Node, Reply}
    // 3-tuple delivered as Send { to: self_pid, .. }. The stored
    // reply_wrapper is matched against message[0] to authenticate the reply.
    ServerCallAwaiting { reply_wrapper: Term },
    // erpc path. Two-state lifecycle: SpawnRequest goes out, peer
    // emits a SpawnReply::Spawned that advances the entry to
    // AwaitingExecute (carrying the worker pid for diagnostic
    // value), and the worker's MonitorPExit later resolves to
    // Ready. SpawnReply::Error short-circuits straight to Ready
    // (the peer rejected the spawn outright; no worker exists).
    AwaitingSpawn { request_id: Reference, result_ref: Reference },
    AwaitingExecute { request_id: Reference, result_ref: Reference, worker: Pid },
    Ready { reply: Term },
}

pub struct PendingId(u64);

pub enum Status {
    Pending,
    Ready(Term),
    Unknown,
}
```

The erpc state machine tracks the call across the spawn ->
worker-exit lifecycle. After `erpc_call` produces a
`SpawnRequest`, the entry sits in `AwaitingSpawn`. The peer
sends a `SpawnReply::Spawned` carrying the worker pid (erly's
wire-shape options do not include `{reply, error_only}` --
that source-level option is stripped by OTP's BIF before
transmission, see `dist.c:5959`); the state machine advances
the entry to `AwaitingExecute`. The worker's `exit(Reply)`
then arrives as a `MonitorPExit` (op 21) or
`PayloadMonitorPExit` (op 28) carrying the typed
`{result_ref, Tag, Reply}` (or 4-tuple error+stack) tuple as
its reason, which resolves the entry to `Ready` with the
matched `ErpcReply`. `SpawnReply::Error` short-circuits
straight to `Ready` with the failure term (no worker exists;
the peer rejected the spawn). A
`noconnection` exit reason from the monitor arm surfaces
as `ErpcReply::Down(noconnection)`. Cancellation removes the
pending entry and its alias / spawn / monitor index entries
in one pass, so a reply that arrives after `cancel` finds
nothing to match and is silently dropped at the index-miss
arm of `on_event` -- no tombstone state, no out-of-band wire
action, no per-cancel memory residue.

The `self_pid` is synthesised at `Rpc::new` time and reused for
every call. OTP's rex does not monitor the caller pid (the
synchronous reply path uses `From ! {[alias|Mref], Reply}`
directly without monitoring; see `rpc.erl:191` and
`gen.erl:262`), so the pid does not need to correspond to a
real local process. Each call gets a fresh `Reference` (the
alias-mref); the wire surfaces it as a `Reference` ETF term and
we wrap it in an improper list at encode time.

### `Status` semantics

- `Pending` -- the pending was registered and no reply has
  been observed yet.
- `Ready(Term)` -- a reply was matched; the entry is removed
  on read so a second `poll` of the same id returns `Unknown`.
  Callers that need persistent results store the `Term`
  themselves. A failed remote call surfaces here too, as a
  `Term` matching `{badrpc, _}` (rex's `rpcify_exception` path
  at `rpc.erl:540-563` collapses every remote failure into
  this shape); we do not introduce a typed `Status::BadRpc`
  variant because the discrimination belongs in the caller's
  reply parser, not the wire-protocol state machine.
- `Unknown` -- the `PendingId` was either never issued or has
  already been polled-and-cleared. We do not distinguish the
  two: the caller's lifecycle should not produce stale ids.

No generic `RpcError` is introduced at this layer; the typed
errors live one tier down (`erly_erldist::DistError` for wire
problems) and one tier up (the adapter's timeout / nodedown
handling). The state machine produces `Pending`-or-`Ready`
plus a single validation failure that surfaces on the encode
path: the erpc entry points return `Err(SpawnNotNegotiated)`
when the underlying handshake did not include `DFLAG_SPAWN`;
the legacy `call` / `block_call` paths are unaffected and
remain interoperable with peers that lack the flag. `Rpc::new`
is infallible because `LocalCaller::creation` is `NonZeroU32`;
the non-zero contract is enforced at the `LocalCaller`
construction boundary via `TryFrom<&HandshakeIdentity>`.

### Cross-references

- `erly-cluster-fanout` is the canonical pattern for driving
  multiple `Rpc` instances over a connection pool (one `Rpc`
  per peer). Callers fanning a single logical call across N
  peers compose `Rpc::call` / `Rpc::erpc_call` from
  `erly-rpc` with the pool's per-peer routing in
  `erly-dist-pool-blocking`; erly-rpc itself stays per-connection.

## Out of scope

### Out of domain

- **`rpc:multicall`, `rpc:sbcast`, `rpc:abcast`,
  `rpc:eval_everywhere`.** Multi-node orchestration. These
  verbs fan out a single call across multiple nodes and
  aggregate the results. The erly-rpc shape is
  per-connection: one `Rpc` per `Connection`. Multi-connection
  fan-out lives in `erly-cluster-fanout`, which composes
  multiple `erly-erldist` connections via `erly-dist-pool-blocking`
  and drives a per-peer `erly-rpc::Rpc` instance for each.
  erly-rpc owns the per-connection wire shape; multi-
  connection fan-out is not its concern.
- **Timeout enforcement.** The state machine has no clock.
  `rpc:call(N, M, F, A, Timeout)` is implemented in OTP by
  `do_srv_call` at `rpc.erl:565-585`, which uses
  `gen_server:call/3`'s built-in timeout. Our equivalent
  lives in the adapter: a deadline wheel that, when expired,
  removes the pending entry and signals the caller.
  Documented here so the adapter scope doc cross-references
  it. A sans-io state machine with no clock cannot enforce
  timeouts; this is a principled sans-io cut, not a deferral.
- **Salsa, async, logging.** Per ADRs 0002 and 0003 the
  state machine stays sans-io and `Send + Sync + 'static`.
  Salsa belongs in adapter crates; async runtime adoption is
  banned in foundation and protocol crates; logging is the
  adapter's concern.
- **`erpc:multicall` fan-out.** Multi-node parallel spawn-and-
  collect is multi-connection orchestration, which lives in
  `erly-cluster-fanout`. An `erly-cluster-fanout` caller
  wanting erpc semantics over multiple connections composes
  `Rpc::erpc_call` per peer rather than reaching for a
  multicall verb on `Rpc` itself.
- **Streaming / multi-message reply patterns.** OTP's `rpc`
  and `erpc` protocols are strictly single-reply per call.
  Servers that emit multiple `Send`s to the alias for one
  logical call (progress messages, partial replies) belong
  to higher-layer protocols built on top of `gen_server`,
  not to the rpc/erpc wire shapes this crate models.

### Deferred (with engineering reason)

- **Send-all-then-poll batching.** A caller firing many
  calls in quick succession could benefit from a
  `Rpc::call_batch(&[(M, F, A)])` returning
  `Vec<(PendingId, DistMessage)>` to reduce per-call
  `HashMap::insert` overhead. Engineering reason for deferral:
  profile-driven; the per-call `HashMap` cost is not
  demonstrable as a bottleneck without a warm-path workload
  (e.g. a custom node-scanning client driving many concurrent
  RPCs) and a benchmark that has not been built.
- **Oracle reply-match coverage.** The v0.1 oracle pins
  the encode side only (bytes OTP emits when calling into
  rex). Promoting the legacy match path to an oracle scenario
  requires the probe to construct and send the reply envelope
  back to erly's fake node over the reverse connection direction.
  *Engineering reason:* the probe must know the synthesised
  `[alias|Mref]` reference erly emitted in the outbound
  `RegSend`, which requires the probe to capture erly's outbound
  bytes, extract the reference, and reply with a matching
  `DOP_ALIAS_SEND` or `DOP_SEND` carrying `{[alias|Mref],
  Reply}` back across the same session. The `gen-rpc-oracle`
  harness is presently unidirectional (it captures OTP-emitted
  bytes toward erly, not erly-emitted bytes toward a fake peer);
  adding the reverse direction is a concrete xtask session
  change. The unit tests already cover the alias-mref match
  shape against hand-built inputs; the erpc scenario covers the
  modern reply path end-to-end.
- **`{badrpc, _}` and `nodes/0` empty-list oracle scenarios.**
  These exercise the reply-parsing path, which is unit-tested
  already. *Engineering reason:* both shapes arrive as ordinary
  `DOP_SEND { to: self_pid, message: ... }` replies and require
  the same reverse-direction probe plumbing as the legacy
  reply-match entry above. Lands alongside the reply-side
  oracle extension.
- **Async request shapes (`rpc:async_call`, `rpc:nb_yield`,
  `rpc:yield`).** These are naming aliases over the same wire
  shape as `erpc:call`'s SPAWN_REQUEST envelope; the only
  difference is the caller driving the receive manually. The
  erly-rpc surface is already async by construction
  (`(PendingId, DistMessage)` / `Status::Pending`); adding
  `async_call` as a distinct verb introduces zero new wire
  shape. Whether to ship the aliases is a name-level parity
  question with the OTP `rpc` module, not a completeness gap;
  `erpc_call` plus `poll` covers the same workflow today.

## Definition of done for v0.1

- Every entry-point signature in Scope (`Rpc::new`,
  `self_pid`, `call`, `block_call`, `call_with_gleader`,
  `block_call_with_gleader`, `cast`, `server_call`,
  `gen_server_call`, `erpc_call`, `erpc_call_with_options`,
  `erpc_cast`, `cancel`, `on_event`, `poll`, `on_disconnect`)
  and every type in Identity types / Pending-state shape
  (including `GenServerTarget`, `GleaderSlot`, `ErpcOptions`,
  `ErpcReply`) exists with the documented signature. No `panic!` on user
  input; no `unwrap` outside tests.
- Wire-shape parity with what OTP's `rpc:call` / `rpc:cast`
  emit:
  - Outbound `call`: `RegSend { from: self_pid, to_name:
    atom("rex"), message: {'$gen_call', {self_pid,
    [alias | Mref]}, {call, M, F, A, self_pid}} }`.
  - Outbound `block_call`: same envelope as `call` with
    `block_call` as the request tag.
  - Outbound `call_with_gleader`: same envelope as `call`
    with the Gleader slot encoded from the `GleaderSlot` arg:
    `Pid(p)` -> bare pid; `SendStdoutToCaller(p)` ->
    `{send_stdout_to_caller, p}` (`rpc.erl:179-189`).
  - Outbound `cast`: `RegSend { from: self_pid, to_name:
    atom("rex"), message: {'$gen_cast', {cast, M, F, A,
    Gleader}} }`, where `Gleader` is the configured default
    group leader or `self_pid`.
  - Outbound `server_call`: `RegSend { from: self_pid, to_name:
    server_name, message: {self_pid, Msg} }` per `rpc.erl:633`
    (the raw `{Name, Node} ! {self(), Msg}` shape, not the
    `'$gen_call'` envelope).
  - Outbound `gen_server_call(Named, _)`: `RegSend { from:
    self_pid, to_name: name, message: {'$gen_call', {self_pid,
    [alias | Mref]}, Request} }`.
  - Outbound `gen_server_call(Pid, _)`: `Send { to: pid,
    message: {'$gen_call', {self_pid,
    [alias | Mref]}, Request} }`.
  - Outbound `erpc_call`: `SpawnRequest { request_id, from:
    self_pid, group_leader: self_pid, module: atom("erpc"),
    function: atom("execute_call"), arity: 4, arg_list:
    [result_ref, M, F, A], options: [monitor] }`. OTP strips
    the source-level `{reply, error_only}` option in the BIF
    before transmission (`dist.c:5959`); erly mirrors the
    wire shape. `result_ref` is a fresh `Reference` distinct
    from the spawn `request_id`; the state machine tracks both.
  - Outbound `erpc_cast`: `SpawnRequest` driving
    `erpc:execute_cast/3` (`erpc.erl:1284`); no `result_ref`
    is allocated and no pending entry is recorded.
  - Inbound match (legacy): a `Send { to: self_pid, message:
    {[alias | Mref], Reply} }` where `Mref` matches a
    pending alias.
  - Inbound match (erpc spawn outcome): a `SpawnReply {
    request_id, result }` where `request_id` matches an
    `AwaitingSpawn` pending. `result: Spawned(worker_pid)`
    advances the entry to `AwaitingExecute` (captures the
    worker pid; pending is NOT yet resolved). `result:
    Error(reason)` resolves directly to `Ready(reason)` (the
    peer rejected the spawn).
  - Inbound match (erpc execute): a `MonitorPExit { ref:
    request_id, reason }` or `PayloadMonitorPExit { ref:
    request_id, reason }` where `request_id` matches an
    `AwaitingSpawn` / `AwaitingExecute` pending and `reason`
    is a `{result_ref, Tag, Reply}` (or `{result_ref, error,
    Reason, Stack}`) tuple whose `result_ref` matches the
    entry's stored `result_ref`; resolves to `Ready` with the
    typed `ErpcReply`.
  - `cancel`: removes the pending entry and its alias / spawn
    / monitor index entries, returns the prior status. Later
    inbound replies for that id find nothing to match and are
    silently dropped at the index-miss arm.
  - `on_disconnect`: drains all in-flight awaiting entries
    (`Awaiting`, `ServerCallAwaiting`, `AwaitingSpawn`,
    `AwaitingExecute`), clears both indices, returns the drained
    ids in ascending order. `Ready` entries are preserved -- a
    reply that arrived before the disconnect remains pollable,
    mirroring OTP `gen:call`'s reply-wins-over-DOWN precedence.
- Captured byte-stream fixtures committed under
  `crates/erly-rpc/tests/fixtures/`: entries in
  `rpc_oracle.toml` covering four `rpc:call` shapes (atom-
  args + empty-list, small-integer arg, nested-list arg,
  charlist arg), one `rpc:cast`, one `rpc:server_call` to a
  custom-named gen_server, and a round-trip `erpc:call`
  scenario (probe drives `erpc:call(FakeNode, erlang, node,
  [])` and captures both the outbound `SpawnRequest` and the
  inbound `MonitorPExit` / `PayloadMonitorPExit` carrying the
  worker's typed reply tuple; both `SpawnReply::Spawned` and
  the subsequent `MonitorPExit` carry the load-bearing
  correlation). The
  legacy `call`
  scenarios capture only the *encode* side because their
  reply-parsing path is exercised by unit tests in
  `rpc_unit.rs`; the erpc scenario captures both directions
  because the spawn-request -> monitor-exit reply path is
  new wire shape worth pinning against OTP. The server_call scenario captures the
  encode side. Adding a legacy reply-side oracle scenario
  remains recorded in Open question 2.
- Differential oracle (per ADR 0008) at
  `crates/erly-rpc/tests/fixtures/rpc_oracle.toml`,
  generated by `cargo xtask gen-rpc-oracle` driving
  `oracles/rpc/probe.erl`. The probe runs a real OTP node
  paired with a hand-coded TCP listener (mirroring the
  `erly-erldist` oracle's acceptor harness). For the legacy
  rex scenarios the probe drives `gen_server:call({rex,
  FakeNode}, {call, M, F, A, Gleader}, T)` directly; for the
  server_call scenario it drives the same envelope against a
  custom-named gen_server; for the erpc scenario it drives
  `erpc:call(FakeNode, M, F, A)` to exercise the
  SPAWN_REQUEST / SPAWN_REPLY path on a connection where the
  handshake negotiated `DFLAG_SPAWN`. Both paths are still
  present in OTP 28's source -- the legacy gen_server-to-rex
  path at `rpc.erl:173`, the erpc path at `erpc.erl:95-100`
  -- so the oracle pins both shapes against the same OTP
  release.
  For each curated scenario the probe records the byte
  stream and emits an oracle entry carrying:
  - `description`: human-readable scenario label.
  - `wire_to_peer_hex` / `wire_from_peer_hex`: the byte
    buffers in both directions.

  Structural assertions live in the Rust test
  (`tests/rpc_oracle.rs`): replay the `from_peer` bytes
  through `Handshake` + `Connection`, find the REG_SEND /
  SPAWN_REQUEST, walk the gen_call / gen_cast / spawn-arg-list
  envelope shape, and assert the M/F/A in the envelope match
  the input. A separate test rebuilds the same shape via
  `Rpc::call` / `Rpc::cast` / `Rpc::server_call` /
  `Rpc::erpc_call` and asserts structural equivalence with the
  OTP-captured envelope.
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`
  (same-layer DAG above `erly-erldist` per ADR 0009; depends
  on `erly-symbols`, `erly-etf`, `erly-erldist`).
  All five gates green: `cargo build --workspace`, `cargo
  clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`, `cargo fmt --check --all`,
  `cargo xtask check-layers`.
- Public API has no `unsafe`, no panics on user input, no
  `unwrap` in non-test code.
- Scope-doc Status is `ready`, Release is `v0.1`, and the
  per-crate at-a-glance row in `02-roadmap.md` is updated.
- `block_call`: signature lands, encode unit tests cover the
  `block_call` request tag and alias-mref envelope shape,
  scope doc Scope section describes the entry point.
- `call_with_gleader`: signature lands, encode unit tests
  confirm the supplied gleader pid appears in the Gleader
  slot (not `self_pid`), scope doc Scope section describes
  the entry point.
- `on_disconnect`: signature lands, unit tests cover drain
  of Awaiting and Ready entries, empty-state case, and
  ascending-order guarantee, scope doc Scope section
  describes the entry point.
- `block_call_with_gleader`: signature lands, unit tests confirm
  the supplied gleader pid appears in the Gleader slot (not
  `self_pid`) and request tag is `block_call`, scope doc Scope
  section describes the entry point.
- `server_call`: signature lands, encode unit tests confirm
  the wire shape is the raw `{self_pid, Msg}` 2-tuple to the
  caller-supplied `server_name` (per `rpc.erl:633`, *not* a
  `$gen_call` envelope). Match arm correlates inbound `Send`
  events whose message is `{ReplyWrapper, PeerNode, Reply}`.
  Oracle scenario captured against a custom-named process on
  the probe side that mirrors the `rpc:server_call` reply
  contract.
- `gen_server_call`: signature lands, encode unit tests cover
  both `GenServerTarget::Named` (RegSend wire shape) and
  `GenServerTarget::Pid` (Send wire shape); assert the raw
  `Request` term appears verbatim in the envelope's third slot
  (no `{call, _, _, _, _}` wrapping).
- `erpc_call`: signature lands, encode unit tests cover the
  `SpawnRequest` shape with the
  `[result_ref, M, F, A]` arg-list ordering and the
  `[monitor]` wire options (OTP strips the source-level
  `{reply, error_only}` in the BIF; `dist.c:5959`). Match-path unit
  tests cover the transitions: `AwaitingSpawn` -> `Ready` on
  `SpawnReply::Error`, `AwaitingSpawn` -> `Ready(ErpcReply::
  Return(_))` on a `MonitorPExit` carrying `{result_ref,
  return, V}`, parallel arms for `throw` / `exit` / `error` /
  4-element `error+stack`, and `AwaitingSpawn` ->
  `Ready(ErpcReply::Down(noconnection))` on a `MonitorPExit`
  whose reason is the raw atom `noconnection`. Negative test:
  calling `erpc_call` on an `Rpc` whose `spawn_negotiated`
  flag is false returns `Err(SpawnNotNegotiated)`.
  Oracle scenario captures a round-trip `erpc:call` against
  the probe.
- `erpc_call_with_options`: signature lands, unit tests confirm
  each `ErpcOptions` field maps to the documented option in the
  `SpawnRequest.options` list (link, group_leader, priority,
  max_heap_size); `timeout_hint` does not appear on the wire.
  Monitor is always emitted unconditionally (mandatory for the
  erpc reply mechanism; `erpc.erl:306` always passes `monitor`
  in the source-level options and OTP's BIF carries it to the
  wire). The default wire options are `[monitor]` (the
  source-level `{reply, error_only}` is stripped by OTP's BIF
  and erly mirrors that wire shape).
- `erpc_cast`: signature lands. Wire shape drives
  `erpc:execute_cast/3` (`erpc.erl:1284`), which `apply`s the
  call and discards the reply; unit tests confirm no pending
  entry is registered and the spawn carries no monitor.
- `cancel`: signature lands, unit tests cover the three return
  cases: `Pending` (mid-flight cancellation, prior status was
  awaiting), `Ready(_)` (reply already arrived but not polled),
  `Unknown` (id not registered or already cleared). Negative
  test: an inbound reply matching a cancelled id is dropped
  silently (subsequent `poll(id)` returns `Unknown`, not
  `Ready`).

## Performance budget

- **Workload split.** Two paths.
  - Encode path: per-call. A long-running cluster monitor
    might pump tens to hundreds of `rpc:call`s per second.
    Per-call budget: under 5 microseconds for the encode of
    a small `Term` arg list, on commodity x86_64 Linux. The
    cost is dominated by `erly-etf` encode of the request
    tuple plus a single `HashMap::insert`.
  - Match path: per inbound `DistEvent`. The state machine
    inspects every `DistEvent` regardless of whether it is
    an rpc reply; the discrimination is "is this a `Send` to
    `self_pid` whose first message element is an improper
    list `[alias | Mref]`?". Budget: under 1 microsecond per
    non-matching event, under 3 microseconds per matching
    event including the `HashMap::remove`. The budget is
    independent of reply size: `on_event` takes its
    `DistEvent` by value and moves the reply term into the
    pending entry, so a 1 MiB binary result costs the same as
    an atom.
- **Allocation posture.** Each call allocates one `Reference`
  (in `erly-symbols`) plus one `HashMap` entry plus a
  `Vec<u8>` for the encoded `DistMessage` (allocated by
  `Connection::send`, not us). The pending map's capacity
  grows with outstanding calls; callers hold the
  high-water-mark.
- **Benchmarks.** `benches/reply_path.rs` (Criterion) covers
  the match path: one `call` -> `on_event` -> `poll` round trip
  at three reply sizes (an atom, a 1 MiB binary, a
  65536-element list). The rows sit in the same
  few-hundred-nanosecond band, which is the observable form of
  the "independent of reply size" claim above; a reintroduced
  copy separates the large rows from the small one by three
  orders of magnitude.

  The encode path has no benchmark yet. *Engineering reason:*
  its cost model is dominated by `erly-etf` encode, which
  `erly-etf`'s own `benches/etf.rs` already measures across
  four payload shapes; a second target here would re-measure
  that plus a `HashMap::insert`. It lands alongside the first
  explorer-driven workload that makes per-call encode a
  bottleneck worth attributing.

## Test strategy

- **Unit tests.** `tests/rpc_unit.rs`. Per-shape encode
  success: hand-construct an `Rpc`, call `Rpc::call(M, F,
  Args)`, decode the produced `DistMessage::RegSend`
  payload as ETF, assert the structural shape matches the
  canonical `{'$gen_call', {Pid, [alias | Ref]}, {call, M,
  F, A, Pid}}`. Same for `cast`, `block_call`,
  `call_with_gleader`, `server_call`, `gen_server_call`
  (both `Named` and `Pid` variants), `erpc_call`,
  `erpc_cast`, and `on_disconnect`.
- **Match-path unit tests.** Hand-construct a `Send` event
  whose first message element is `[alias | Ref]` matching a
  recorded pending alias; assert `on_event` returns the
  expected `PendingId` and `poll` returns `Ready(Reply)`.
  Negative tests: a `Send` to a different pid is ignored;
  a `Send` to `self_pid` whose first element is not an
  improper list is ignored; an event for a `Reference`
  outside the pending map is ignored. The erpc match path
  gets its own coverage: a `MonitorPExit` (op 21) or
  `PayloadMonitorPExit` (op 28) whose `ref` matches the
  spawn `request_id` and whose reason carries a
  `{result_ref, Tag, Reply}` tuple resolves the pending
  directly to `Ready(ErpcReply::Tag(Reply))`; a
  `SpawnReply::Error` resolves directly to `Ready` with the
  failure term; a `SpawnReply::Spawned` advances the
  pending to `AwaitingExecute` (covering the `{reply, yes}`
  future option). Cancellation: cancel a pending mid-flight,
  feed a matching reply, assert it is dropped and subsequent
  `poll(id)` returns `Unknown`.
- **Per-error unit tests.** One test per error type:
  `ZeroCreation` (rejected by `TryFrom<&HandshakeIdentity>`)
  and `SpawnNotNegotiated` (erpc entry points on a non-spawn
  connection).
- **Captured-bytes real fixtures.** Folded into the
  differential oracle below.
- **Differential oracle (ADR 0008).** `tests/rpc_oracle.rs`
  loads `crates/erly-rpc/tests/fixtures/rpc_oracle.toml`,
  generated by `cargo xtask gen-rpc-oracle`. The oracle
  generator re-uses the `erly-erldist` oracle's
  TCP-listener harness pattern: spin up a real OTP node via
  `mise.toml`-pinned OTP, drive it through the handshake
  via the erly-erldist state machine on a hand-coded
  listener, then send the curated rex request, capture the
  reply bytes, and emit oracle entries.

  Curated scenarios (each pinned to a behavioural question;
  see `oracles/rpc/inputs.toml` for the per-entry rationale):
  - `rpc:call(Node, erlang, node, [])` -- minimal call shape
    (atom args, empty list).
  - `rpc:call(Node, erlang, abs, [-7])` -- small-integer arg
    round-trip.
  - `rpc:call(Node, lists, sum, [[1, 2, 3]])` -- nested-list
    arg shape.
  - `rpc:call(Node, lists, reverse, "abc")` -- charlist
    (`[97, 98, 99]`) arg shape.
  - `rpc:cast(Node, erlang, garbage_collect, [])` -- 2-tuple
    `$gen_cast` envelope (no From slot, no alias-mref tag).
  - `rpc:server_call(Node, my_server, my_tag, {ping, 1})` --
    custom server-name pinned against a probe-side process
    registered as `my_server` that implements the
    `rpc:server_call` reply contract (`Pid ! {my_tag, node(),
    Reply}`). Validates both the raw 2-tuple encode shape and
    the `{ReplyWrapper, Node, Reply}` match arm.
  - `erpc:call(Node, erlang, node, [])` -- the SPAWN_REQUEST
    plus monitor-exit round-trip. Captures the outbound
    `SpawnRequest` to `erpc:execute_call/4` with `[monitor]`
    options on the wire (OTP's BIF strips the source-level
    `{reply, error_only}`; see `docs/upstream-footguns.md`).
    The peer always emits `SpawnReply::Spawned` on success;
    the worker's exit then arrives as a `MonitorPExit` (op 21)
    / `PayloadMonitorPExit` (op 28) whose reason carries
    `{result_ref, return, Node}`.
  - `erpc:cast(Node, erlang, garbage_collect, [])` -- the
    SPAWN_REQUEST driving `erpc:execute_cast/3`, captured to
    pin the empty-wire-options shape against the obvious wrong
    answer (a bare `no_reply` atom OR a literal `{reply, no}`
    on the wire).

  The legacy `rpc:call` / `rpc:cast` / `rpc:server_call`
  scenarios pin the *encode* side only -- they capture the
  bytes OTP emits when running these calls and assert our
  state machine decodes them cleanly into the same
  structural envelope. The legacy *match* side
  (`Rpc::on_event` consuming an inbound `[alias|Mref]`
  reply) is unit-test coverage in `tests/rpc_unit.rs`. The
  erpc scenario pins both directions because the spawn-and-
  monitor-exit reply path is new wire shape worth catching
  upstream drift on.
- **Round-trip property tests.** Shipped in
  `tests/proptest_round_trip.rs`. erly-rpc is a state
  machine, not a wire codec, so the meaningful round-trips
  are at the state machine boundary: `Rpc::call` /
  `block_call` / `gen_server_call` (alias-mref path) and
  `server_call` (reply-wrapper path) each round-trip the
  reply term under arbitrary inputs; `ErpcReply::parse`
  decodes well-formed `{result_ref, Tag, Value}` tuples
  and the `SpawnReply::Error` resolve path is exercised
  under arbitrary error-reason atoms. The deferral was a
  propagated template-decision (posture from `erly-erldist`
  / `erly-epmd` applied verbatim) -- erly-rpc's state
  machine boundary has concrete round-trips that warranted
  the suite.

## Runtime stance

Sans-io per ADR 0002. Pure data + state machine.
`Send + Sync + 'static` value types. Std-only at the
public surface plus `erly-symbols`, `erly-etf`, and
`erly-erldist`. No async, no salsa, no logging. The
blocking adapter (`erly-erldist-blocking`, phase 4) is
the only crate that reaches for sockets; it owns the
`Rpc::poll` loop's timing, the per-pending deadline wheel,
and the connection's lifecycle.

## Open questions

1. **Send-all-then-poll batching.** A caller that fires
   many calls in quick succession could benefit from
   `Rpc::call_batch(&[(M, F, A)])` returning a `Vec<(PendingId,
   DistMessage)>` to minimise `HashMap::insert` and
   per-call allocation overhead. Deferred; lands when a
   real workload (e.g. a custom node-scanning client driving
   many concurrent RPCs) shows the per-call cost matters.
2. **Legacy-reply oracle coverage.** The legacy `call` /
   `block_call` / `server_call` oracle scenarios pin the
   encode side only (the bytes OTP emits when calling into
   rex / a custom gen_server). The match path
   (`Rpc::on_event` consuming an inbound `Send { to:
   self_pid, message: {[alias|Mref], Reply} }`) is unit-test
   coverage in `rpc_unit.rs`; an oracle scenario would
   require the probe to construct and send the reply
   envelope back, which is plumbing not earned at v0.1
   since the unit tests already cover the shape against
   hand-built inputs. Lands if a regression surfaces that
   hand-built inputs miss (e.g. an OTP-side shape change to
   the alias-mref encoding). The erpc scenario already
   captures both directions, so this gap is narrower than
   before.
3. **`{badrpc, _}` and `nodes/0` empty-list scenarios.**
   The earlier scope-doc draft listed these as oracle
   entries; they were dropped from the v0.1 oracle because
   they exercise the *reply-parsing* path, which is unit-
   tested already. A future regeneration that adds a
   reply-side scenario would naturally cover them.
4. **Surface `{badrpc, _}` as a typed error, not a verbatim
   reply term.** Today `Rpc::poll` returns the rex reply
   payload verbatim, so a remote crash arrives as
   `Status::Ready({badrpc, {'EXIT', Reason}})` and every
   caller of `Rpc::call` must pattern-match the `badrpc`
   2-tuple itself to distinguish a remote failure from a
   real result. This is error-prone: `erly-cover-blocking`'s
   native path had to special-case `{badrpc, {'EXIT',
   {badarg, _}}}` -> `NotCovered` while deliberately leaving
   `{badrpc, nodedown}` as a surprise, and a less careful
   caller that blanket-maps all `badrpc` would silently
   swallow genuine transport failures. A typed
   `RpcError::BadRpc { reason: Term }` surfaced at the
   `poll` boundary (for the legacy `call` / `block_call`
   paths -- erpc already has typed error surfacing) would
   centralise the detection so callers cannot get the
   narrowness wrong. **Trigger:** a second caller hits the
   same `{badrpc, _}` detection need, or the
   `DistEvent::Closed`-reason consolidation (see plan.md
   *Open questions*) lands and the post-handshake error
   surface is reworked anyway. ADR-tier API change; touches
   every `Rpc::call` caller's match arms.

5. **Encode-direction byte-differential oracle: resolved.**
   `our_rpc_envelope_matches_otp_wire_bytes` (`tests/rpc_oracle.rs`)
   now byte-compares `erly`'s encoded `Rpc::call` / `cast` /
   `server_call` / `erpc_call` envelopes against OTP's captures.
   Synthesised Pid/Ref identity fields make naive byte-equality
   impossible, so the test canonicalises every Pid/Ref to a
   type-preserving sentinel (`IdentityCanon`) -- masking the
   identity values + shapes that legitimately differ -- and
   byte-compares the rest through the same pass-through
   `Connection` encoder. This transitively pins the builder's
   output to OTP's real wire bytes: `erly-erldist`'s
   `erldist_encoder_matches_otp_wire_bytes` proved
   `encode(decode(otp)) == otp` for the `'p'` path, so equality of
   `encode(canon(rpc_call_msg))` with `encode(canon(otp_decoded))`
   means the builder's output, identity-normalised, is byte-
   indistinguishable from OTP's. The byte-compare also caught a
   test-input bug the structural assertion masked (server_call must
   send `{hello, 1}`, the probe's payload, not a bare atom). The
   structural assertion (`our_rpc_envelope_matches_otp_wire_shape`)
   is kept for its field-naming failure messages. See Open Q6 for
   the one identity-shape divergence this surfaced and deferred.

6. **Alias reference is a 3-word ordinary ref, not OTP's 5-word
   pid-reference (deferred fidelity gap).** OTP's `gen_server:call`
   reply-alias is a 5-word *pid-reference*: `gen.erl:252` creates
   it via `erlang:monitor(process, Process, [{alias,demonitor}])`,
   and `erts_make_pid_ref` (`erl_bif_unique.c:149`) builds it as
   the 3 ordinary ref numbers with a marker bit set in word[1]
   (`ERTS_REF1_PID_MARKER_BIT__`) plus the originating pid embedded
   in 2 extra wire words (`ERTS_PID_REF_NUMBERS = ERTS_REF_NUMBERS
   + 2 = 5`). `erly-rpc`'s `fresh_ref` emits a 3-word ordinary
   ref. This is **functionally correct** -- the alias is `erly`'s
   own correlation token, the remote echoes it back opaquely
   (it does not validate the word-count), and `erly` matches its
   own ref on the reply -- but it is **not wire-faithful**: a tool
   builder diffing `erly`'s RPC traffic against OTP's would see a
   3-word vs 5-word reference. The 5-word layout is documented in
   `docs/upstream-footguns.md` ("Wire-format ref encoding"): the 3
   ordinary numbers with a pid marker bit in word[1], then the
   alias-owner pid embedded as a 64-bit value (`refn[3] |
   refn[4]<<32`). Why functionally correct here: `erly-rpc` is the
   *caller*, so the alias is `erly`'s; OTP routes the remote alias
   reply back to `erly`'s node without classifying the ref locally
   (`erts_pid_ref_lookup` only runs for *local* aliases -- the
   footgun's timeout was the opposite direction, `erly-node-blocking` as
   server having to *preserve* OTP's 5-word ref). The realotp rpc
   suite passing confirms the 3-word caller alias round-trips.
   **Researched: a byte-faithful 5-word pid-ref is unachievable for
   a non-VM peer.** `write_pid_ref_thing` (`erts/emulator/beam/
   erl_term.h:909-919`) packs the extra words as
   `num[3] = PID & 0xffffffff; num[4] = (PID >> 32) & 0xffffffff`,
   where `PID` is `c_p->common.id` -- the *internal* pid Eterm
   (`(process-table-data << 4) | PID_TAG`), not the external
   `(id, serial)`. (The captured `word[3] = 1283 = 0x503` decodes
   as tag `0x3` + data `0x50` = process-table slot 80, for a pid
   whose external `id` was 10 -- the slot is a VM allocation, not a
   function of the external id.) `erly` has no process table, so it
   cannot derive a faithful internal-pid value for its fabricated
   `self_pid`; a 5-word ref with *invented* embedded-pid words would
   violate no-fabrication and buy nothing functionally (OTP never
   reads a *remote* alias's embedded pid -- it routes by node). The
   honest 3-word ordinary ref is therefore the correct terminal
   answer, **not** a deferral pending effort, unless OTP changes how
   it routes remote aliases. Pinned by
   `rpc_alias_ref_shape_divergence_is_pinned` so a change on either
   side surfaces.

## Notes on design choices

Five load-bearing decisions:

- **One `self_pid` per `Rpc`, unique across `Rpc`s; references
  unique node-wide.** An `Rpc` models one caller process, so it
  keeps a single `self_pid` for its lifetime (reused across every
  call from that `Rpc` -- a real process does not change pid per
  call). Crucially, *distinct* `Rpc`s get *distinct* pids, and
  references never repeat across `Rpc`s: a real Erlang node hands
  every spawned process a unique pid and every `make_ref/0` a
  unique reference within its incarnation, and erly matches that.
  Each `Rpc::new` claims a unique slice of a node-global
  incarnation counter (`NEXT_RPC_INSTANCE`), feeding both the pid
  `id`/`serial` and the third reference id-word. An earlier shape
  synthesised the same `<node.0.0>` pid and reset the reference
  counter for every `Rpc`; that collided across the per-peer
  `Rpc`s a `erly-dist-pool-blocking` fan-out creates (one `LocalCaller`
  cloned N ways), diverging from OTP's per-incarnation uniqueness.
  "rex replies by send-not-monitor so it does not matter" was a
  shortcut, not a guarantee -- production cluster sessions run
  many same-identity `Rpc`s concurrently, and identity collisions
  there are exactly the class of bug the toolbox must not ship.
- **Monotonic `PendingId`, not slot-reused.** v0.1 uses a
  monotonic `u64` so ids never repeat. The alternative (a
  slot-based scheme that reuses cleared ids) would shrink
  memory under heavy churn but invites stale-id confusion.
  We prefer the simpler model and leave reuse for if a
  caller's high-throughput profile motivates it.
- **`DistMessage` in / `DistEvent` in, not bytes.** The
  state machine's surface deals in `erly-erldist` types,
  not bytes. The encode path returns `DistMessage` for the
  caller to feed to `Connection::send`; the match path
  takes `&DistEvent` rather than re-parsing bytes. This
  lets `erly-erldist` own all wire concerns (framing,
  PASS_THROUGH headers, control-tuple shape) and lets
  `erly-rpc` focus on the application-protocol shape on
  top. The cost is that callers must wire up the
  underlying `Connection` themselves; the benefit is no
  duplicated framing logic.
- **Synthesised local pid, not caller-supplied.** Every
  `rpc:call` over Erlang dist needs a "from" pid. Real
  callers have one because they are a real Erlang process;
  we are not. The state machine fabricates a `Pid` once at
  `Rpc::new` time, valid by `erly-symbols`'s
  construction rules, on the local node. This fabricated
  pid never receives a real local process's mail, but the
  rex server only ever sends to it, never monitors it, so
  the lie is safe. Documented here so a future contributor
  reading the OTP-side `gen_server:reply` path does not
  expect us to be a real process.
- **Polling, not callbacks.** The surface is poll-driven
  (`Rpc::poll(id) -> Status`) rather than
  callback-driven (`Rpc::call(M, F, A, fn(Reply))`).
  Callbacks would bind the state machine's lifetime to a
  closure, contradicting `Send + Sync + 'static`. Polling
  composes with any adapter shape -- blocking, async,
  evented -- without forcing the state machine to know
  which.
- **`cancel` vs OTP erpc lifecycle.** OTP's
  `erpc:send_request` + `erpc:wait_response` +
  `erpc:check_response` pattern separates issuance, polling,
  and cancellation. Cancellation is implicit: let the request
  reference expire and ignore late replies. Our `cancel` is
  more explicit -- mark the pending as cancelled, ignore
  subsequent replies. The shapes are compatible; callers
  building production services that mirror erpc's lifecycle
  can wrap our primitives in their own typed request handles.
  The explicit shape matches the sans-io discipline (the
  state machine has no clock; cancellation is a state-machine
  input, not a timeout-driven event).

## Notes on shape

The public API is designed against `lib/kernel/src/rpc.erl`,
`lib/kernel/src/erpc.erl`, and `lib/stdlib/src/gen.erl` as the
canonical references. The typed `Rpc` / `LocalCaller` /
`PendingId` / `Status` / `ErpcOptions` / `ErpcReply` /
`GenServerTarget` shapes are this crate's choices; the
wire-format claims (legacy request envelope, alias-mref tag,
reply envelope, erpc `execute_call/4` arg-list ordering) are
verbatim from the OTP source.
