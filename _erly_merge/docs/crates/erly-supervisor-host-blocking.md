# erly-supervisor-host-blocking

**Status:** anticipated (Wave 5 of the concurrency buildout)

**Layer:** 8 (depends on `erly-node-blocking` at layer 7; ADR 0031)

**Purpose:** Local supervisor tree hosted by `erly-node-blocking`. A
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
  `Pid`), `restart_type: RestartType`, `shutdown: Shutdown`,
  `child_type: ChildType`, `modules: Modules`.
- `RestartType`: `Permanent`, `Transient`, `Temporary`.
- `ChildType`: `Worker`, `Supervisor`.
- `Shutdown`: `BrutalKill`, `Timeout(ms)`, `Infinity` -- maps to OTP's
  `shutdown() = brutal_kill | timeout()` (`supervisor.erl:354`). Selects
  the termination exit reason (`kill` vs `shutdown`). The synchronous
  monitor-and-wait plus timeout/infinity escalation it enables is a
  must-build-before-ready item (see below).
- `Modules`: `List(Vec<Atom>)`, `Dynamic` -- maps to OTP's
  `modules() = [module()] | dynamic` (`supervisor.erl:351`); surfaced as
  the fourth `which_children` element. Stated explicitly per child because
  host children start from an opaque closure with no MFA; OTP's automatic
  `[M]` derivation (`supervisor.erl:2182-2184`) cannot apply.
  `Dynamic` is the OTP-faithful default for any closure child whose module
  set is not statically known -- use `List` only when the exact modules are
  known and release-handler visibility is needed. OTP uses `dynamic` for
  the same reason with `gen_event` managers and `supervisor_bridge` style
  children.
- `start_child` -- named child start; rejected for `SimpleOneForOne`.
- `start_dynamic_child` -- dynamic child start for `SimpleOneForOne`.
- `terminate_child` -- send exit + remove; demonitor before removal.
  Rejected by id on `SimpleOneForOne` with `SimpleOneForOneTerminateByPid`
  (OTP `{error, simple_one_for_one}`, `supervisor.erl:1098-1101`).
- `which_children` -- snapshot of `(id, pid, child_type, modules)`
  matching OTP's `{Id, Pid, Type, Modules}` 4-tuple
  (`supervisor.erl:1169-1180`); `id` is the atom `undefined` for
  `SimpleOneForOne` children (`supervisor.erl:1162-1167`).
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
  `SimpleOneForOneRequiresDynamic`, `SimpleOneForOneTerminateByPid`.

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

### Must build before ready

These are in-domain OTP supervisor behaviours that a tool builder
hosting a supervisor tree would expect. Each is an engineering-bounded
buildout item, not a permanent omission; they gate the `ready` flip
(ADR 0005). The synchronous-shutdown items are sequenced first because
several others depend on the wait-for-DOWN machinery they introduce.

- **Synchronous child shutdown (wait for DOWN + escalation).**
  `do_terminate_one` currently sends the exit signal fire-and-forget and
  immediately clears the pid. OTP's `shutdown/1`
  (`supervisor.erl:1609-1657`) monitors the child, blocks on
  `{'DOWN', Mon, process, Pid, Reason}`, and escalates: `brutal_kill`
  sends `exit(Pid, kill)` and waits; a `timeout()` sends
  `exit(Pid, shutdown)`, waits up to `Time`, then sends
  `exit(Pid, kill)`; `infinity` waits without a deadline. This is the
  guarantee that a replacement child does not start before the old child
  has released its resources. *Engineering shape:* the blocking host has
  no mailbox blocking primitive of its own; the wait must drive the
  `Node` (poll the supervisor mailbox for the child's `MonitorDown`)
  until the DOWN arrives or the deadline fires, then proceed. The
  `Shutdown` enum (already landed) supplies the per-child reason and
  deadline. *Trigger:* before `ready`; foundational to the items below.

- **Stale-DOWN handling across a group restart.** Subsumed by the
  synchronous-shutdown item. Today `restart_all` clears `monitor_map`
  before any DOWN is observed, so DOWN signals from the terminated
  children are dropped at `on_monitor_down` (no map entry) and new
  children may start while old ones are still dying. Once each
  `do_terminate_one` waits for its child's DOWN before returning (as OTP
  does per `terminate_children` -> `shutdown/1`), the clear-then-restart
  window closes; the group-restart ordering becomes terminate-all-and-
  confirm, then start. *Trigger:* lands with synchronous shutdown.

- **Observable error/event surface.** Foundation and host crates do not
  log (stewardship: resilience -- foundations return data). OTP emits
  `?report_error(child_terminated | shutdown_error | start_error, ...)`
  and `?report_error(shutdown, reached_max_restart_intensity, ...)` at
  `supervisor.erl:1426-1444`, `1519-1539`, `1588-1597`, `1487-1490`. The
  host currently returns `Result<(), SupervisorHostError>` from
  `handle_*` and otherwise swallows child crashes, shutdown errors, and
  start failures silently. *Engineering shape:* a designed
  `SupervisorEvent` value surface (child terminated with reason, shutdown
  error, start error, max-intensity reached) returned to / pollable by
  the consumer -- an event stream, NOT a logger. The consumer decides
  whether to log. *Trigger:* before `ready`; a tool builder cannot
  monitor a crash-looping child without it.

- **`auto_shutdown` supervisor flag.** OTP 25+ flag
  `never | any_significant | all_significant` (`supervisor.erl:1446-1470`,
  `do_auto_shutdown/2`): when a `significant` child exits normally the
  supervisor may shut itself down. In erly's supported OTP range
  (26-29). Requires a `significant` field on `ChildSpec`, an
  `auto_shutdown` field on `SupervisorHost`, and a self-shutdown signal
  to the consumer's drive loop. *Trigger:* before `ready`; in-domain
  for the supported range.

- **`try_again_restart` deferred retry.** When a group restart's
  `start_children` pass fails, OTP does not propagate the error: it sets
  the child's pid to `{restarting, OldPid}` and `gen_server:cast`s
  `{try_again_restart, ...}` to itself, yielding to the mailbox so other
  API calls are served between retries (`supervisor.erl:1472-1491`,
  `1549-1569`). The host instead returns the error up through `?`,
  leaving a partially-restarted tree for the consumer's poll loop to
  observe. *Architectural decision needed:* the blocking host owns no
  self-mailbox / executor, so "cast to self and retry later" has no
  direct analogue. Options: (a) a host-internal pending-retry queue the
  consumer drains each drive-loop tick (closest to OTP's yield-to-mailbox
  semantics within the driver-supplied model), or (b) surface the partial
  failure as a `SupervisorEvent` and let the consumer re-drive. Decide
  during the buildout; (a) preserves the OTP "supervisor stays
  responsive during retry" property. *Trigger:* before `ready`.

- **`{restarting, Pid}` sentinel in `which_children`.** Depends on
  `try_again_restart`. OTP's child record pid can be
  `{restarting, pid() | undefined}` and `which_children` reports the atom
  `restarting` in the pid slot (`supervisor.erl:1162-1180`). Today
  `WhichChild::pid` is `Option<Pid>`, which cannot express the
  intermediate restarting state -- but that state is only entered when a
  deferred retry is pending, so the type gap and the feature gap close
  together. When `try_again_restart` lands, widen the pid representation
  (e.g. an enum `Running(Pid) | Restarting | Stopped`) to carry it.
  *Trigger:* with `try_again_restart`.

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

### `rest_for_one` restart direction

`RestForOne` terminates and restarts the failed child **plus every child
started after it** in insertion order; children started **before** the
failed child keep running. This matches OTP
(`supervisor.erl:82-85`: "the child processes after the terminated child
process in the start order are terminated. Then the terminated child
process and all child processes after it are restarted.").

The direction is easy to misread from `supervisor.erl:1541-1544` alone:
OTP stores its `Ids` list newest-first (reverse start order, the
termination order -- `save_child` prepends at `supervisor.erl:1821`, and
`children_to_list` reverses on read at `supervisor.erl:1971-1976`), so
`split_child`'s `IdsAfter` resolves to "the failed child and children
after it in start order", not before. `SupervisorHost` stores children
oldest-first and slices `[failed_idx, len)`, which is the same set. The
distinction is load-bearing for dependency-ordered trees, so the
behaviour is asserted directly in
`rest_for_one_restarts_rest` (B fails -> B and the later C restart, the
earlier A keeps running).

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
| `erly-node-blocking` | 7 | Node substrate: pid allocation, mailbox, monitor, exit, reply |
| `erly-symbols` | 1 | `Atom`, `Pid`, `Ref`, `MonitorTarget` |
| `erly-etf` | 2 | `Term` (exit reasons) |
| `thiserror` | -- | error derive |

Dev: `erly-epmd-blocking` (test `NodeConfig` construction),
`erly-otp-harness` (available for future live tests).

---

## Test coverage

`tests/strategies.rs` -- integration tests plus the `IntensityTracker`
unit tests in `src/restart.rs`:

- `one_for_one` start/count, duplicate-id rejection, permanent restarts on
  abnormal/normal exit.
- `transient` restart on abnormal; no restart on normal or shutdown.
- `temporary` never restarts; spec removed after exit.
- `one_for_all` restarts all children on any failure; a temporary sibling
  caught in the restart is removed, not restarted.
- `rest_for_one` restarts failed + subsequent children only (earlier
  children keep running); a temporary child after the failed one is
  removed, not restarted.
- `simple_one_for_one` rejects `start_child`; dynamic child restarts;
  `terminate_child` by id is rejected with `SimpleOneForOneTerminateByPid`;
  `which_children` reports the id as the atom `undefined`.
- Restart intensity exceeded.
- `terminate_child` removes entry; `ChildNotFound` on unknown id.
- `which_children` reports the `modules` 4-tuple element (including
  `Dynamic`); `count_children` worker/supervisor counts.
- Stale `MonitorDown` ref silently ignored.

Differential oracle against OTP `supervisor` is a must-build-before-ready
item alongside the synchronous-shutdown and event-surface work (ADR 0008
applies to a protocol/state-machine crate of this kind); the constructed-
input strategy tests above are necessary but not sufficient on their own.
