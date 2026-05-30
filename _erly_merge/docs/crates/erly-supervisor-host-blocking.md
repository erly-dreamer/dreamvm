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
> **Retrofit (LANDED).** This host now binds to `S: NodeSubstrate`, not a
> concrete `Node` (ADR 0034). The re-target was **not** mechanical: the
> synchronous shutdown blocked on a `Mailbox::recv` inside the host logic, which
> the no-`recv` trait cannot express. It was factored into a resumable
> state machine (generic "send exit + record awaited child + complete on the
> fed-in DOWN") plus a concrete blocking driver (`drive_pending`, the
> `run_drive_loop` analogue). See *Synchronous shutdown* below. The retrofit
> forced **no** new trait or `SubstrateEvent` extension -- the supervisor
> composes `exit` / `monitor` / `demonitor` / `spawn_local` and
> `MonitorDown` / `Exit`, all already on the seam. Cross-substrate proof:
> `tests/cross_substrate.rs` drives a `one_for_all` group restart and a
> `terminate_child` escalation over the spike's `StubSubstrate` (no `Node`, no
> mailbox, no clock).

**Purpose:** Local supervisor tree, generic over the `NodeSubstrate` it runs on
(the blocking `Node`, the tokio node, or a BYO cooperative scheduler). A
`SupervisorHost<S>` tracks a set of child processes, monitors them via the
substrate's `monitor` op, and applies a restart strategy when any child exits.
The blocking convenience driver (synchronous `terminate_child` /
`handle_mailbox_event`) is provided for the concrete `Node`.

---

## Scope

### In scope

- `SupervisorHost::with_substrate(&mut impl NodeSubstrate, RestartStrategy, max_restarts, max_seconds)`
  -- constructs the host, spawning a local pid with a trap-exit mailbox via the
  substrate's `spawn_local`. Generic over `S: NodeSubstrate` (ADR 0034); returns
  `Result<Self, S::Error>` (infallible for `Node`, fallible for foreign
  substrates). No concrete `&mut Node` constructor remains.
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
- `request_terminate_child(&mut impl NodeSubstrate, &Atom)` -- the
  substrate-neutral half: send the child's exit signal and record a pending
  termination, then return. The entry is removed once the child's DOWN is fed
  back through `handle_event`. Rejected by id on `SimpleOneForOne` with
  `SimpleOneForOneTerminateByPid` (OTP `{error, simple_one_for_one}`,
  `supervisor.erl:1098-1101`).
- `terminate_child(&mut Node, &Atom)` (concrete blocking driver) -- the
  synchronous convenience over `request_terminate_child`: requests termination,
  then pumps the supervisor's own mailbox until the child is confirmed dead and
  its entry removed.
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
- `has_pending_retries()` / `drive_retries(&mut impl NodeSubstrate)` -- the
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
- `handle_event(&mut impl NodeSubstrate, SubstrateEvent)` -- the
  substrate-neutral event entry. When idle, dispatches `MonitorDown` / `Exit`
  (and may begin a group-restart termination). When a termination is in flight,
  only the awaited `MonitorDown` advances the state machine; every other event
  is buffered and replayed once the sequence completes (OTP selective receive).
- `has_pending_termination()` / `pending_await() -> Option<PendingAwait>` --
  whether a child-termination sequence is in flight, and a view of the awaited
  child (`pid`, `mon_ref`, `shutdown`, `escalated`) so a foreign driver knows
  which DOWN to feed and when to escalate.
- `escalate_in_flight(&mut impl NodeSubstrate)` -- send the untrappable `kill`
  for an in-flight `Timeout` child whose grace window has elapsed (OTP
  `shutdown/1` escalation, `supervisor.erl:1635-1656`). The driver owns the
  clock; this op is the substrate-neutral escalation action. No-op unless a
  not-yet-escalated `Timeout` child is awaited.
- `handle_mailbox_event(MailboxEvent, &mut Node)` (concrete blocking driver) --
  blocking consumers drive the host from their poll loop; converts the
  `MailboxEvent` to a `SubstrateEvent`, dispatches it, then pumps any triggered
  termination to completion so the call returns settled.
- `SupervisorHostError<E>` (generic over the substrate error `E`, ADR 0034):
  `Substrate(#[source] E)`, `ChildAlreadyRegistered`, `ChildNotFound`,
  `ChildStartFailed`, `MaxRestartIntensityExceeded`,
  `SimpleOneForOneRequiresDynamic`, `SimpleOneForOneTerminateByPid`,
  `InvalidChildSpec` (bad `significant` / `auto_shutdown` combination),
  `TerminationInProgress` (a mutating op -- `start_child` /
  `start_dynamic_child` / `request_terminate_child` / `drive_retries` -- was
  called while a child-termination sequence was still in flight; see the
  precondition note below),
  `AutoShutdownTriggered` (a significant child terminated and the
  `auto_shutdown` condition was met -- consumer tears the tree down).
- `SupervisorEvent` -- observability surface (see below); drained via
  `take_events() -> Vec<SupervisorEvent>`.
- `take_events(&mut self) -> Vec<SupervisorEvent>` -- drain and return all
  events accumulated since the last call (or construction). Call after each
  `handle_mailbox_event` / `drive_retries`. The crate does NOT log;
  consumers observe lifecycle points via this event stream.

### Idle precondition on mutating ops

`start_child`, `start_dynamic_child`, `request_terminate_child`, and
`drive_retries` require the supervisor to be idle (`!has_pending_termination()`)
and return `Err(TerminationInProgress)` otherwise. A termination in flight holds
a `PendingTermination` whose child indices and deferred completion would be
corrupted by a concurrent spawn / restart, and `request_terminate_child` would
silently clobber the in-flight sequence. The blocking driver upholds this
automatically -- `terminate_child` / `handle_mailbox_event` pump each sequence to
completion before returning -- so the guard only bites a foreign driver that
issues a mutating call without first draining the in-flight termination (feeding
the awaited DOWNs into `handle_event`). `handle_event`, `escalate_in_flight`,
`pending_await`, and the read-only accessors are safe to call mid-termination.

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
| `ShutdownError { id, pid, reason }` | `?report_error(shutdown_error, ...)` (`supervisor.erl:1593`) | Child's DOWN reason during synchronous shutdown was not in OTP's clean-exit set, which is shutdown-type *and* restart-type dependent (`is_clean_shutdown`, faithful to `shutdown/1`, `supervisor.erl:1609-1657`): for `brutal_kill`, `killed` is clean and `shutdown`/`{shutdown,_}`/`normal` are clean only when not permanent; for `timeout()`/`infinity`, bare `shutdown` is clean unconditionally, `{shutdown,_}`/`normal` only when not permanent, and `killed` (a force-kill after the grace window) is itself reportable. |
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

- **Synchronous child shutdown (wait for DOWN + escalation).** Implements OTP
  `shutdown/1` (`supervisor.erl:1609-1657`): `brutal_kill` / `timeout()` /
  `infinity` with `Timeout` -> `kill` escalation. Since the ADR-0034 retrofit
  this is a resumable `PendingTermination` state machine over the substrate
  (the generic logic sends the exit + records the awaited child; the awaited
  `MonitorDown` fed through `handle_event` advances it) plus the concrete
  `drive_pending` driver that owns the `Mailbox::recv` wait + deadline clock for
  blocking consumers. The pid is cleared only after the DOWN is consumed (no
  zombie/leak). Group restarts terminate-and-confirm each child before
  restarting. Events for OTHER children arriving during a wait are buffered on
  `pending_redispatch` and replayed once the sequence completes
  (selective-receive ordering; deferred so `children` indices stay stable across
  an in-progress group restart).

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

### Substrate seam: generic logic + concrete blocking driver

The host is generic over `S: NodeSubstrate` (ADR 0034). Every substrate
operation (`spawn_local`, `monitor`, `demonitor`, `exit`, `register`) goes
through the trait. Three runtimes implement it: `erly-node-blocking`,
`erly-node-tokio`, and a BYO cooperative scheduler (DREAM). The split mirrors
`erly-genserver-blocking`'s `dispatch_event` / `apply_outcome` (generic) +
`run_drive_loop` (concrete): here the **generic** surface is `handle_event` /
`request_terminate_child` / `escalate_in_flight` / the restart strategies, and
the **concrete** blocking driver (`impl SupervisorHost<Node>`) is
`drive_pending` plus the synchronous `terminate_child` / `handle_mailbox_event`
wrappers that own the `Mailbox::recv` wait + the shutdown deadline clock.

### `start_fn` type

`ChildSpec::start_fn` is `Arc<dyn Fn(&mut S) -> Result<Pid,
SupervisorHostError<S::Error>> + Send + Sync + 'static>` (aliased as
`StartFn<S>`), so the child spawns on whatever substrate hosts the supervisor.
`Arc` rather than `Box` so the supervisor can clone the arc before calling
it, releasing the borrow on `self.children` first. This is the only safe
way to call a stored `Fn` while also mutating other fields of `self`.

Storing child specs in a `Vec<ChildEntry<S>>` means `ChildSpec<S>` must be
object-safe in its `start_fn`. An `Arc<dyn Fn(&mut S) -> ...>` is; `S` is a
concrete type once chosen, so the closure stays storable in a homogeneous
`Vec`.

### Drive loop integration

`SupervisorHost<Node>` is `!Send` (it holds a `Node`-issued `Mailbox`, which is
`!Send` because the underlying `NodeCore` is `Rc<RefCell<...>>`). The blocking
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

A foreign substrate instead feeds `SubstrateEvent`s into `handle_event` and,
when `pending_await()` reports an in-flight shutdown, feeds the awaited DOWN
from its own scheduler (arming its own timer for the `Timeout` escalation).

### Synchronous shutdown as a resumable state machine

`NodeSubstrate` carries no `recv` (waiting is the driver's job), so the host
cannot block inside its generic logic the way OTP's `supervisor` blocks in a
selective receive (`shutdown/1`, `supervisor.erl:1609-1657`). A termination
that must wait for a child's DOWN is therefore a resumable `PendingTermination`:
the generic logic *sends the exit* (`substrate.exit`) and records the awaited
child + the remaining children to terminate + a deferred completion, then
returns. When the awaited `MonitorDown` is fed back through `handle_event`, the
machine advances -- reporting `ShutdownError` for an unexpected reason, clearing
the dead child, then terminating the next child or running the completion (drop
temporaries + restart survivors, all non-blocking).

The `Timeout` -> `kill` escalation keeps the *policy* (`Shutdown`) in the
generic state and the *clock* in the driver: the driver waits up to the grace
window, then calls `escalate_in_flight` (a generic `substrate.exit(child,
kill)`). For the blocking node this rarely blocks at all -- `Node::exit`
synchronously enqueues a local pid's DOWN, so a `kill`ed child's DOWN is already
in the mailbox when `drive_pending` next `recv`s; the `Timeout` grace window is
the only real block (a `trap_exit` child ignoring `shutdown`).

While a termination is in flight, every event that is NOT the awaited DOWN is
buffered onto `pending_redispatch` rather than dropped (a different child dying
mid-shutdown is a real event -- OTP's `shutdown/1` selectively receives only the
target's DOWN). The buffer is replayed (by the driver, between sequences) AFTER
the sequence completes, not inline, so `children` indices stay stable across an
in-progress group restart. A replayed DOWN may itself begin a new termination;
the driver loops until the queue drains.

One subtlety the buffering creates: a child *later* in a group-restart sequence
can crash on its own (its `MonitorDown` buffered) *before* the sequence reaches
it -- the two-near-simultaneous-failures-under-`one_for_all` case. When
`pump_next` then sets that child as the awaited one, it first checks
`pending_redispatch` for a buffered `MonitorDown` matching the child's monitor
ref (`take_buffered_down`) and consumes it immediately, rather than waiting on
the substrate for a DOWN that will never be re-delivered (the buffered one lives
in `pending_redispatch`, not the mailbox). Without this the blocking driver
would hang. Covered by `buffered_sibling_down_does_not_strand_group_restart`.

### Monitor vs link for child tracking

The supervisor uses the substrate's `monitor` (not `link`) to detect child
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
| `erly-node-substrate` | 6 | The `NodeSubstrate` trait + `SubstrateEvent` / `SpawnOptions` (the seam the host is generic over) |
| `erly-node-blocking` | 7 | Concrete blocking driver only: `Mailbox` / `MailboxEvent` / `Node` for `drive_pending` + the synchronous wrappers |
| `erly-symbols` | 1 | `Atom`, `Pid`, `Ref`, `MonitorTarget` |
| `erly-etf` | 2 | `Term` (exit reasons) |
| `thiserror` | -- | error derive |

Dev: `erly-node-substrate-conformance` (the foreign-substrate cross-substrate test),
`erly-epmd-blocking` (test `NodeConfig` construction), `erly-otp-harness`
(available for future live tests).

---

## Test coverage

> **Known coupling (latent node bug).** The normal-exit tests drive a child's
> *normal completion* via `node.exit(pid, normal)`. That is an OTP-incorrect
> stand-in -- a process exits `normal` by RETURNING (firing `DOWN(normal)` to
> monitors), not by an external `exit/2` -- and it only works because
> `erly-node`'s `Node::exit` currently (buggily) kills on `exit(pid, normal)`.
> erly-node has no real "local process completed with reason R -> `DOWN(R)`"
> primitive yet (`terminate_local` only unregisters names). When the
> `Node::exit` signal-rule bug is fixed (which makes `exit(pid, normal)` a
> no-op per OTP), these tests AND this host's whole normal-exit path must move
> onto a new process-normal-completion primitive. Tracked together in
> `docs/process/backlog.md` (Known bugs -- "`Node::exit` exit-signal kill/normal
> rules + the missing normal-completion primitive").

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

`tests/cross_substrate.rs` -- the ADR-0034 seam proof: the restart logic +
synchronous-shutdown state machine driven over the spike's foreign
`StubSubstrate` (no `Node`, no mailbox, no clock). `group_restart_runs_over_foreign_substrate`
exercises a full `one_for_all` group restart (multi-child sequential termination
+ deferred restart) by feeding each awaited DOWN from `pending_await()`;
`terminate_child_escalation_over_foreign_substrate` exercises
`request_terminate_child` + `escalate_in_flight` + DOWN-driven completion;
`buffered_sibling_down_does_not_strand_group_restart` is the regression test for
the two-near-simultaneous-failures buffered-DOWN case (each real DOWN fed exactly
once, asserting `pump_next` consumes the buffered one rather than stranding the
sequence); `mutating_ops_rejected_mid_termination_over_foreign_substrate`
asserts the idle-precondition guard. This is the validation the trivial
`EchoHost` spike could not give -- the host logic runs byte-identical over `Node`
and a foreign scheduler.

The `is_clean_shutdown` OTP truth table (the `shutdown_error` clean set, by
shutdown-type x restart-type) is pinned by table-driven unit tests
(`clean_shutdown_tests` in `src/host.rs`). It is a hand-port from
`supervisor.erl:1609-1657`; the ADR-0008 differential oracle (a
must-build-before-ready item below) remains the authority that validates it
against real OTP.

Differential oracle against OTP `supervisor` is a must-build-before-ready
item alongside the event-surface work (ADR 0008 applies to a
protocol/state-machine crate of this kind); the constructed-input strategy
tests above are necessary but not sufficient on their own.
