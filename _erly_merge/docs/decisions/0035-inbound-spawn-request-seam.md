# 0035: Inbound spawn-request sub-protocol on the `NodeSubstrate` seam

Status: Accepted
Date: 2026-05-30

Follows ADR 0034.

Accepted: `erly-erpc-host-blocking` is retrofitted onto `NodeSubstrate`
via an event-based inbound-spawn-request sub-protocol. The spawn value
types are lifted to `erly-node-substrate`; `SubstrateEvent::SpawnRequest`
and `NodeSubstrate::reply_spawn_request` are the seam surface;
`erly-node-blocking` replaces its synchronous `SpawnHandler` install with
the event model. The differential realotp test passes (a real OTP
`erpc:call/4` round-trips through the substrate-generic host).

## Context

ADR 0034 introduced the `NodeSubstrate` seam so the OTP-service host
crates target a trait instead of a concrete `&mut Node`. The retrofit of
the first four hosts (gen_server, supervisor, pg, global) composed the
seam's coarse ops (spawn / send / monitor / exit / register / reply) plus
two small additions each host forced (gen_server: `SysCall` +
`terminate_local`; global: `is_process_alive` + `is_local_pid`).

`erly-erpc-host-blocking` is different. It is coupled to an entire
**inbound sub-protocol** the seam did not model: the node receives a
`SPAWN_REQUEST`, calls a **synchronous** `SpawnHandler` (installed at
`NodeConfig` time) that returns `SpawnDecision::Reply | Defer`, then -- on
defer -- surfaces `NodeEvent::SpawnRequestDeferred` for the drive loop to
answer via `NodeReplyHandle::reply_spawn_request`. Its `build()` returns a
concrete `Box<dyn SpawnHandler>` to install in `NodeConfig`. A foreign
substrate  has no `NodeConfig::spawn_handler`, so a half-generic
host (concrete install + generic drive loop) would not actually serve
the consumer. The whole inbound path had to cross the seam.

## Decision

The inbound spawn request becomes a driver-fed **event**; the host
decides accept / refuse / dispatch in its own event loop and replies by
request ref. This unifies the awkward synchronous-callback-plus-deferred-
event split into one event-driven flow, and is the only model that serves
the blocking node, the future tokio node, and a BYO scheduler from one
host implementation.

**Seam additions (`erly-node-substrate`):**

- The value types `SpawnMfa`, `SpawnOpts`, `SpawnRequest`, `SpawnResponse`
  are lifted from `erly-node-blocking` into `erly-node-substrate`,
  re-exported by `erly-node-blocking` (the `SendTarget` precedent, ADR 0034
  Open Question 1). The install / deferred-reply machinery
  (`SpawnRequestHandle`, `DeferredReply`, `NodeReplyHandle`) stays
  node-internal -- the substrate owns the deferred slot; the host replies
  by ref.
- `SubstrateEvent::SpawnRequest { request: Box<SpawnRequest> }`.
- `NodeSubstrate::reply_spawn_request(&mut self, request_ref: &Ref,
  requester: &Pid, response: SpawnResponse) -> Result<(), Self::Error>`,
  keyed by the request ref, routing the reply to `requester` (see the
  2026-06-12 amendment below).

**`erly-node-blocking` architecture change:** the synchronous
`SpawnHandler` install is removed. Every inbound `SPAWN_REQUEST`
auto-defers: the node stashes a reply handle keyed by `request.ref_` and
surfaces `NodeEvent::SpawnRequest { request }` (bridged to
`SubstrateEvent::SpawnRequest`). `Node::reply_spawn_request(ref, response)`
looks up the stashed handle and dispatches the `SPAWN_REPLY`. The public
`SpawnHandler` trait, `SpawnDecision` enum, and `NodeConfig::spawn_handler`
field are deleted (pre-1.0; `erly-erpc-host-blocking` was their only real
consumer -- every other `spawn_handler` reference in the workspace was
`NodeConfig { spawn_handler: None, .. }`). An unanswered request leaves the
peer's spawn monitor pending, which is exactly OTP's behaviour for an
unanswered `spawn_request` -- so no auto-refuse safety net is needed (the
old drop-guard, which assumed a consumer-held handle, is gone).

**`erly-erpc-host-blocking` rewrite:** `build(handler_fn, worker_threads)
-> Self` (no `SpawnHandler` to install). The decode+decide logic moves into
`handle_event::<S: NodeSubstrate>` (generic) -- refuse a non-`erpc:execute_call/4`
MFA, else allocate a pid, dispatch to the crossbeam pool, reply `Accepted`.
`drain_results::<S>` delivers via `substrate.exit`. The concrete
`handle_node_events(Vec<NodeEvent>, &mut Node)` bridges `NodeEvent::SpawnRequest`
to the generic path. The event model also simplified the host: the
`Arc<Mutex<SharedState>>` pending map that the old synchronous handler
shared with the drive loop is gone -- decode and dispatch now happen in one
place.

## Consequences

- The blocking node uses the event model; `erly-node-tokio` keeps its own
  `SpawnHandler` until it implements `NodeSubstrate` (a separate chunk).
  This is a temporary blocking/tokio asymmetry, acceptable under the
  incremental retrofit.
- `NodeReplyHandle` survives (the trait still requires `reply_handle()` for
  the ADR-0023 deferred-reply surface) but is now exercised only by the
  cross-thread spawn-reply-by-ref path. Whether the `ReplyHandle` surface
  earns its place once erpc replies from the drive loop is a separate
  seam-simplification question, deliberately out of scope here.
- Adding the `SpawnRequest` variant to `SubstrateEvent` requires every
  exhaustive match to handle it; the gen_server host ignores it (a
  gen_server is not a spawn host). Other hosts already use catch-alls or
  `if let`.

## Alternatives considered

- **Keep the synchronous `SpawnHandler`, make only the drive loop generic.**
  Rejected: the install is a `NodeConfig`-time concrete callback a foreign
  substrate cannot provide, so the host would be only half-generic.
- **Keep `SpawnHandler` as a legacy path alongside the event model.**
  Rejected: two ways to do one thing; pre-1.0, dead variants are deleted.

## Update (same day): `ReplyHandle` cut from the seam

The deferred question above -- "whether the `ReplyHandle` surface earns its
place" -- is resolved: **cut**. Investigation of the a custom BEAM VM (the BYO-runtime
consumer the seam exists to serve) confirmed a BYO-substrate runtime is strictly
single-threaded-per-scheduler with synchronous owning-thread replies and has no
cross-thread reply-handle need (its own substrate sketch uses
`reply_gen_call(&mut self, ...)` with no `ReplyHandle`). And after the event
model landed, no consumer uses `reply_handle()`: spawn replies go via the
`&mut self` `reply_spawn_request`, and gen_call defers channel the `Send`
`GenCallEnvelope` back to the owning thread. The original forcing function (ADR
0023's synchronous `SpawnHandler` blocking `poll`, which needed a `Send + Sync`
handle to reply off-thread) was removed by this very ADR.

So `NodeSubstrate::ReplyHandle` + `reply_handle()` are removed from the trait,
and the `NodeReplyHandle` / `DeferredReply` / `drain_deferred_replies` machinery
is removed from `erly-node-blocking`. ADR 0023's *principle* stands
(consumer-controlled deferred replies, no executor in the node); only its
`NodeReplyHandle` *mechanism* is superseded by the event model. `erly-node-tokio`
keeps its own `NodeReplyHandle` until its `NodeSubstrate` reconciliation, which
will adopt the event model and drop it too.

## Update: `erly-node-tokio` retrofit

`erly-node-tokio` now implements `NodeSubstrate` and adopts the event model.
The public `SpawnHandler` trait, `SpawnDecision` enum, `NodeReplyHandle` struct,
`SpawnRequestHandle`, and `NodeConfig::spawn_handler` are deleted, as the
Consequences section anticipated would happen "in a separate chunk."

The implementation is on `NodeSubstrateGuard<'a>`, a thin wrapper over
`tokio::sync::MutexGuard<'a, NodeCore>` returned by `Node::substrate().await`.
The consumer awaits the lock once in its drive loop and then calls sync trait ops
on the guard; the `await` lives in `Node::substrate()`, never behind a trait
method.

Key outcome: the `erly-node-tokio` retrofit forced **no new trait method or
`SubstrateEvent` variant**. The sync `NodeSubstrate` trait served the
`Arc<Mutex<NodeCore>>` async node unchanged. This closes the temporary
blocking/tokio asymmetry the original Consequences section flagged.

- The seam's bet (one sync trait serves all runtimes) now has three confirmations:
  the de-risking stub, the blocking node, and a real async node.
- `erly-erpc-host-tokio` is retrofitted to the same event model: `build`
  returns just the host; `handle_event` / `handle_node_events` / `drain_results`
  are generic over `S: NodeSubstrate`; the `ErpcEvent` type is dropped (no
  tokio-runtime shutdown-event analog of the blocking `PoolShutdown`).
- Contract test: `crates/erly-node-tokio/tests/substrate.rs`.

## Amended 2026-06-12: `reply_spawn_request` carries the requester pid

`reply_spawn_request` gains a `requester: &Pid` parameter:

```
fn reply_spawn_request(&mut self, request_ref: &Ref, requester: &Pid,
                       response: SpawnResponse) -> Result<(), Self::Error>;
```

**Why.** OTP's distributed spawn-reply control frame is
`{DOP_SPAWN_REPLY, Ref, To, Flags, From}` (`erts/emulator/beam/dist.c`
`erts_dsig_send_spawn_reply` lines 1881-1899; `To` sourced from `parent_id` in
`erl_process.c` `erts_send_local_spawn_reply` lines 13104-13108). `To` is the
pid that issued the `spawn_request` -- the process whose
`receive {spawn_reply, Ref, ...}` is blocked. It is a distinct datum from the
spawn ref and is **not** recoverable from `request_ref` alone.

The original seam keyed the reply purely by `request_ref`, leaving each
substrate to recover the requester from its own out-of-band stash. That works
for the native `Node` drivers (`erly-node-{blocking,tokio}`), which stash a
`SpawnRequestHandle` keyed by ref carrying `to: Pid` -- a stash they must keep
anyway for the deferred-reply timeout sweep, which fires with no host call to
supply a requester. It does **not** work for a **stash-free** substrate: a
foreign scheduler (the consumer's `NodeSubstrate` shape) that surfaces
`SubstrateEvent::SpawnRequest` and replies by ref without retaining a per-ref
slot has no way to reconstruct `To`, so the requester hangs.

The host always holds the requester: it is `request.from` from the surfaced
`SpawnRequest` (already a field; **no value-type change is needed**). Threading
it through the reply op makes the seam contract self-sufficient -- a substrate
need not duplicate the ref-keyed stash to answer a reply -- and is faithful to
OTP's frame, which carries `To` explicitly rather than deriving it.

**Implementor guidance.** A stash-free substrate uses `requester` directly as
the `To` of the reply frame. A substrate that already stashes the requester
keyed by ref (the native `Node` drivers) may treat its stashed copy as
authoritative and ignore the param; the two are the same pid. The native
drivers' inherent `Node::reply_spawn_request` / `NodeCore::reply_spawn_request`
keep their 2-arg shape (the stale-request sweep shares that path and has no
host-supplied requester); only the `NodeSubstrate` trait impl gains the param.

Call sites updated: `erly-erpc-host-{blocking,tokio}` pass `&request.from`. The
conformance `StubSubstrate` records the routed requester
(`StubSubstrateOp::SpawnReply { requester, .. }`); a new
`erly-erpc-host-blocking` dispatch test
(`reply_routes_to_request_from_as_requester`) pins that the host routes the
reply to `request.from`.

This unblocks the consumer's cluster-path erpc host (the consumer ADR 0015 amendment,
Decision 2b), whose foreign-scheduler substrate is stash-free.
