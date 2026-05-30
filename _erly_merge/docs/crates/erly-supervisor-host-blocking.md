# erly-supervisor-host-blocking

**Status:** anticipated (Wave 5 of the concurrency buildout)

**Layer:** 8 (depends on `erly-node-blocking` at layer 7; ADR 0031)

> **Substrate seam (ADR 0034) -- non-negotiable.** This host MUST be
> generic over the `NodeSubstrate` trait (`erly-node-substrate`), never
> bound to a concrete `erly-node-blocking` `Node`. The same host logic then serves
> `erly-node-blocking`, `erly-node-tokio`, and a bring-your-own
> cooperative scheduler (e.g. DREAM). The Node operations this host calls
> (spawn / send / monitor / link / exit / register / `reply_gen_call`
> and the driver-fed `MailboxEvent` stream) are exactly the coarse,
> non-blocking `NodeSubstrate` surface; bind to the trait, not the
> concrete type. Pre-1.0 there is no backcompat cost to doing this right
> now. See ADR 0034.
>
> **Retrofit (already-built crate).** This host already landed bound to a
> concrete Node. It is one of the already-built hosts ADR 0034 names for
> re-targeting onto `NodeSubstrate` as part of the Wave-5-prerequisite
> seam work; the re-target is mechanical (lift the `&Node` calls onto
> `&mut impl NodeSubstrate`) and must land before the `ready` flip.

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
  `shutdown() = brutal_kill | timeout()` (`supervisor.erl:354`). Drives the
  synchronous child termination in `do_terminate_one` (OTP `shutdown/1`,
  `supervisor.erl:1609-1657`): `BrutalKill` sends `exit(child, kill)` and
  waits for the child's DOWN; `Timeout(ms)` sends `exit(child, shutdown)`,
  waits up to `ms`, then escalates to `kill`; `Infinity` sends
  `exit(child, shutdown)` and waits with no deadline. The child's pid is
  cleared and its monitor dropped only after the DOWN is consumed (never
  before confirmed dead).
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
- `which_children` -- snapshot of `(id, status, child_type, modules)`
  matching OTP's `{Id, Pid, Type, Modules}` 4-tuple
  (`supervisor.erl:1169-1180`); `id` is the atom `undefined` for
  `SimpleOneForOne` children (`supervisor.erl:1162-1167`). `status` is a
  `ChildStatus` (`Running(Pid)` / `Restarting` / `NotRunning`), mirroring
  OTP's pid slot (`pid() | undefined | {restarting, _}`); `WhichChild::pid()`
  is the running-pid convenience accessor.
- `set_auto_shutdown(AutoShutdown)` -- the OTP 24+ `auto_shutdown` flag
  (`never | any_significant | all_significant`, default `Never`). Rejects
  the non-`Never` policies on `SimpleOneForOne` (`supervisor.erl:2080-2083`).
- `ChildSpec::significant: bool` -- the OTP 24+ per-child `significant` flag.
  `start_child` / `start_dynamic_child` reject a significant child under
  `AutoShutdown::Never` or with a `Permanent` restart type
  (`supervisor.erl:2207-2210`).
- `has_pending_retries()` / `drive_retries(&mut Node)` -- the
  consumer-driven `try_again_restart` (`supervisor.erl:1519-1569`). A
  `start_fn` failure during a restart marks the child `Restarting` and keeps
  the supervisor alive rather than collapsing; the consumer calls
  `drive_retries` on its next loop tick. Each `drive_retries` records one
  restart against the intensity tracker.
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
  `SimpleOneForOneRequiresDynamic`, `SimpleOneForOneTerminateByPid`,
  `InvalidChildSpec` (bad `significant` / `auto_shutdown` combination),
  `AutoShutdownTriggered` (a significant child terminated and the
  `auto_shutdown` condition was met -- consumer tears the tree down).
- `SupervisorEvent` -- observability surface (see below); drained via
  `take_events() -> Vec<SupervisorEvent>`.
- `take_events(&mut self) -> Vec<SupervisorEvent>` -- drain and return all
  events accumulated since the last call (or construction). Call after each
  `handle_mailbox_event` / `drive_retries`. The crate does NOT log;
  consumers observe lifecycle points via this event stream.

### `SupervisorEvent` variants

Mirrors OTP `supervisor.erl`'s `report_progress` / `?report_error` call
sites. All variants carry `Atom` ids and `Pid` / `Term` payloads from
canonical `erly-symbols` / `erly-etf` types.

| Variant | OTP call site | Meaning |
|---------|---------------|---------|
| `ChildStarted { id, pid }` | `report_progress` (`supervisor.erl:1024,1028`) | Child started or restarted successfully from initial `start_child` / `start_dynamic_child`. |
| `ChildTerminated { id, pid, reason }` | `?report_error(child_terminated, ...)` (`supervisor.erl:1427,1439,1442`) | Child exited and a restart will be attempted (permanent/transient abnormal). NOT emitted for normal/shutdown exits of transient or temporary children. |
| `ChildRestarted { id, pid }` | `report_progress` on the restart path (`supervisor.erl:1531-1534`) | Child was successfully restarted after a prior `ChildTerminated` or deferred retry. |
| `ChildStartError { id }` | `?report_error(start_error, ...)` (`supervisor.erl:1013,1524,1538`) | `start_fn` returned an error during a (re-)start attempt. Followed immediately by `RestartRetryScheduled` when the child enters the deferred-retry state. |
| `RestartRetryScheduled { id }` | `{try_again_restart, Id}` cast (`supervisor.erl:1539`) | Child entered the `Restarting` state pending a deferred retry. Consumer should call `drive_retries` on subsequent loop ticks. |
| `ShutdownError { id, pid, reason }` | `?report_error(shutdown_error, ...)` (`supervisor.erl:1593`) | Child's DOWN reason during synchronous shutdown was not in the clean-exit set (`killed`, `shutdown`, `{shutdown,_}`, `normal`). |
| `AutoShutdownTriggered { trigger_id }` | `do_auto_shutdown` result (`supervisor.erl:1446-1470`) | `auto_shutdown` condition met; pushed immediately before `Err(AutoShutdownTriggered)`. |
| `MaxRestartIntensityReached` | `?report_error(shutdown, reached_max_restart_intensity, ...)` (`supervisor.erl:1488`) | Intensity limit exceeded; pushed immediately before `Err(MaxRestartIntensityExceeded)`. |

Ordering: events within a single `handle_mailbox_event` or `drive_retries`
call are in causal order. A crash+successful-restart produces
`ChildTerminated` then `ChildRestarted` in the same drain. Terminal events
(`AutoShutdownTriggered`, `MaxRestartIntensityReached`) are pushed before
the corresponding `Err` is returned so the consumer sees them even if they
only match on `Ok(())`.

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
(ADR 0005).

- **Observable error/event surface.** Foundation and host crates do not
  log (stewardship: resilience -- foundations return data). OTP emits
  `?report_error(child_terminated | shutdown_error | start_error, ...)`
  and `?report_error(shutdown, reached_max_restart_intensity, ...)` at
  `supervisor.erl:1426-1444`, `1519-1539`, `1588-1597`, `1487-1490`. The
  host returns `Result<(), SupervisorHostError>` from `handle_*` and
  otherwise swallows child crashes, shutdown errors, and start failures
  silently. *Engineering shape:* a designed `SupervisorEvent` value
  surface (child terminated with reason, shutdown error, start error,
  max-intensity reached, retry-pending) returned to / pollable by the
  consumer -- an event stream, NOT a logger. The consumer decides whether
  to log. *Trigger:* before `ready`; a tool builder cannot monitor a
  crash-looping child without it. **Landed: `SupervisorEvent` +
  `take_events()`. See the `SupervisorEvent` variants table above.**

#### Landed (no longer gating)

- **Synchronous child shutdown (wait for DOWN + escalation).**
  `do_terminate_one` implements OTP `shutdown/1`
  (`supervisor.erl:1609-1657`): monitor-and-wait with `brutal_kill` /
  `timeout()` / `infinity` escalation, driving the supervisor's own
  mailbox for the child's `MonitorDown`. The pid is cleared only after
  the DOWN is consumed (no zombie/leak). Group restarts terminate-and-
  confirm each child before restarting; the premature `monitor_map.clear`
  is gone. Events for OTHER children arriving during a wait are buffered
  on `pending_redispatch` and replayed once the top-level event finishes
  (selective-receive ordering; deferred so `children` indices stay stable
  across an in-progress group restart).

- **`try_again_restart` deferred retry.** A `start_fn` failure during a
  restart marks the child `Restarting` (no collapse) and the consumer
  drives the retry via `has_pending_retries()` / `drive_retries`
  (scope-doc option (a): consumer-drained pending-retry, closest to OTP's
  yield-to-mailbox). `which_children` reports the `{restarting, _}` state
  via `ChildStatus::Restarting` (the `WhichChild` pid field was widened to
  a `ChildStatus` enum).

- **`auto_shutdown` supervisor flag.** `set_auto_shutdown(AutoShutdown)`
  plus `ChildSpec::significant`, with OTP's `do_auto_shutdown/2`
  (`supervisor.erl:1446-1470`) semantics and the `validSignificant` /
  `validAutoShutdownForStrategy` validation (`supervisor.erl:2080-2083`,
  `2207-2210`). Surfaced as `SupervisorHostError::AutoShutdownTriggered`.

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
    if sup.has_pending_retries() {
        sup.drive_retries(&mut node)?;
    }
}
```

### Synchronous shutdown and selective-receive buffering

`do_terminate_one` is synchronous: after sending the exit signal it drains
the supervisor's own mailbox (`Mailbox::recv`) until the target child's
`MonitorDown` (matched by the child's monitor ref) arrives, or the
`Timeout` deadline elapses and it escalates to `kill`. Because the blocking
`Node` enqueues a local pid's DOWN before `Node::exit` returns, the wait for
a `kill`ed child completes immediately; the `Timeout` grace window is the
only place it actually blocks (when a `trap_exit` child ignores `shutdown`).

While waiting for the target's DOWN, other children's DOWNs / `Exit`s /
stray messages are buffered onto `pending_redispatch` rather than dropped
(a different child dying mid-shutdown is a real event -- OTP's `shutdown/1`
selectively receives only the target's DOWN and leaves the rest in the
mailbox). They are replayed through `handle_mailbox_event` AFTER the
top-level event finishes, not inline, so `children` indices stay stable
across an in-progress group-restart loop. A replayed DOWN may itself drive a
restart; the replay loops until the queue drains.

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
unit tests in `src/restart.rs`. `tests/events.rs` -- `SupervisorEvent`
observability surface:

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
- Synchronous shutdown: `terminate_child` waits for and consumes the
  child's DOWN (no leftover in the supervisor mailbox); a `trap_exit` child
  is killed after the `Timeout` grace period (kill escalation, confirmed by
  an independent observer monitor); `brutal_kill` kills a trapping child;
  `one_for_all` group restart waits for each death before restarting.
- `try_again_restart`: a transient start failure marks the child
  `Restarting` (no collapse) and recovers on `drive_retries`; repeated
  retry failures trip the intensity limit.
- `auto_shutdown`: `significant` validation rejections (under `Never`, under
  `Permanent`, and `any/all_significant` on `simple_one_for_one`);
  `AnySignificant` triggers on the first significant down; `AllSignificant`
  triggers only on the last; `Never` never triggers.

Events tests (`tests/events.rs`):

- `start_child` and `start_dynamic_child` produce `ChildStarted`.
- `take_events` drains and resets the accumulator.
- A permanent child crash produces `ChildTerminated` then `ChildRestarted`.
- Transient normal exit produces no `ChildTerminated`.
- A start_fn failure during restart produces `ChildStartError` then
  `RestartRetryScheduled`.
- A successful `drive_retries` produces `ChildRestarted`.
- An unexpected child exit reason during synchronous shutdown produces
  `ShutdownError`.
- `auto_shutdown = AnySignificant` with a significant child exit produces
  `AutoShutdownTriggered` before returning `Err(AutoShutdownTriggered)`.
- Intensity exceeded produces `MaxRestartIntensityReached` before the
  `Err(MaxRestartIntensityExceeded)` (both from `handle_mailbox_event` and
  `drive_retries`).

These run against a real `erly-node-blocking` `Node` with real child pids
(the `start_fn` subscribes a child mailbox so `Node::exit` fires genuine
DOWN signals).

Differential oracle against OTP `supervisor` is a must-build-before-ready
item alongside the event-surface work (ADR 0008 applies to a
protocol/state-machine crate of this kind); the constructed-input strategy
tests above are necessary but not sufficient on their own.
