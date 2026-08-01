# erly-supervisor-host-blocking

Status: ready
Release: v0.1
Layer: 8

## What this crate is

Thin blocking-runtime bridge over `erly-supervisor-host-core`. See
`docs/crates/erly-supervisor-host-core.md` for the full OTP state-machine
behaviour, design notes, and event surface.

**Layer:** 8 (host tier; ADR 0031). Same-layer DAG (ADR 0009): depends on
`erly-supervisor-host-core` (8) and `erly-node-blocking` (7).

**Dependencies:** `erly-supervisor-host-core` (the host machinery),
`erly-node-blocking` (concrete `Node`, `Mailbox`, `MailboxEvent`, `NodeError`),
`erly-node-substrate` (`NodeSubstrate` trait, `SubstrateEvent`),
`erly-symbols` (`Atom`, `Pid`, `Ref`). `Term` reaches the public
surface re-exported through `erly-supervisor-host-core`; this crate
takes no direct `erly-etf` runtime dependency.

`erly-supervisor-host-blocking` is a thin convenience layer. It wraps
`erly_supervisor_host_core::SupervisorHost<S::Mailbox>` and adds:

- A user-facing **`ChildSpec<S>`** that bundles the metadata-only core spec
  with a sync `StartFn<S>` closure
  (`Arc<dyn Fn(&mut S) -> Result<StartOutcome, StartError> + Send + Sync + 'static>`).
- A **`SupervisorHost<S>`** wrapper that stores each child's `start_fn` in a
  `HashMap` keyed by spec id (plus a `dynamic_spec` slot holding the shared
  `(metadata, start_fn)` pair for `SimpleOneForOne`, set once at
  construction via `with_substrate_dynamic`). After every core operation
  that may queue starts, the wrapper drains `next_pending_start`, invokes
  the right closure, and feeds the result back via `apply_start_outcome`,
  then reconciles the starters map against `core.which_children()` so
  entries left by removed children (Temporary exits, group-restart temp
  drops, terminate_child completion) do not leak.
- For the concrete `S = Node`: **synchronous shutdown ergonomics** --
  `terminate_child`, `handle_mailbox_event`, and a private `drive_pending`
  pump that owns the `Mailbox::recv` wait and the shutdown deadline clock so
  blocking callers see `terminate_child` return only once the child is dead.

BYO-substrate callers link `erly-supervisor-host-core` directly
instead.

## Runtime stance

Blocking bridge. Pairs with `erly-node-blocking` or any blocking
`NodeSubstrate`. User start handlers are sync `Fn` (multi-threaded access
via `Arc` requires the closure to be re-callable without `&mut self`).

## Scope

### In scope

#### `ChildSpec<S: NodeSubstrate>` -- the user-facing spec

- `id: Atom`
- `start_fn: StartFn<S>` -- `Arc<dyn Fn(&mut S) -> Result<StartOutcome, StartError> + Send + Sync + 'static>`.
  `Arc` rather than `Box` so the supervisor can clone the arc before invoking
  it (releasing the borrow on the starters map first). The closure is passed
  `&mut S` so it can spawn on whatever substrate hosts the supervisor. The
  pid it returns in `StartOutcome::Started` must be one the substrate
  recognises as a process -- allocate *and* `subscribe` it, or give it a
  link or monitor. The supervisor monitors the pid on registration, and a
  node with no trace of it answers with an immediate `noproc` DOWN, which
  reads as a child that died at once and restarts to `max_restarts`. See
  `erly-supervisor-host-core`'s `StartOutcome` section.
- `restart_type: RestartType` -- re-exported from `erly-supervisor-host-core`.
- `shutdown: Shutdown` -- re-exported; drives the bridge's deadline clock.
- `child_type: ChildType` -- re-exported.
- `modules: Modules` -- re-exported. `Dynamic` is the OTP-faithful default
  for any closure child whose module set is not known at spec construction
  time (same reasoning as OTP's `gen_event` / `supervisor_bridge` use of
  `dynamic`).
- `significant: bool` -- the OTP 24+ per-child `significant` flag.

#### `SupervisorHost<S: NodeSubstrate>` -- the blocking wrapper

- `with_substrate(&mut S, RestartStrategy, max_restarts, max_seconds) -> Result<Self, _>` --
  creates the core host and initialises the starter map. Rejects
  `SimpleOneForOne` with `SimpleOneForOneRequiresDynamic` (that strategy
  requires the shared-spec constructor below; storing per-call specs would
  let dynamic child A's restart silently use child B's closure).
- `with_substrate_dynamic(&mut S, max_restarts, max_seconds, shared_spec) -> Result<Self, _>` --
  the `SimpleOneForOne` constructor. The shared spec is set once at
  construction, mirroring OTP `supervisor.erl:1072-1078` and
  `get_dynamic_child/1` at 1921-1924, where each dynamic child uses the
  single shared `#child{}` record; per-instance differentiation is encoded
  via the closure's captured state
  (`Arc<AtomicU64>` counter, etc.).
- All read-only passthrough delegates: `self_pid()`, `mailbox()`,
  `take_events()`, `which_children()`, `count_children()`,
  `has_pending_termination()`, `pending_await()`, `has_pending_retries()`,
  `next_buffered()`.
- `set_auto_shutdown(AutoShutdown) -> Result<(), _>` -- OTP 24+
  `auto_shutdown` flag. Rejects `AnySignificant` / `AllSignificant` on
  `SimpleOneForOne` (`supervisor.erl:2080-2083`).
- `start_child(&mut S, ChildSpec<S>) -> Result<Option<Pid>, SubErr<S>>` --
  validates, invokes the start closure, registers the pid with the core,
  drains pending starts. Returns `Ok(Some(pid))` on a normal start and
  `Ok(None)` when the starter returns `StartOutcome::Ignored` (the child
  returned `{ok, undefined}`; the spec is retained for non-temporary
  children). Rejected for `SimpleOneForOne`.
- `start_dynamic_child(&mut S) -> Result<Option<Pid>, _>` -- spawns a fresh
  dynamic child instance under a `SimpleOneForOne` supervisor using the shared
  spec stashed at `with_substrate_dynamic` time. Takes NO spec arg: OTP
  semantics give every dynamic child the same `#child{}` record, and
  per-instance state is encoded via the closure's captures. Returns
  `Ok(Some(pid))` on a normal start and `Ok(None)` when the closure returns
  `StartOutcome::Ignored` (the child returned `{ok, undefined}`); the spec is
  retained in both cases. Rejected with `SimpleOneForOneRequiresDynamic` on
  supervisors not constructed via `with_substrate_dynamic`.
- `request_terminate_child(&mut S, &Atom) -> Result<(), _>` -- the
  substrate-neutral half: sends the exit signal and records the
  `PendingTermination`, then returns. Not blocking; use `terminate_child` on
  `Node` for the synchronous variant.
- `handle_event(&mut S, SubstrateEvent) -> Result<(), _>` -- substrate-neutral
  event dispatch; drains pending starts after.
- `drive_retries(&mut S) -> Result<(), _>` -- retries every `restarting`
  child; drains pending starts after.
- `escalate_in_flight(&mut S) -> Result<(), _>` -- passthrough to core.

#### Concrete blocking driver (`impl SupervisorHost<Node>`)

- `terminate_child(&mut Node, &Atom) -> Result<(), _>` -- calls
  `request_terminate_child`, then pumps the supervisor's own mailbox until
  the child is confirmed dead and its entry removed.
- `handle_mailbox_event(MailboxEvent, &mut Node) -> Result<(), _>` -- converts
  the `MailboxEvent` to a `SubstrateEvent` via the existing
  `From<MailboxEvent>` impl in `erly-node-blocking`, dispatches, then calls
  `drive_pending`.

#### Free-function driver helper

- `handle_node_event(&mut SupervisorHost<Node>, &mut Node, NodeEvent) -> Result<(), _>`
  -- maps `NodeEvent::PeerConnected` to `SubstrateEvent::NodeUp` and
  `NodeEvent::PeerDisconnected` to `SubstrateEvent::NodeDown` (with the typed
  `NodeDownCause` lowered to its OTP `nodedown_reason` atom term), then calls
  `host.handle_event`. All other `NodeEvent` variants are silently ignored
  (`Ok(())`). Drive from the poll loop alongside the mailbox drain (see
  drive-loop sketch below). The supervisor core ignores `NodeUp` / `NodeDown`
  for its own state machine, but the routing is provided so the same drive-loop
  pattern applies uniformly across all blocking host crates.
- `drive_pending(&mut Node) -> Result<(), _>` (private) -- the blocking pump:
  - While `pending_await()` returns `Some(info)`:
    - Arms a deadline when `info.shutdown == Timeout(ms) && !info.escalated`
      and calls `self.mailbox().recv(remaining)`.
    - Otherwise -- `BrutalKill`, `Infinity`, or an already-escalated child,
      none of which carry a deadline -- calls
      `self.mailbox().recv_blocking()`: the awaited DOWN or the supervisor's
      own death is the only thing that can advance the sequence, so the pump
      parks rather than ticking. Matches OTP, whose `shutdown/1` waits on a
      bare `receive {'DOWN', ...}` with no `after` for `brutal_kill`
      (`supervisor.erl:1609-1626`) and for the post-escalation wait after
      `exit(Pid, kill)` (`supervisor.erl:1642-1655`).
    - On `Ok(Some(event))`: dispatches via `handle_event`.
    - On `Ok(None)` (the bounded wait elapsed): loops to re-check the deadline.
    - On `Err(MailboxError::Killed { reason })`: drains the in-flight
      termination cleanly (synthesises the awaited DOWN as `killed`, then
      replays buffered events) and surfaces
      `SupervisorHostError::SupervisorTerminated { reason }` so the caller
      stops. The surviving child pids stay in `which_children` for the
      caller to terminate before dropping the host. Matches the tokio
      bridge's `RecvOutcome::Closed` handling.
    - Once the deadline elapses for a `Timeout` child: calls
      `escalate_in_flight`.
  - Once `pending_await()` is `None`: drains buffered events via
    `next_buffered()` + `handle_event`.

#### Re-exports from `erly-supervisor-host-core`

`AutoShutdown`, `ChildCounts`, `ChildStatus`, `ChildType`, `Modules`,
`PendingAwait`, `RestartStrategy`, `RestartType`, `Shutdown`, `StartError`,
`StartOutcome`, `SupervisorEvent`, `SupervisorHostError`, `WhichChild`.

#### Re-exports of the substrate vocabulary

Everything else this crate's public surface hands back or demands is
nameable from the crate root too, so a consumer needs no direct dependency
on the defining crate:

- `Node`, `NodeError`, `NodeEvent`, `MailboxEvent` (from
  `erly-node-blocking`) -- the concrete substrate the shutdown-ergonomics
  methods are specialised to, plus what the caller's poll loop feeds into
  `handle_node_event` / `handle_mailbox_event` and gets back out.
- `NodeSubstrate`, `SubstrateEvent` (from `erly-node-substrate`) -- the
  bound on `ChildSpec<S>` / `SupervisorHost<S>`, which nobody can write down
  without spelling, and the event type `handle_event` takes.
- `GenCallEnvelope`, `LinkTarget`, `SendTarget`, `SpawnOptions`,
  `SpawnResponse`, `TimerError` (from `erly-node-substrate`) -- the
  vocabulary `NodeSubstrate`'s own methods speak in. The trait is
  re-exported here as an *authoring* surface -- a bring-your-own-runtime
  caller writes `impl NodeSubstrate for MyNode` against this root -- so an
  implementor has to be able to spell every one of them.
- `Term` (from `erly-supervisor-host-core`, which re-exports `erly-etf`'s)
  -- the payload half of that same vocabulary, routed through the `-core`
  sibling because `erly-etf` is a dev-dependency here, not a runtime one.
- `Atom`, `MonitorTarget`, `Pid`, `Ref` (from `erly-symbols`) --
  `ChildSpec::id` and the pid
  `start_dynamic_child` returns.

### Idle precondition on mutating ops

`start_child`, `start_dynamic_child`, `request_terminate_child`, and
`drive_retries` require the supervisor to be idle
(`!has_pending_termination()`). The blocking driver (`terminate_child` /
`handle_mailbox_event`) upholds this automatically by pumping each sequence
to completion before returning. A foreign driver (BYO substrate) must drive
the in-flight termination to completion (feed the awaited DOWNs into
`handle_event` and drain `next_pending_start`) before issuing the next
mutating call.

### Drive-loop sketch

```ignore
use std::sync::Arc;
use std::time::Duration;
use erly_supervisor_host_blocking::{
    SupervisorHost, RestartStrategy, ChildSpec, ChildType, Shutdown, Modules, RestartType,
    handle_node_event,
};

let mut node = Node::start(config)?;
let mut sup = SupervisorHost::with_substrate(
    &mut node, RestartStrategy::OneForOne, 5, 5,
)?;

sup.start_child(&mut node, ChildSpec {
    id: atom("my_worker"),
    start_fn: Arc::new(|node| {
        let (pid, _mb) = node.spawn_local_named(atom("my_worker"), opts)?;
        Ok(StartOutcome::Started(pid))
    }),
    restart_type: RestartType::Permanent,
    shutdown: Shutdown::Timeout(5_000),
    child_type: ChildType::Worker,
    modules: Modules::Dynamic,
    significant: false,
})?;

loop {
    // Peer connect/disconnect comes from poll()'s NodeEvent stream.
    for ev in node.poll(Duration::from_millis(10)) {
        handle_node_event(&mut sup, &mut node, ev)?;
    }
    while let Ok(Some(ev)) = sup.mailbox().try_recv() {
        sup.handle_mailbox_event(ev, &mut node)?;
    }
    if sup.has_pending_retries() {
        sup.drive_retries(&mut node)?;
    }
}
```

### Out of scope

Everything in `erly-supervisor-host-core`'s Out of scope section applies
here. State-machine logic, restart strategies, and OTP-fidelity all live in
`-core`; this crate contributes only the blocking-runtime closure wiring and
the `Node`-specific synchronous shutdown pump. The core's Known gaps
(`restart_child`, `delete_child`) also apply here: the bridge cannot expose
operations the core does not yet support.

#### Out of domain

- **No task ownership.** The supervisor does not own or spawn threads;
  callers drive it from their poll loop.
- **No distributed supervisor** (local-node only).

---

## Dependencies

| Crate | Layer | Role |
|-------|-------|------|
| `erly-supervisor-host-core` | 8 | The substrate-generic host state machine |
| `erly-node-substrate` | 6 | `NodeSubstrate` trait, `SubstrateEvent`, `SpawnOptions` |
| `erly-node-blocking` | 7 | Concrete blocking driver: `Mailbox`, `MailboxEvent`, `MailboxError`, `Node`, `NodeError` |
| `erly-symbols` | 1 | `Atom`, `Pid`, `Ref` |

`Term` appears on the public surface re-exported via
`erly-supervisor-host-core` -- it is part of the vocabulary the
re-exported `NodeSubstrate`'s own methods speak in; this crate has no
direct runtime `erly-etf` dependency.

Dev: `erly-etf` (`Term` construction in `events.rs` / `strategies.rs`
tests), `erly-epmd-blocking` (test `NodeConfig` construction).

---

## Performance budget

Inherits `erly-supervisor-host-core`'s budget; bridge dispatch is a
mailbox wait plus the sync core; benchmarks deferred per ADR 0015.

A supervisor with a termination in flight and no deadline to enforce
draws no CPU: `drive_pending` parks on `Mailbox::recv_blocking` rather
than re-arming a slice. That is `performance-bar.md`'s "idle CPU draw at
the pool tier" constraint -- ~zero idle draw on Pi-class hardware, with
periodic wakeups implemented as on-demand triggers rather than constant
ticks -- applied to a host that is otherwise idle. The bounded `recv`
survives only where the deadline is doing real work: the `Timeout(ms)`
grace window before kill escalation.

---

## Definition of done

Thin blocking bridge with full parity to `erly-supervisor-host-core`'s
state machine:

- `ChildSpec<S>` with sync `StartFn<S>`.
- `SupervisorHost<S>` wrapper: named + dynamic constructors, start/terminate
  passthrough, starters-map reconciliation after each pending-start drain.
- `impl SupervisorHost<Node>`: `terminate_child` + `handle_mailbox_event` +
  private `drive_pending` blocking pump with kill-escalation deadline.
- `handle_node_event` free function for uniform drive-loop pattern.
- Re-exports: `Node`, `NodeError`, `NodeEvent`, `MailboxEvent` (from
  `erly-node-blocking`); `GenCallEnvelope`, `LinkTarget`, `NodeSubstrate`,
  `SendTarget`, `SpawnOptions`, `SpawnResponse`, `SubstrateEvent`,
  `TimerError` (from `erly-node-substrate`); `Term` (from
  `erly-supervisor-host-core`); `Atom`, `MonitorTarget`, `Pid`, `Ref` (from
  `erly-symbols`).
- Full bridge integration tests covering all four strategies, intensity,
  deferred retry, `auto_shutdown`, synchronous shutdown (kill escalation),
  `SupervisorEvent` surface, and `MailboxEvent::Killed` intercept.

---

## Test coverage

`tests/strategies.rs` -- integration tests against a real `erly-node-blocking`
`Node` with real child pids. Every `start_fn` subscribes a child mailbox so
`Node::exit` and `node.terminate_local` fire genuine DOWN signals to the
supervisor -- and so the child is a process the node has a trace of at all:
`register_started_child` monitors the pid it is handed, and `Node::monitor`
answers a monitor on an untraced local pid with an immediate `noproc` DOWN,
so a bare `local_pid()` child models one that died the instant it was
registered.

- `one_for_one` start/count, duplicate-id rejection, permanent restarts on
  abnormal/normal exit.
- `transient` restart on abnormal; no restart on normal or shutdown.
- `temporary` never restarts; spec removed after exit.
- `one_for_all` restarts all children on any failure; a temporary sibling
  caught in the restart is removed, not restarted.
- `rest_for_one` restarts failed + subsequent children only (earlier children
  keep running); a temporary child after the failed one is removed.
- `simple_one_for_one` rejects `start_child`; dynamic child restarts;
  `terminate_child` by id is rejected with `SimpleOneForOneTerminateByPid`;
  `which_children` reports the id as `undefined`.
- Restart intensity exceeded.
- `terminate_child` removes entry; `ChildNotFound` on unknown id.
- `which_children` reports the `modules` 4-tuple element (including
  `Dynamic`); `count_children` worker/supervisor counts.
- Stale `MonitorDown` ref silently ignored.
- Synchronous shutdown: `terminate_child` waits for and consumes the child's
  DOWN; a `trap_exit` child is killed after the `Timeout` grace period (kill
  escalation, confirmed by an independent observer monitor); `brutal_kill`
  kills a trapping child; `one_for_all` group restart waits for each death
  before restarting.
- `try_again_restart`: a transient start failure marks the child `Restarting`;
  recovers on `drive_retries`; repeated failures trip the intensity limit.
- `auto_shutdown`: `significant` validation rejections; `AnySignificant`
  triggers on the first significant down; `AllSignificant` triggers only on
  the last; `Never` never triggers.

`tests/events.rs` -- `SupervisorEvent` observability surface:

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
- `handle_node_event_peer_connected_returns_ok`: `PeerConnected` routes to
  `SubstrateEvent::NodeUp` without error.
- `handle_node_event_peer_disconnected_returns_ok`: `PeerDisconnected` routes
  to `SubstrateEvent::NodeDown` without error.
- `handle_node_event_other_variants_are_silently_ignored`: non-peer
  `NodeEvent` variants return `Ok(())` with no supervisor events emitted.
- `drive_pending_mailbox_killed_surfaces_supervisor_terminated`:
  `MailboxError::Killed` during `drive_pending` surfaces
  `SupervisorHostError::SupervisorTerminated` with the kill reason; the
  surviving child remains in `which_children`.
- `start_dynamic_child_ignored_returns_none`: when the start closure returns
  `StartOutcome::Ignored`, `start_dynamic_child` returns `Ok(None)` and no
  child entry is recorded.

Substrate-generic state-machine coverage lives in
`erly-supervisor-host-core/tests/cross_substrate.rs` (foreign `StubSubstrate`,
no `Node`). The bridge tests above layer on top, exercising the closure-
invocation wiring and the `Node`-specific synchronous shutdown pump.

---

## Open questions

None.
