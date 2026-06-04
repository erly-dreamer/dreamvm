# Event-queue dist -> scheduler delivery design

Replace inline `node.poll_all(scheduler.process_table_mut())`
mutation with a thread-safe `DistInbox` that the dist coordinator
pushes events onto and the scheduler drains at slot entry. Closes
task #5.

Read-only design report. Owner: post-v0.5 substrate sweep.

## Why

Today's coupling: every dist signal arm calls
`table.deliver_external(...)` / `table.push_signal_to(...)` /
`proc_table.pending_wakeups.push(...)` synchronously. That requires
the caller to hold `&mut ProcessTable` -- which is inside
`Scheduler`. Splitting the dist coordinator onto its own thread
required wrapping the scheduler in `Mutex<Scheduler>`. That mutex is
the bottleneck.

Per the backlog: "collect inbound dist events on the dist side
without touching ProcessTable, push them onto a thread-safe inbox
(the same pattern `socket_delivery` and `async_bif::drain` already
use), and have the scheduler drain the inbox at slot entry."

Also fixes the daemon's 50ms idle poll (active-yield-vs-50ms-poll
trade) -- gate on `dist_inbox.is_empty()` like the existing
`has_pending_traps` gate.

## Current substrate inventory

### `router.rs::route_message` -- mutates ProcessTable

- 330 -- SEND -> `table.deliver_external`
- 355 -- SEND_SENDER -> `table.deliver_external`
- 400 -- REG_SEND -> `table.deliver_external`
- 425 -- EXIT / EXIT2 / PAYLOAD_EXIT(_TT) -> `push_exit_signal`
- 475 -- LINK -> `push_signal_to`
- 505 -- MONITOR_P (pid arm) -> `push_signal_to`
- 557 -- DEMONITOR_P -> `table.get_mut(&key)` + `proc.monitors_in.remove`
- 595-605 -- MONITOR_P_EXIT -> `push_signal_to`
- 630-640 -- PAYLOAD_MONITOR_P_EXIT -> `push_signal_to`
- 658 -- UNLINK_ID -> `push_signal_to`
- 828-833 -- `push_signal_to` helper writes
  `proc.push_signal(signal)` + `pending_wakeups.push(key.clone())`

### `client.rs::PeerConnection::route_events` line 320

`pub async fn route_events(&mut self, events, proc_table: &mut
ProcessTable, ...)` -- entire routing phase is `&mut ProcessTable`.

### `node.rs::DreamNode`

- 1391 -- `push_signal(&self, to, signal, &mut ProcessTable)`
- 1431 -- `monitor_nodes(...)` mutates `proc.flags.monitor_nodes_count`
- 1451 -- `demonitor_nodes(...)` same
- 1676 -- `nodedown_fanout(&mut self, node, cause, &mut ProcessTable)`
- 1724 -- `deliver_nodedown_to_subscribers(&self, node, cause, &mut ProcessTable)`
- 1863 -- `drain_pending_nodeups(&mut self, &mut ProcessTable)`
- 1578 -- `poll_all(&mut self, proc_table: &mut ProcessTable)` -- top-level entry

### `daemon_cmd.rs` -- holds the mutex

- 992 -- `node.drain_pending_nodeups(scheduler.process_table_mut())`
- 998 -- `node.poll_all(scheduler.process_table_mut()).await`
- 1015 -- `node.dial_seeds(seeds, scheduler.process_table_mut()).await`
- 1153 -- `scheduler.process_table_mut().take_pending_dist_sends()`

## Existing patterns to mirror

### `socket_delivery` (`dreamvm-resources/src/socket_delivery.rs`)

- Producer: tokio reader task in `dreamvm-bif-inet` /
  `dreamvm-bif-ssl` sends `SocketMessage` via std `mpsc::Sender`.
- Consumer: `Scheduler::deliver_async_io_messages` at top of
  `run_one` (sched line 1775); calls `socket_delivery::drain()`,
  converts to BEAM tuples, pushes into owner's mailbox via
  `deliver_to_mailbox`.

### `async_bif::drain` (`dreamvm-resources/src/async_bif.rs`)

Identical shape. `arm(owner, rx)` inserts into
`REGISTRY: OnceLock<Mutex<Registry>>`. `drain()` calls
`rx.try_recv()` per entry. Scheduler's `resume_completed_traps`
writes `task.interp.x_regs[0] = completed.result` + `pool.wake(pid)`.

**Key invariant**: producer never touches ProcessTable; pushes only
onto a global channel-registry. Scheduler drains and performs all
ProcessTable mutations itself, at slot entry, single-threaded.

## Proposed shape

### `DistEvent` enum

```rust
// dreamvm-resources/src/dist_inbox.rs (layer 5)
pub enum DistEvent {
    Send { to: ErlPid, msg: Term },
    Exit {
        to: ErlPid,
        from: ErlPid,
        reason: ExitReason,
        link_exit: bool,
    },
    Link { to: ErlPid, from: ErlPid },
    Unlink { to: ErlPid, from: ErlPid, id: u64 },
    MonitorP { to: ErlPid, ref_: ErlRef, by: ErlPid },
    DemonitorP { to: ErlPid, ref_: ErlRef },
    MonitorPExit { to: ErlPid, ref_: ErlRef, from: ErlPid, reason: Term },
    NodeUp { node: String },
    NodeDown {
        node: String,
        cause: NodeDownCause,
        link_pairs: Vec<(ErlPid, ErlPid)>,
        local_monitors: Vec<(ErlPid, ErlRef, ErlPid)>,
    },
}
```

ETF -> DREAM term conversion + `strip_creation` normalization happen
dist-side before push; scheduler receives ready-to-apply values.

### `DistInbox` + sync primitive

```rust
pub struct DistInbox {
    inner: Arc<Mutex<Vec<DistEvent>>>,
}
pub struct DistInboxSender { inner: Arc<Mutex<Vec<DistEvent>>> }
pub struct DistInboxReceiver { inner: Arc<Mutex<Vec<DistEvent>>> }

impl DistInboxSender {
    pub fn push(&self, event: DistEvent) {
        self.inner.lock().expect("dist inbox poisoned").push(event);
    }
}
impl DistInboxReceiver {
    pub fn drain(&self) -> Vec<DistEvent> {
        std::mem::take(&mut self.inner.lock().expect("dist inbox poisoned"))
    }
    pub fn is_empty(&self) -> bool {
        self.inner.lock().expect("dist inbox poisoned").is_empty()
    }
}
```

`Arc<Mutex<Vec>>` is the right primitive: one producer thread, one
consumer thread, non-blocking drain. Lock-free queue
(`crossbeam::SegQueue`) is a future optimization.

### Dist coordinator pushes (no ProcessTable touch)

```rust
pub fn collect_dist_events(
    msg: Box<DistMessage>,
    atom_table: &Arc<AtomTable>,
    inbox: &DistInboxSender,
) -> Option<Box<DistMessage>> /* reply */ {
    match *msg {
        DistMessage::Send { to, message, .. } => {
            if let Ok(dream_msg) = etf_to_dream(&message, atom_table) {
                inbox.push(DistEvent::Send {
                    to: strip_creation(to),
                    msg: dream_msg,
                });
            }
            None
        }
        DistMessage::MonitorP { from, to: MonitorTarget::Pid(target), ref_ } => {
            inbox.push(DistEvent::MonitorP {
                to: strip_creation(target),
                ref_,
                by: from,
            });
            None
        }
        // ... all other arms
    }
}
```

Liveness check for `noproc` MONITOR_P_EXIT reply moves to scheduler:
if pid absent from ProcessTable, scheduler pushes the reply onto a
per-connection reply queue (see Q1).

### Scheduler drains at slot entry

```rust
fn drain_dist_inbox(&mut self) {
    for event in self.dist_inbox.drain() {
        match event {
            DistEvent::Send { to, msg } => {
                self.table.deliver_external(&to, msg);
            }
            DistEvent::Exit { to, from, reason, link_exit } => {
                if let Some(proc) = self.table.get_mut(&to) {
                    proc.push_signal(Signal::Exit {
                        from: DreamPid::new(from), reason, link_exit,
                        normal_kills: false,
                    });
                    self.table.pending_wakeups.push(to);
                }
            }
            DistEvent::NodeDown { node, cause, link_pairs, local_monitors } => {
                // synthesize Exit signals + Down signals
                // deliver {nodedown, Node} to monitor_nodes subscribers
            }
            // ...
        }
    }
}
```

Called at top of `run_one`, alongside `deliver_async_io_messages`
and `resume_completed_traps`, before `pool.dequeue()`.

### Wakeup

Common case: no cross-thread wakeup. Daemon loop's `Drained` path
currently sleeps `50ms`. Fix:

```rust
let busy = !drained || scheduler.has_pending_traps() || !dist_inbox.is_empty();
```

Multi-threaded scheduler (v0.6): `tokio::sync::Notify` or `Condvar`
on the scheduler thread; dist thread calls `notify_one()` after
pushing. Additive.

## Migration order

**Chunk 1**: Add `DistEvent` enum + `DistInbox` type to
`dreamvm-resources`. No callers yet. Pure addition.

**Chunk 2**: Rewrite `router.rs::route_message` to
`collect_dist_events(msg, atom_table, inbox)`. Keep `route_message`
as a compatibility shim. Wire `DreamNode::poll_all` to create a
temporary inbox + call into scheduler via new
`Scheduler::apply_dist_events`. `poll_all` still takes
`&mut ProcessTable` for the shim.

**Chunk 3**: Move `drain_dist_inbox` into `run_one`; remove
`&mut ProcessTable` from `DreamNode::poll_all`. Daemon stops
calling `scheduler.process_table_mut()` in dist path.
`DreamNode::poll_all` takes `&DistInboxSender` instead. Remove
`drain_pending_nodeups(&mut ProcessTable)` -- NodeUp goes through
inbox.

**Chunk 4**: Remove the compatibility shim. Delete
`Scheduler::process_table_mut` usage from `daemon_cmd.rs` for the
dist path. `Mutex<Scheduler>` requirement disappears; scheduler can
move to its own thread.

**Chunk 5**: Fix the 50ms idle sleep. Gate on
`!dist_inbox.is_empty()`.

## Multi-scheduler readiness (v0.6)

Single shared inbox does NOT suffice. Each `DistEvent::Send` for pid
P should be drained by the scheduler that owns P.

**Recommended**: per-scheduler inbox + a `DistInboxRouter` on the
dist side that routes by target pid:

```rust
pub struct DistInboxRouter {
    shards: Vec<DistInboxSender>,
}
impl DistInboxRouter {
    pub fn route(&self, event: DistEvent) {
        let shard = self.target_shard(&event);
        self.shards[shard].push(event);
    }
}
```

Build with this interface now; v0.6 swaps `target_shard` body. For
v0.5 single-scheduler `Vec` has one sender; same interface. `NodeDown`
fans out to all shards.

## Coordination with trap substrate

Both refactors add work at top of `run_one`. After both land, the
slot-entry sequence is:

1. `expire_timers`
2. `drain_table_signal_wakeups`
3. `deliver_async_io_messages`
4. `resume_completed_traps` (polls `proc.pending_trap` after #4 lands)
5. `drain_dist_inbox` (new)
6. `pool.dequeue` + slot execution

The trap refactor touches `async_bif.rs` + `Process` + the
scheduler's `Err(InterpError::Trapped)` arm. This refactor touches
`router.rs` + `node.rs` + the daemon loop. No shared type modified
by both. Independent.

**Sequencing**: events queued in step 5 are picked up at step 2 of
the next `run_one` call, which is BEAM-faithful (messages queued
externally not visible until next slot boundary).

## Tests that must stay green

- `dreamvm-node/tests/live_node.rs`
- `dreamvm-node/tests/multi_peer_pool.rs`
- `dreamvm-node/tests/concurrent_drive.rs`
- `dreamvm-node/tests/nodedown_fanout.rs`
- `dreamvm-node/tests/local_pid_wire_identity.rs`
- `dreamvm-node/tests/pg_cross_node_convergence.rs`
- `dreamvm-node/tests/pg_host_wiring.rs`
- `dreamvm-distribution/src/router.rs` inline tests (rewrite for
  `collect_dist_events` after chunk 2)
- `dreamvm-acceptance/tests/cluster.rs`
- `dreamvm/tests/phase6_3_liveview_mount.rs`

## Open questions

**Q1**: noproc MONITOR_P_EXIT reply routing. When
`collect_dist_events` runs without ProcessTable, cannot check pid
liveness. Solution: always push `DistEvent::MonitorP`; scheduler
checks liveness and pushes reply onto `pending_dist_sends` (or a
new connection-keyed reply channel). Owner sign-off needed.

**Q2**: connection-level link/monitor recording. Currently
`route_events` (line 337-360) records dist link/monitor state on
`PeerConnection` (`self.dist_links.insert`, `self.local_monitors`).
Either (a) dist side still does this recording before pushing the
`DistEvent`, or (b) include connection key in `DistEvent`. Option (a)
simpler: connection-level bookkeeping stays dist-side; only
ProcessTable writes move to scheduler.

**Q3**: DEMONITOR_P inline removal. Currently DEMONITOR_P removes
`proc.monitors_in[ref]` inline (synchronously). Under inbox model
becomes a `DistEvent::DemonitorP` queued and applied at scheduler.
Window between peer sending DEMONITOR_P and scheduler applying it
where a local exit could fire a spurious DOWN to the remote watcher.
OTP also has this window (DEMONITOR_P async at target's signal drain);
BEAM-compat unchanged. Confirm with OTP semantics owner.

**Q4**: `dial_seeds` still takes `&mut ProcessTable`. At
`daemon_cmd.rs:1015` only to pass to `DreamNode::connect`, which
passes it to nothing (`_proc_table` parameter unused). Already a
no-op. Remove in chunk 3.

**Q5**: Inbox placement. `DistInbox` should live in
`dreamvm-resources` (layer 5). If `DistEvent` needs `ExitReason` from
`dreamvm-process` (layer 6), that's a layer cycle. Alternative: use
raw `Term` in `DistEvent` and convert in the scheduler. Decide
before chunk 1.
