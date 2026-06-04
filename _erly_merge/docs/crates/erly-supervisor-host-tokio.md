# erly-supervisor-host-tokio

Status: ready
Release: v0.1
Layer: 8

## What this crate is

Thin tokio-runtime bridge over `erly-supervisor-host-core`. See
`docs/crates/erly-supervisor-host-core.md` for the full OTP state-machine
behaviour, design notes, and event surface.

**Layer:** 8 (host tier; ADR 0031). Same-layer DAG (ADR 0009): depends on
`erly-supervisor-host-core` (8) and `erly-node-tokio` (7).

**Dependencies:** `erly-supervisor-host-core` (the host machinery),
`erly-node-tokio` (concrete `Node`, `AsyncMailbox`, `MailboxEvent`,
`MailboxOptions`, `MailboxOverflowPolicy`, `NodeError`),
`erly-node-substrate` (`NodeSubstrate` seam, `SubstrateEvent`),
`erly-symbols` (`Atom`, `Pid`, `Ref`), `erly-etf` (`Term`),
`tokio` (features: `sync`, `rt`, `macros`, `time`).

`erly-supervisor-host-tokio` is a thin convenience layer. It wraps
`erly_supervisor_host_core::SupervisorHost<AsyncMailbox>` and adds:

- A user-facing **`ChildSpec`** that bundles the metadata-only core spec with
  an async `StartFn` closure
  (`Arc<dyn for<'a> Fn(&'a Node) -> BoxFuture<'a, Result<Pid, _>>>`).
- A **`SupervisorHost`** wrapper that stores each child's `start_fn` in a
  `HashMap` keyed by spec id (plus a `dynamic_spec` slot holding the shared
  `(metadata, start_fn)` pair for `SimpleOneForOne`, set once at
  construction via `with_node_dynamic`). After every core operation that may
  queue starts, the wrapper drains `next_pending_start`, awaits the right
  closure, and feeds the result back via `apply_start_result`, then
  reconciles the starters map against `core.which_children()` so entries
  left by removed children (Temporary exits, group-restart temp drops,
  terminate_child completion) do not leak.
- **Async drive helpers** -- `handle_mailbox_event`, `terminate_child`, and
  `drive_pending` -- that own the `AsyncMailbox::recv` await and the shutdown
  deadline clock so tokio consumers see `terminate_child` return only once the
  child is dead.
- The **`MailboxEvent::Killed` intercept** (see below and by-design.md).

BYO-substrate consumers (DREAM) link `erly-supervisor-host-core` directly.

## Runtime stance

Tokio-runtime bridge. Per-call `Node::substrate().await` acquires the
substrate guard for dispatch. User start handlers are async functions
returning `Future`.

## Killed-vs-Exit intercept (by-design.md, ADR 0034)

`handle_mailbox_event` intercepts `MailboxEvent::Killed` **before** the
`From<MailboxEvent>` conversion. The `From` impl maps `Killed -> Exit`, which
would tell the supervisor "a linked process died" when in fact the
supervisor's own mailbox is gone. On `Killed` the method drains any
in-flight termination cleanly (synthesises the awaited DOWN as `killed`,
then replays buffered events) and returns
`Err(SupervisorHostError::SupervisorTerminated { reason })` carrying the
exit reason. The user's `?` propagates the death so their event loop
breaks; surviving child pids remain in `which_children` for the consumer
to terminate before dropping the host.

The same intercept fires inside `drive_pending` when the mailbox closes
mid-wait: a closed-channel return from `AsyncMailbox::recv` synthesises a
`killed` reason (via `killed_term()`) and surfaces the same
`SupervisorTerminated` error. The blocking bridge mirrors this path on
`MailboxError::Killed`.

## Scope

### In scope

#### `ChildSpec` -- the user-facing async spec

- `id: Atom`
- `start_fn: StartFn` -- `Arc<dyn for<'a> Fn(&'a Node) -> BoxFuture<'a, Result<Pid, _>> + Send + Sync + 'static>`.
  The closure receives `&Node` (immutable; `Node` is `Arc`-backed in the tokio
  runtime) and must allocate and subscribe a local pid.
- `restart_type: RestartType`, `shutdown: Shutdown`, `child_type: ChildType`,
  `modules: Modules`, `significant: bool` -- re-exported from
  `erly-supervisor-host-core`. Same semantics as the blocking sibling.

#### `SupervisorHost` -- the tokio wrapper

- `with_node(&Node, RestartStrategy, max_restarts, max_seconds) -> impl Future<Output = Result<Self, _>>`
  -- async constructor; acquires a `NodeSubstrateGuard` via
  `node.substrate().await`, calls `SupervisorHost::with_substrate`, returns.
  Rejects `SimpleOneForOne` with `SimpleOneForOneRequiresDynamic` (that
  strategy requires the shared-spec constructor below).
- `with_node_dynamic(&Node, max_restarts, max_seconds, shared_spec)
  -> impl Future<Output = Result<Self, _>>` -- the `SimpleOneForOne`
  constructor. The shared spec is set once at construction, mirroring OTP
  `supervisor.erl:2249-2272`'s single `#child{}` record; per-instance
  differentiation is encoded via the closure's captured state.
- All read-only passthrough delegates: `self_pid()`, `mailbox()`,
  `take_events()`, `which_children()`, `count_children()`,
  `has_pending_termination()`, `pending_await()`, `has_pending_retries()`.
- `set_auto_shutdown(AutoShutdown) -> Result<(), _>` -- OTP 24+
  `auto_shutdown` flag.
- `start_child(&Node, ChildSpec) -> impl Future<Output = Result<Pid, _>>`
  -- validates, awaits the start closure, registers the pid with the core,
  drains pending starts.
- `start_dynamic_child(&Node) -> impl Future<Output = Result<Pid, _>>`
  -- spawns a fresh dynamic child instance under a `SimpleOneForOne`
  supervisor using the shared spec stashed at `with_node_dynamic` time.
  Takes NO spec arg.
- `request_terminate_child(&Node, &Atom) -> impl Future<Output = Result<(), _>>`
  -- sends the exit signal and records the `PendingTermination`, then returns.
  Not blocking; use `terminate_child` for the await-to-dead variant.
- `handle_event(&Node, SubstrateEvent) -> impl Future<Output = Result<(), _>>`
  -- substrate-neutral event dispatch (lower-level than `handle_mailbox_event`;
  for consumers constructing events from a custom source). Drains pending
  starts after.
- `handle_mailbox_event(MailboxEvent, &Node) -> impl Future<Output = Result<(), _>>`
  -- **Killed intercept** (see above), then converts to `SubstrateEvent` via
  `From<MailboxEvent>`, dispatches, drains pending starts. Does NOT call
  `drive_pending`; the caller's outer loop drives the mailbox. Use
  `terminate_child` when synchronous-to-completion is needed.
- `terminate_child(&Node, &Atom) -> impl Future<Output = Result<(), _>>`
  -- calls `request_terminate_child`, then `drive_pending`. Returns once the
  child is confirmed dead. The caller's outer loop must not race the mailbox
  concurrently with this call; `drive_pending` reads the supervisor's mailbox
  internally.
- `drive_pending(&Node) -> impl Future<Output = Result<(), _>>` (public) --
  the async pump:
  - While `pending_await()` returns `Some(info)`:
    - Arms `tokio::time::timeout` when `info.shutdown == Timeout(ms) && !info.escalated`.
    - Awaits `recv_with_timeout(mailbox, duration)` -> `RecvOutcome`
      (`Event(Box<MailboxEvent>)` / `Closed` / `Timeout`).
    - On `Event(Killed)` or `Closed`: synthesises the awaited DOWN as
      `killed` and dispatches (sequence completes).
    - On `Event(other)`: dispatches via `handle_event`.
    - On `Timeout` (slice elapsed): loops to re-check the deadline.
    - Once deadline elapses for a `Timeout` child: calls
      `escalate_in_flight`.
  - Once `pending_await()` is `None`: drains buffered events via
    `next_buffered()` + `handle_event`.
- `drive_retries(&Node) -> impl Future<Output = Result<(), _>>` -- retries
  every `restarting` child; drains pending starts after.
- `escalate_in_flight(&Node) -> impl Future<Output = Result<(), _>>` --
  acquires substrate, calls core `escalate_in_flight`.

#### Free-function driver helper

- `handle_node_event(&mut SupervisorHost, &Node, NodeEvent) -> impl Future<Output = Result<(), _>>`
  -- maps `NodeEvent::PeerConnected` to `SubstrateEvent::NodeUp` and
  `NodeEvent::PeerDisconnected` to `SubstrateEvent::NodeDown` (with the typed
  `NodeDownCause` lowered to its OTP `nodedown_reason` atom term), then awaits
  `host.handle_event`. All other `NodeEvent` variants are silently ignored
  (`Ok(())`). Drive from the `select!` loop alongside the mailbox drain (see
  drive-loop sketch below). The supervisor core ignores `NodeUp` / `NodeDown`
  for its own state machine, but the routing is provided so the same drive-loop
  pattern applies uniformly across all tokio host crates -- symmetric with the
  blocking sibling's `handle_node_event` (see
  `docs/crates/erly-supervisor-host-blocking.md`).

#### Type aliases and re-exports

- `SupervisorHostError` type alias: `erly_supervisor_host_core::SupervisorHostError<NodeError>`.
- `BoxFuture<'a, T>`: `Pin<Box<dyn Future<Output = T> + Send + 'a>>`.
- `StartFn`: the async start-closure alias.
- Re-exports from `erly-supervisor-host-core`: `AutoShutdown`, `ChildCounts`,
  `ChildStatus`, `ChildType`, `Modules`, `PendingAwait`, `RestartStrategy`,
  `RestartType`, `Shutdown`, `SupervisorEvent`, `WhichChild`.

### Drive-loop sketch

```ignore
use erly_supervisor_host_tokio::{SupervisorHost, RestartStrategy, ChildSpec, ChildType, Shutdown, RestartType, Modules};
use std::sync::Arc;

let node = Node::new(config)?;
let mut sup = SupervisorHost::with_node(
    &node, RestartStrategy::OneForOne, 5, 5,
).await?;

sup.start_child(&node, ChildSpec {
    id: atom("worker"),
    start_fn: Arc::new(|node| Box::pin(async move {
        let (pid, _mb) = node.spawn_local(opts).await;
        Ok(pid)
    })),
    restart_type: RestartType::Permanent,
    shutdown: Shutdown::Timeout(5_000),
    child_type: ChildType::Worker,
    modules: Modules::Dynamic,
    significant: false,
}).await?;

loop {
    match sup.mailbox().recv().await {
        Some(ev) => sup.handle_mailbox_event(ev, &node).await?,
        None => break,
    }
    if sup.has_pending_retries() {
        sup.drive_retries(&node).await?;
    }
}
```

### Out of scope

Everything in `erly-supervisor-host-core`'s Out of scope section applies
here. State-machine logic, restart strategies, and OTP fidelity all live in
`-core`; this crate contributes only the tokio-runtime closure wiring, the
async drive helpers, and the Killed intercept.

#### Out of domain

- **No task ownership.** The supervisor does not spawn a tokio task;
  consumers drive it from their async loop.
- **No distributed supervisor** (local-node only).

#### Deferred (with engineering reason)

- **No `sys:` message handling** (deferred to core; see `-core` doc).

---

## Driving normal-completion in tests

OTP's "process exits `normal` by returning from its loop, firing `DOWN(normal)`
to monitors" maps to `Node::terminate_local(pid)` on both nodes; the
unified exit-signal helper makes `Node::exit(pid, normal)` a no-op for
non-trapping pids (the OTP-correct behaviour for an external exit signal,
per `erlang.erl exit_signal/2`). The
`auto_shutdown_any_significant_triggers_on_significant_down` test uses
`node.terminate_local(&pid).await` to drive the significant child's normal
completion -- the same primitive `erly-supervisor-host-blocking/tests/strategies.rs`
already uses for its normal-completion paths. Any tokio-side test that
needs "the child returned normally" must call `terminate_local`, not
`node.exit(pid, normal)`.

---

## Dependencies

| Crate | Layer | Role |
|-------|-------|------|
| `erly-supervisor-host-core` | 8 | The substrate-generic host state machine |
| `erly-node-substrate` | 6 | `NodeSubstrate` trait, `SubstrateEvent` |
| `erly-node-tokio` | 7 | Concrete tokio driver: `Node`, `AsyncMailbox`, `MailboxEvent`, `NodeError` |
| `erly-symbols` | 1 | `Atom`, `Pid`, `Ref` |
| `erly-etf` | 2 | `Term` (exit reasons) |
| `tokio` | -- | `sync`, `rt`, `macros`, `time` features |

---

## Performance budget

Inherits `erly-supervisor-host-core`'s budget; bridge dispatch is
`recv_with_timeout` + sync core; benchmarks deferred per ADR 0015.

---

## Definition of done

Thin tokio bridge with full parity to `erly-supervisor-host-core`'s state
machine:

- `ChildSpec` with async `StartFn`.
- `SupervisorHost` wrapper: named + dynamic constructors, start/terminate
  passthrough, starters-map reconciliation after each pending-start drain.
- `terminate_child` / `handle_mailbox_event` / `drive_pending` async pump
  with kill-escalation deadline and `MailboxEvent::Killed` intercept.
- `handle_mailbox_event` Killed intercept: surfaces
  `SupervisorHostError::SupervisorTerminated` before the `From` conversion.
- Full async bridge integration tests covering `one_for_one`, `temporary`,
  Killed intercept, `terminate_child` drive-to-dead, `auto_shutdown`,
  deferred retry, and `simple_one_for_one` shared-spec semantics.

---

## Test coverage

`tests/strategies.rs` -- async integration tests (`#[tokio::test]`) against
a real `erly-node-tokio` node. These focus on tokio-bridge-specific
behaviour; substrate-generic state-machine coverage lives in
`erly-supervisor-host-core/tests/cross_substrate.rs`.

- `with_node_allocates_supervisor_pid` -- constructor round-trip; supervisor
  gets a unique local pid.
- `start_child_registers_and_returns_pid` -- named start; child appears in
  `which_children` and `count_children`.
- `start_child_duplicate_id_fails` -- `ChildAlreadyRegistered` on duplicate.
- `count_children_reflects_specs_and_active` -- worker/supervisor counts.
- `one_for_one_restarts_on_async_down` -- permanent child crash fires a
  `MonitorDown` through `handle_mailbox_event`; child is restarted.
- `temporary_child_not_restarted_on_async_exit` -- temporary child exits;
  no restart; spec removed.
- `killed_event_intercepted_not_routed_as_exit` -- a synthesised
  `MailboxEvent::Killed` is intercepted before the `From` conversion; the
  bridge returns `Err(SupervisorTerminated { reason })` and no restart logic
  fires. The dead supervisor leaves its children in `which_children` for the
  caller to clean up. Pins the Killed-vs-Exit intercept + SupervisorTerminated
  surfacing.
- `terminate_child_completes_synchronously_via_drive_pending` -- `terminate_child`
  returns only after the child's DOWN is consumed.
- `auto_shutdown_any_significant_triggers_on_significant_down` --
  significant transient child exits normally via `node.terminate_local`;
  `handle_mailbox_event` returns `Err(AutoShutdownTriggered)` and the
  `AutoShutdownTriggered` observability event is emitted.
- `significant_under_never_rejected_at_spec_validation` -- `auto_shutdown`
  validation: a significant child under `Never` is rejected.
- `start_failure_defers_retry_via_drive_retries` -- a start_fn failure during
  restart marks the child `ChildStatus::Restarting`; `has_pending_retries`
  holds.
- `simple_one_for_one_rejects_plain_with_node` -- `with_node` rejects
  `SimpleOneForOne` (requires `with_node_dynamic`).
- `simple_one_for_one_rejects_start_child` -- named `start_child` rejected on
  a `with_node_dynamic`-constructed supervisor.
- `simple_one_for_one_dynamic_children_share_starter` -- multiple
  `start_dynamic_child(&node)` calls all use the shared spec stashed at
  `with_node_dynamic` time; `which_children` reports `id = undefined`.
- `simple_one_for_one_terminate_child_by_id_rejected` -- `terminate_child`
  by id on `SimpleOneForOne` returns `SimpleOneForOneTerminateByPid`.
- `killed_during_one_for_all_group_restart_drains_cleanly` -- a
  `MailboxEvent::Killed` arriving while a `OneForAll` group restart is
  in progress drains cleanly; returns
  `Err(SupervisorTerminated { reason })` after completing the in-flight
  drain. This is a distinct scenario from
  `killed_event_intercepted_not_routed_as_exit` (which tests the simple
  case with no in-flight restart).

---

## Open questions

None.
