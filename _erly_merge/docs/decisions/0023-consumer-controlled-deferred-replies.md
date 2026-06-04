# 0023: Consumer-controlled deferred replies for handler callbacks

Status: Accepted (principle stands; SpawnHandler/NodeReplyHandle
mechanism superseded by ADR 0035's event-based spawn-request seam)
Date: 2026-05-18

## Context

`erly-node-blocking`'s public surface exposes three consumer-supplied
handler traits invoked from the node's `poll` loop:

- `SpawnHandler` -- replies to inbound `SPAWN_REQUEST` /
  `SPAWN_REQUEST_TT` from peer nodes (op 29 / 31). Peer-side API
  is `spawn_request/4` which returns a `Ref` the caller waits on
  via `receive {spawn_reply, Ref, Result} -> ...` -- explicitly
  built for arbitrary latency; the caller may also
  `spawn_request_abandon(Ref)`.
- `SystemMessageHandler` -- replies to `sys:get_state` /
  `sys:get_status` / friends. Caller-side default timeout is 5
  seconds (`sys.erl`); long replies time out.
- `GlobalHandler` -- replies to the multi-phase `global`
  protocol exchanges. The protocol is a five-phase state machine
  driven by `my_tag` / `his_tag` correlation; out-of-order or
  arbitrarily-delayed responses break the sequencing
  (`global.erl:1302+`).

The v0.1 scope doc draft for `erly-node-blocking` had all three handlers
returning their reply synchronously from `poll`'s thread, with
Open question 4 flagging that a long-running `SpawnHandler`
would block the entire node's poll loop and naming a future
"variant returning a future / channel / completion handle" as
deferred-with-trigger. `plan.md` framed the same question as
"dedicated executor / per-peer task / block read loop" and
called it the load-bearing decision blocking the Wave 4
buildout.

The reframing surfaces three candidate shapes:

1. **Synchronous-only.** Status quo from the scope-doc draft.
   Document that handlers must be fast. Defer everything until
   a consumer surfaces a workload that serialises too
   aggressively.
2. **Dedicated executor.** `NodeConfig` carries an optional
   `Box<dyn HandlerExecutor>`; erly-node-blocking dispatches handler
   invocations to it. The crate owns (or accepts) an executor.
3. **Consumer-chosen async via deferred-reply handles.**
   `SpawnHandler` returns a `SpawnDecision::Reply(_) |
   Defer(SpawnRequestHandle)` enum. The Defer arm transfers
   reply responsibility to the consumer, who eventually calls
   `Node::reply_spawn_request(handle, response)` from any
   thread. erly-node-blocking owns no executor; the consumer composes
   with whatever runtime / thread pool / channel structure
   their service already uses.

`erly-node-blocking` already exposes the deferred-reply pattern for
inbound `'$gen_call'` envelopes: a peer's
`gen_server:call({my_service, OurNode}, Request)` arrives as a
`MailboxEvent::Message`, the consumer decodes it via
`GenCallEnvelope::try_from_term`, does whatever work in
whichever thread for however long, then calls
`Node::reply_gen_call(envelope, reply_term)`. This is exactly
the shape SPAWN_REQUEST wants: the peer's `spawn_request/4`
caller is structurally identical to `gen:call`'s monitor-tagged
wait. Applying the same pattern to SPAWN_REQUEST is the
symmetric extension.

The other two handlers do not benefit:

- `SystemMessageHandler` replies are introspection; the 5s OTP
  default timeout makes deferred replies brittle. The consumer
  who needs slow `sys:get_state` answers can already drop the
  call (return `None`) and reply out-of-band via `Node::send` if
  they really need to.
- `GlobalHandler` replies are protocol-sequenced; the five-phase
  state machine assumes synchronous turn-taking. Deferred
  responses would race against the next phase's arrival.

The synchronous-only path (option 1) is the simplest first cut
but means a v0.2 trait shape change. The dedicated-executor path
(option 2) costs erly-node-blocking an executor choice that violates the
sans-io spirit of ADR 0002 (even though erly-node-blocking is
application-tier, layer 4, and not formally bound by 0002's
foundation/protocol mandate -- erly-node-blocking's job is to host
consumer services, not to opinionate their runtime). The
consumer-chosen-async path (option 3) preserves the simple
synchronous path for fast handlers, adds a small enum and one
opaque handle type, and lets consumers compose with whatever
they already run.

The trait-shape change is not free. `SpawnHandler::handle`
returning `SpawnDecision` rather than `SpawnResponse` directly
ripples into the handler-panic-catch path (`catch_unwind` must
handle both arms of the Decision), the default-refuse fallback
(panicked Defer arm has to fall back to refuse since the handle
is now orphaned), the pending-replies queue (`Node` holds a
`Mutex<VecDeque<(SpawnRequestHandle, SpawnResponse)>>` drained
by `poll`), and the new `NodeReplyHandle` clonable-Send-Sync
side-handle type that lets worker threads enqueue without
borrowing `&mut Node`.

Doing this work at v0.1 buildout time is significantly cheaper
than retrofitting in v0.2: the panic-catch flow and the
default-refuse semantics are easier to author once with the full
Decision space in mind than to refactor through later. Pre-1.0
rename-and-restructure freedom does not erase the cost of
re-touching the same code paths twice.

## Decision

`erly-node-blocking` v0.1 ships `SpawnHandler` with the deferred-reply
variant from day one. The trait, response shape, and supporting
types:

```rust
pub trait SpawnHandler: Send + Sync {
    fn handle(&self, request: SpawnRequest) -> SpawnDecision;
}

pub enum SpawnDecision {
    /// Reply now, from the poll-thread context.
    Reply(SpawnResponse),
    /// Take ownership of the reply. The consumer keeps the
    /// `SpawnRequestHandle` and eventually calls
    /// `NodeReplyHandle::reply_spawn_request(handle, response)`
    /// from any thread. erly-node-blocking holds the connection slot
    /// open until then. `NodeEvent::SpawnRequestDeferred` is
    /// emitted with the handle's debug fingerprint so the
    /// consumer can observe the slot is held.
    Defer(SpawnRequestHandle),
}

/// Opaque handle for a deferred `SPAWN_REQUEST` reply.
/// `Send + Sync` so worker threads can hold and reply through it.
pub struct SpawnRequestHandle { /* peer node + request ref */ }

impl Node {
    /// Clone a Send + Sync reply handle. Multiple handles are
    /// allowed; each `reply_spawn_request` call deduplicates by
    /// `SpawnRequestHandle` identity.
    pub fn reply_handle(&self) -> NodeReplyHandle;
}

#[derive(Clone)]
pub struct NodeReplyHandle { /* Arc<Mutex<ReplyQueue>> */ }

impl NodeReplyHandle {
    pub fn reply_spawn_request(
        &self,
        handle: SpawnRequestHandle,
        response: SpawnResponse,
    ) -> Result<(), ReplyError>;
}
```

`Node::poll` drains the pending-reply queue at the start of
each invocation, dispatching each `SPAWN_REPLY` through the
dist controller for the peer named by the
`SpawnRequestHandle`. Disconnected peers cause the queued reply
to be dropped silently (matching the dropped-on-disconnect
semantics of `Node::send`); the consumer sees the disconnect
via the existing `PeerDisconnected` event.

`SystemMessageHandler` and `GlobalHandler` retain their v0.1
synchronous shapes. If a consumer surfaces a need for deferred
`sys:get_state` replies, the same handle pattern extends
(`SystemMessageDecision::{ Reply, Defer, Drop }`); the cost is
small once `SpawnRequestHandle` and `NodeReplyHandle` exist.

Handler-panic semantics for `SpawnHandler` extend: a panic in
`handle` is still caught via `catch_unwind`. If the panic
discarded a `Defer` decision (the handler had taken the handle
but panicked before storing it), the handle is orphaned and the
peer's SPAWN_REQUEST slot would hang indefinitely. The
default-refuse fallback covers this: any handler panic produces
`SpawnResponse::Refused { reason: atom("system_limit") }` and
emits `NodeEvent::HandlerPanicked`, regardless of which
Decision arm was being constructed.

## Consequences

**Gains.**

- Consumers compose with their existing concurrency choices --
  thread pools, runtimes, channels, blocking workers. erly-node-blocking
  contributes no opinion.
- Synchronous handlers stay simple: `SpawnDecision::Reply(...)`.
- Symmetric with the existing `reply_gen_call` pattern; the
  pattern is now consistent across both reply-bearing inbound
  protocols.
- The `NodeReplyHandle` clonable side-handle is reusable as
  future inbound-reply protocols arrive (`sys` deferrals,
  `global` deferrals if either ever earns the case).
- No executor in `erly-node-blocking`; ADR 0002's "runtime choice at the
  application layer" extends naturally to "and the application
  layer means the consumer's binary, not erly-node-blocking itself."

**Costs.**

- Trait shape complexity: one extra enum, one opaque handle,
  one clonable side-handle type, one `Mutex<VecDeque>` inside
  `Node`. Most consumers will use `SpawnDecision::Reply(...)`
  and never touch the rest, but the surface is visible in the
  rustdoc.
- The default-refuse path now has to handle "panic interrupted
  a Defer construction" -- a state where the handle existed
  briefly but no record of it remains. The catch-all
  default-refuse is unconditional, so this is harmless, but the
  panic-semantics doc-comments have to explain it.
- A pending-replies queue lock is held briefly during `poll`
  drain. Lock contention is bounded by deferral rate; not a hot
  path.
- Consumer footgun: a `Defer`-returning handler that never calls
  `reply_spawn_request` will hold the peer's SPAWN_REQUEST slot
  forever. v0.1 does not impose a timeout. Configurable timeout
  (`NodeConfig::spawn_defer_timeout: Option<Duration>`) is a
  natural follow-up if a consumer surfaces a real-world leak.

**Forecloses.**

- The "erly-node-blocking owns a worker pool" path (option 2) is
  rejected. If a consumer surfaces a workload where every
  handler invocation needs offloading to the same shared pool,
  they wire their own pool inside their handler and call
  `reply_spawn_request` from there. erly-node-blocking will not add a
  built-in executor.
- The "async-runtime-bound trait" path (option C in the context
  section) is rejected. `SpawnHandler::handle` stays
  synchronously-returning a `SpawnDecision`; Defer is the
  escape hatch for arbitrarily-long work.

**Open implementation question.**

Whether the pending-replies queue should be a `Mutex<VecDeque>`
or a `crossbeam::channel::Sender / Receiver` pair is an
implementation detail decided during the buildout. The decision
turns on which gives cleaner shutdown semantics
(`Node::shutdown` needs to drain and refuse outstanding
deferrals before terminating); either shape is consistent with
this ADR.
