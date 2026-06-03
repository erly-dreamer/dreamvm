# Substrate cleanup 03: event-queue dist→scheduler delivery

> **Status:** scoped, can land in parallel with #02 (they're independent
> in shape).
> **Backlog item:** *Substrate architecture cleanups* #3.
> **Rough size:** 1-2 sessions. Mostly contained in `dreamvm-node` and
> `dreamvm-distribution`; small touch in `dreamvm-sched`.
> **Why this priority:** required precondition for cleanly splitting the
> scheduler off onto its own OS thread. Today
> `node.poll_all(scheduler.process_table_mut())` is the reason Phase
> 6.3's thread-split needed `Arc<tokio::sync::Mutex<Scheduler>>` in the
> first place.

## What this is

Today `dreamvm-node::DreamNode::poll_all` takes `&mut ProcessTable`
and mutates it inline:

```rust
pub async fn poll_all(
    &mut self,
    proc_table: &mut ProcessTable,
) -> Result<usize, NodeCoordError> {
    // Phase 1: gather wire events from every peer concurrently.
    let gathered = join_all(self.pool.iter_mut().map(|(node, peer)| async move {
        (node.clone(), peer.conn.poll_events(POLL_READ_WINDOW).await)
    })).await;

    // Phase 2: route the gathered events SEQUENTIALLY per peer.
    for (node, result) in gathered {
        if let Some(peer) = self.pool.get_mut(&node) {
            peer.conn.route_events(events, proc_table, &atom_table).await?;
        }
    }
    // ...
}
```

This forces the dist coordinator to hold `&mut Scheduler` (or its
`ProcessTable`) for the duration of poll_all -- a single OS thread or
a shared-mutex split. Both shapes have trade-offs (the mutex shape
was where Phase 6.3 got stuck this session).

The fix is the same pattern `socket_delivery` and `async_bif::drain`
already use today: dist collects events, pushes onto a thread-safe
inbox, returns. The scheduler drains the inbox at slot entry.

## Target shape

### A new `dreamvm-resources::dist_delivery` module

Mirrors `socket_delivery` exactly. Lives in `dreamvm-resources`
because both `dreamvm-distribution` (the producer) and `dreamvm-sched`
(the consumer) depend on it; layer 5 is where they meet.

```rust
//! `dreamvm-resources::dist_delivery`
//!
//! Cross-thread delivery seam between the dist coordinator (producer)
//! and the scheduler (consumer). Mirrors socket_delivery and
//! async_bif: producers push DeliveryIntents; the scheduler drains
//! once per slot.

pub struct DeliveryIntent {
    pub target: Pid,
    pub message: Term,
    pub origin: DeliveryOrigin,
}

pub enum DeliveryOrigin {
    /// Cross-node BEAM message (DOP_SEND etc).
    DistMessage { from_node: Atom },
    /// nodedown fan-out (link Exit, monitor Down, monitor_nodes notif).
    NodeDown { peer: String, cause: NodeDownCause },
    /// pg overlay update (DOP-style sync from a peer's pg host).
    PgOverlay,
}

/// Push a delivery intent into the inbox. Called by the dist coordinator
/// from `route_events`.
pub fn push(intent: DeliveryIntent) { ... }

/// Drain all pending intents. Called by the scheduler at slot entry.
/// Returns intents in FIFO order (matching OTP message ordering).
pub fn drain() -> Vec<DeliveryIntent> { ... }

/// `true` if the inbox has at least one pending intent. Cheap check
/// the scheduler uses to decide whether to drain.
pub fn has_pending() -> bool { ... }
```

### `node.poll_all` becomes infallible-w/o-scheduler

```rust
/// Poll every peer once; route inbound dist traffic into the
/// dist_delivery inbox. The scheduler drains the inbox at slot
/// entry. Returns the count of events routed.
pub async fn poll_all(&mut self) -> Result<usize, NodeCoordError> {
    let gathered = join_all(/* ... gather phase, unchanged ... */).await;

    let mut routed = 0;
    for (node, result) in gathered {
        let events = match result { /* ... unchanged error handling ... */ };
        if let Some(peer) = self.pool.get_mut(&node) {
            // route_events no longer takes proc_table; it pushes
            // intents onto dist_delivery instead.
            let outcome = peer.conn.route_events(events, &atom_table).await?;
            routed += outcome.routed;
        }
    }
    self.flush_pg_outbound().await?;
    Ok(routed)
}
```

### `route_events` mutates dist_delivery instead of ProcessTable

```rust
// dreamvm-distribution/src/client.rs
pub async fn route_events(
    &mut self,
    events: Vec<DistEvent>,
    atom_table: &Arc<AtomTable>,
) -> Result<PollOutcome, DistError> {
    for event in events {
        match event {
            DistEvent::Message(msg) => {
                // Build a DeliveryIntent for each target.
                let intent = build_delivery_intent(&msg, atom_table)?;
                dreamvm_resources::dist_delivery::push(intent);
            }
            // ... other events ...
        }
    }
    Ok(/* outcome */)
}
```

The peer-level link/monitor state recording (still mutates
`self.dist_links` etc.) stays sync inline; only the
message-delivery-into-ProcessTable hop moves to the queue.

### Scheduler drains dist_delivery at slot entry

```rust
// dreamvm-sched/src/lib.rs, inside run_one()
self.expire_timers();
self.drain_table_signal_wakeups();
self.deliver_async_io_messages();
self.poll_trap_futures();                    // task #02
self.deliver_dist_messages();                // NEW

let pid = self.pool.dequeue();
// ... unchanged ...
```

```rust
fn deliver_dist_messages(&mut self) {
    for intent in dreamvm_resources::dist_delivery::drain() {
        match intent.origin {
            DeliveryOrigin::DistMessage { .. } => {
                self.deliver_to_mailbox(&intent.target, intent.message);
            }
            DeliveryOrigin::NodeDown { peer, cause } => {
                // Fan-out: link Exits, monitor Downs, monitor_nodes
                // notifs. The dist side queued one intent per affected
                // local process; here we just deliver each.
                self.deliver_to_mailbox(&intent.target, intent.message);
            }
            DeliveryOrigin::PgOverlay => {
                self.deliver_to_mailbox(&intent.target, intent.message);
            }
        }
    }
}
```

The nodedown fan-out becomes slightly trickier: today
`DreamNode::nodedown_fanout` walks links/monitors of the dropped peer
and calls `proc_table` directly. With the queue, the dist side has to
*enumerate the affected local processes from its own link/monitor
state* (which it already tracks) and push one intent per affected
process. The scheduler just delivers each intent without knowing the
fanout shape.

This is BEAM-faithful (each affected process receives one signal) and
loses no information; it just moves the iteration from
"`proc_table` side" to "`dreamvm-distribution` side" (which is where
the link/monitor tables already live).

## Why this is cleaner

1. **No shared `&mut Scheduler` between dist and scheduler threads.**
   The dist coordinator runs on the tokio block_on thread; the
   scheduler runs on its own std::thread; they communicate through
   the `dist_delivery` queue. Same pattern as `socket_delivery` and
   `async_bif`.

2. **`poll_all` becomes faster.** No await across the routing phase
   (the queue push is sync). The dist side never waits on the
   scheduler.

3. **The Phase 6.3 thread-split is now obvious.** With #02 (trap
   state on Process) and #03 (event-queue) both in place, the
   scheduler is fully independent of the dist coordinator. The
   `run_until_signal` shape becomes the clean version of what I
   tried this session, no shared mutex.

4. **Multi-scheduler-ready.** When v0.6 wants multiple schedulers,
   each gets its own delivery inbox (or a single shared inbox with
   sharding by target pid hash). The producer side doesn't care.

## Crates affected

1. **`dreamvm-resources/src/lib.rs`** -- add a new
   `dist_delivery.rs` module mirroring `socket_delivery.rs`'s shape.
2. **`dreamvm-distribution/src/client.rs`** -- `route_events`
   signature loses `proc_table`; calls `dist_delivery::push`
   instead.
3. **`dreamvm-distribution/src/router.rs`** -- the inner
   `route_message` helpers refactor to return `DeliveryIntent`s
   instead of calling `proc_table.send` / `proc_table.send_signal`
   inline. Most of the work lives here.
4. **`dreamvm-node/src/node.rs`** -- `poll_all` and
   `nodedown_fanout` drop the `&mut ProcessTable` parameter. The
   fan-out walks `self.pool` and `dist_links` / `dist_monitors` to
   enumerate affected local pids and pushes intents.
5. **`dreamvm-node/src/c7_pg.rs`** (or wherever pg-overlay fan-out
   lives) -- same refactor: queue intents instead of calling
   ProcessTable directly.
6. **`dreamvm-sched/src/lib.rs`** -- add `deliver_dist_messages()`
   method, call it at slot entry.
7. **`dreamvm-cli/src/daemon_cmd.rs`** -- `run_until_signal` no
   longer needs `Arc<Mutex<Scheduler>>`. The drive thread owns
   scheduler; the dist coordinator never touches it. (This is the
   clean version of what Phase 6.3 attempted.)

## Testing

Per-crate:
- `dreamvm-resources/src/dist_delivery.rs` gets unit tests mirroring
  `socket_delivery`'s shape (push/drain/has_pending).
- `dreamvm-distribution::route_events` unit tests update to assert
  on pushed intents instead of `proc_table` state.

Integration:
- `dreamvm-node::poll_all_with_no_connections_returns_zero` style
  tests update.
- The 3-node `tls_mesh` oracle should still pass end-to-end.
- The minimal-daemon harness (task #11) becomes the natural place
  for queue-based delivery validation.

## Sequencing vs other tasks

- **Independent of #01 (eliminate sync block_on).** Can land in
  parallel.
- **Independent of #02 (trap state on Process).** Can land in
  parallel; they touch different substrate code.
- **Required precondition for the clean Phase 6.3 thread-split.**
  Without this, the daemon's `run_until_signal` needs either a
  mutex on Scheduler or to keep scheduler on the block_on thread.
- **Required precondition for any multi-scheduler design.** Single
  inbox today; the producer doesn't care if the consumer is one
  thread or many.

## Open questions

- **Inbox bounded vs unbounded?** Socket_delivery is unbounded. Dist
  message traffic is bounded by peer-side flow control (TCP backpressure
  + the dist protocol's read window). Unbounded matches the existing
  pattern. Worth measuring under high cross-node throughput later;
  not a v1 concern.

- **Intent enum vs message enum.** `DeliveryIntent` could be a single
  flat enum (DistMessage / NodeDown / PgOverlay) or a `target + msg`
  pair with origin metadata. The flat enum is clearer for the consumer
  (one match arm per origin); the pair is leaner. Recommend the flat
  enum -- the consumer's deliver_to_mailbox is the same call anyway,
  and the metadata is useful for tracing.

- **Ordering guarantees.** Per OTP, message delivery between two
  processes is FIFO. The queue must preserve FIFO order for messages
  with the same `(target_pid, source_peer)` pair. A single Mutex'd
  Vec preserves this naturally. If we ever shard, we need
  source-peer-pinned ordering -- worth flagging now even if not
  implementing.

## What's intentionally NOT in scope

- Sharding the inbox by pid. v1 is single Mutex'd queue.
- Backpressure / inbox-full handling. Bounded inbox is future work.
- Replacing socket_delivery and async_bif with this same shape (they
  are already in this shape).
- Tracing integration. That's task #10.
