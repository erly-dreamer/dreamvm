# rizer-supervisor-host-blocking

**Status:** anticipated (Wave 5 of the concurrency buildout)

**Layer:** 8 (depends on `rizer-node-blocking` at layer 7; ADR 0031)

**Purpose:** Local supervisor tree hosted by `rizer-node-blocking`. A
`SupervisorHost` tracks a set of child processes, monitors them via
`Node::monitor`, and applies a restart strategy when any child exits.

---

## Scope

### In scope

- `SupervisorHost::with_node(&mut Node, RestartStrategy, max_restarts, max_seconds)`
  -- constructs the host, allocating a local pid and a trap-exit mailbox.
- `RestartStrategy`: `OneForOne`, `OneForAll`, `RestForOne`,
  `SimpleOneForOne`.
- `ChildSpec` -- `id: Atom`, `start_fn: StartFn` (Arc'd closure returning
  `Pid`), `restart_type: RestartType`, `shutdown_timeout_ms: u64`,
  `child_type: ChildType`.
- `RestartType`: `Permanent`, `Transient`, `Temporary`.
- `ChildType`: `Worker`, `Supervisor`.
- `start_child` -- named child start; rejected for `SimpleOneForOne`.
- `start_dynamic_child` -- dynamic child start for `SimpleOneForOne`.
- `terminate_child` -- send exit + remove; demonitor before removal.
- `which_children` -- snapshot of `(id, pid, child_type, restart_type)`.
- `count_children` -- `specs / workers / supervisors / active` counts,
  matching OTP `supervisor:count_children/1`.
- Restart intensity: sliding-window tracker, `IntensityTracker`, over
  `(max_restarts, max_seconds)`; returns
  `Err(SupervisorHostError::MaxRestartIntensityExceeded)` when exceeded.
- `handle_mailbox_event(MailboxEvent, &mut Node)` -- consumer drives the
  host from their poll loop; handles `MonitorDown` and `Exit` variants.
- `handle_node_events(&[NodeEvent], &mut Node)` -- convenience no-op
  wrapper for `NodeEvent`s (supervisor signals flow through mailbox).
- `SupervisorHostError`: `Node`, `ChildAlreadyRegistered`, `ChildNotFound`,
  `ChildStartFailed`, `MaxRestartIntensityExceeded`,
  `SimpleOneForOneRequiresDynamic`.

### Out of scope

- **No thread ownership**: the supervisor does not own or spawn threads;
  consumers drive it from their poll loop (out-of-domain; the host-crate
  model is explicitly driver-supplied).
- **No `sys:` message handling** at the supervisor level: `sys:get_status`
  on the supervisor's pid times out (deferred; needs the genserver path or
  a dedicated sys-message handler; no consumer needs this yet).
- **No distributed supervisor** (`rpc`-coordinated multi-node restart):
  out-of-domain; `SupervisorHost` is local-node only.
- **No `which_children` pid liveness verification** (deferred; the pid
  returned is the last known pid; a child that exited before a `MonitorDown`
  fires is shown as running until the event is processed -- same trade-off
  OTP makes).
- **No structured shutdown sequence with timeout enforcement**: `terminate_child`
  sends an exit and removes the entry; it does not wait for the child to
  acknowledge shutdown within `shutdown_timeout_ms` (deferred; requires a
  blocking wait or a second monitor, complicates the drive loop; OTP enforces
  this with a timer, not a synchronous wait).

---

## Design notes

### `start_fn` type

`ChildSpec::start_fn` is `Arc<dyn Fn(&mut Node) -> Result<Pid,
SupervisorHostError> + Send + Sync + 'static>` (aliased as `StartFn`).
`Arc` rather than `Box` so the supervisor can clone the arc before calling
it, releasing the borrow on `self.children` first. This is the only safe
way to call a stored `Fn` while also mutating other fields of `self`.

Storing child specs in a `Vec<ChildEntry>` means `ChildSpec` must be
object-safe. An `Arc<dyn Fn>` is; a generic parameter on `ChildSpec` would
not be storable in a homogeneous `Vec`.

### Drive loop integration

`SupervisorHost` is `!Send` (it holds a `Node`-issued `Mailbox`, which is
`!Send` because the underlying `NodeCore` is `Rc<RefCell<...>>`). The
consumer drives the host in the same thread as the `Node`:

```rust
loop {
    let _events = node.poll(timeout);
    while let Ok(Some(event)) = sup.mailbox().try_recv() {
        sup.handle_mailbox_event(event, &mut node)?;
    }
}
```

### Monitor vs link for child tracking

The supervisor uses `Node::monitor` (not `Node::link`) to detect child
exits. Monitors are cleaner for supervisor semantics: the `MonitorDown`
event carries the exit reason without the link-propagation side effects.
The supervisor's own mailbox has `trap_exit: true` so that an `Exit` signal
from a linked process is also delivered as a `MailboxEvent::Exit` (fallback
path; most signals arrive as `MonitorDown`).

### Intensity semantics

Matches OTP `supervisor.erl`'s `add_restart/1`: a sliding-window deque of
`Instant` timestamps; entries older than `max_seconds` are evicted before
the new restart is recorded; exceeded when `history.len() > max_restarts`.

---

## Performance budget

**Workload:** small supervisor trees (2-20 children), millisecond-scale
restart latency. No benchmark required pre-v0.1; the critical path is
`O(n)` over child count for `OneForAll` / `RestForOne` strategies, which
is acceptable at this scale.

---

## Dependencies

| Crate | Layer | Role |
|-------|-------|------|
| `rizer-node-blocking` | 7 | Node substrate: pid allocation, mailbox, monitor, exit, reply |
| `rizer-symbols` | 1 | `Atom`, `Pid`, `Ref`, `MonitorTarget` |
| `rizer-etf` | 2 | `Term` (exit reasons) |
| `thiserror` | -- | error derive |

Dev: `rizer-epmd-blocking` (test `NodeConfig` construction),
`rizer-otp-harness` (available for future live tests).

---

## Test coverage

`tests/strategies.rs` -- 18 integration tests + 4 unit tests (intensity):

- `one_for_one` start/count, duplicate-id rejection, permanent restarts on
  abnormal/normal exit.
- `transient` restart on abnormal; no restart on normal or shutdown.
- `temporary` never restarts; spec removed after exit.
- `one_for_all` restarts all children on any failure.
- `rest_for_one` restarts failed + subsequent children only.
- `simple_one_for_one` rejects `start_child`, dynamic child restarts.
- Restart intensity exceeded.
- `terminate_child` removes entry; `ChildNotFound` on unknown id.
- `which_children` / `count_children` snapshot correctness.
- Stale `MonitorDown` ref silently ignored.
