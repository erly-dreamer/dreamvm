# erly-supervisor-host-core

Status: ready
Release: v0.1
Layer: 8

## What this crate is

The runtime-neutral, substrate-generic core of the
`erly-supervisor-host` family: a full OTP-faithful local supervisor
tree that tracks child processes, monitors them, and applies restart
strategies over any `NodeSubstrate`.

**Layer:** 8 (host tier; ADR 0031). Generic over `NodeSubstrate` (layer
6, ADR 0034); depends additionally on `erly-symbols` (layer 1) and
`erly-etf` (layer 2). **Never bound to a concrete `erly-node`.**

**Dependencies:** `erly-node-substrate` (the `NodeSubstrate` seam --
this host is generic over the substrate, never bound to a concrete
`erly-node`; ADR 0034), `erly-symbols` (`Atom`, `Pid`, `Ref`,
`MonitorTarget`), `erly-etf` (`Term`: exit reasons, DOWN payloads).
`thiserror` for the error derive.

## Why a `-core` crate (the family split)

The `erly-supervisor-host` family ships as **three** crates:

- **`erly-supervisor-host-core`** (this crate) -- the substrate-generic
  `SupervisorHost<M>`, the full OTP restart state machine (all four
  strategies, deferred retry, pending-termination, intensity tracking,
  auto_shutdown, observability events). No concrete-Node dependency; no
  closure storage.
- **`erly-supervisor-host-blocking`** -- thin bridge for `erly-node-blocking`:
  user-facing `ChildSpec<S>` with sync `StartFn`, closure storage, and the
  Node-specific synchronous shutdown helpers (`terminate_child` /
  `handle_mailbox_event` / `drive_pending`).
- **`erly-supervisor-host-tokio`** -- thin bridge for `erly-node-tokio`:
  user-facing `ChildSpec` with async `StartFn`, closure storage, async drive
  helpers, plus the `MailboxEvent::Killed` intercept (see by-design.md).

The split mirrors `erly-genserver-core`, `erly-pg-host-core`, and the rest of
the host fleet. ADR 0031 provides for `erly-<capability>-host-core` "if the
seam is load-bearing"; for the supervisor host it is, for two reasons:

1. **No runtime-divergent dispatch.** The restart state machine -- child
   monitoring, intensity tracking, group restart sequencing, auto_shutdown --
   is identical across runtimes. The only per-runtime differences are how the
   `start_fn` is called (sync vs async) and how the shutdown deadline clock
   is owned; both belong in the bridges, not here.
2. **A BYO-substrate runtime consumes `-core` directly.** A cooperative
   scheduler that implements `NodeSubstrate` links this crate directly,
   without pulling in `erly-node-blocking` or `erly-node-tokio`.

## Runtime stance

Sans-io. Substrate-generic via `NodeSubstrate` (ADR 0034). User
start-handler closures live in the bridges (sync vs async closure shapes
share no signature; HRTB-typed storage of an async
`NodeSubstrateGuard<'a>`-bound closure is ruled out by the `<S>`-method
generic). Core exposes a `next_pending_start` / `apply_start_result`
queue protocol the bridges drain.

## Scope

### In scope

#### Construction

- `SupervisorHost::with_substrate<S: NodeSubstrate<Mailbox = M>>(&mut S, strategy, max_restarts, max_seconds) -> Result<Self, SubErr<S>>`
  -- allocates a local pid with a trap-exit mailbox via `spawn_local`, stores
  the mailbox, initialises the child table and intensity tracker. Generic over
  `S: NodeSubstrate<Mailbox = M>` (ADR 0034).
- `set_auto_shutdown<E>(&mut self, policy: AutoShutdown) -> Result<(), SupervisorHostError<E>>`
  -- update the `AutoShutdown` policy at runtime (OTP 24+). Rejects
  `AnySignificant` / `AllSignificant` on `SimpleOneForOne` supervisors
  (mirrors `supervisor.erl:2080-2083`). This method is on the core type;
  bridges expose it as a passthrough.

#### Restart strategies and types

- `RestartStrategy`: `OneForOne`, `OneForAll`, `RestForOne`,
  `SimpleOneForOne`. `strategy()` accessor for bridges.
- `RestartType`: `Permanent`, `Transient`, `Temporary`.
- `ChildType`: `Worker`, `Supervisor`.
- `Shutdown`: `BrutalKill`, `Timeout(u64 ms)`, `Infinity`. Drives the
  per-bridge shutdown deadline and the escalation action
  (`escalate_in_flight`).
- `Modules`: `List(Vec<Atom>)`, `Dynamic`. Maps to OTP
  `modules() = [module()] | dynamic` (`supervisor.erl:351`). Stated
  explicitly because host children start from an opaque closure with no MFA;
  OTP's automatic `[M]` derivation (`supervisor.erl:2182-2184`) cannot apply.
- `AutoShutdown`: `Never` (default), `AnySignificant`, `AllSignificant`.
  Maps to OTP `supervisor:auto_shutdown()` (`supervisor.erl:340`), OTP 24+.
- `ChildSpec` (metadata only, no closure): `id`, `restart_type`, `shutdown`,
  `child_type`, `modules`, `significant`.

#### Initial child start protocol

For named children (all strategies except `SimpleOneForOne`):

- `validate_for_start(&ChildSpec) -> Result<(), _>` -- pre-start checks
  (idle guard, not `SimpleOneForOne`, no duplicate id, `significant`
  validation). Bridge calls this before invoking the user closure.
- `register_started_child(&mut S, ChildSpec, Pid) -> Result<usize, _>` --
  installs the monitor, appends the `ChildEntry`, emits `ChildStarted`.
  **Atomic on monitor failure**: `substrate.monitor` runs BEFORE mutating
  `self.children` / `self.monitor_map`, so a `Substrate(E)` error leaves
  the supervisor in its pre-call state. (The shipped substrate impls are
  infallible here; the atomicity matters for foreign substrates.)

For dynamic children (`SimpleOneForOne`):

- `validate_for_dynamic_start(&ChildSpec) -> Result<(), _>` -- analogous
  pre-start checks (idle guard, requires `SimpleOneForOne`).
- `register_dynamic_started_child(&mut S, ChildSpec, Pid) -> Result<usize, _>`
  -- same shape as `register_started_child`; kept as a distinct entry point
  for symmetry with OTP's two start paths.

#### Pending-start protocol (closure call-points)

After `handle_event`, `request_terminate_child`, and `drive_retries`, the
bridge drains pending starts in a loop:

```ignore
while let Some(idx) = host.next_pending_start() {
    let spec = host.spec_at(idx).clone();
    let pid_result = bridge_invoke_closure(&spec);
    host.apply_start_result(sub, idx, pid_result)?;
}
```

The more general entry point is `apply_start_outcome`, which accepts a
`StartOutcome` value (covering both `Started(Pid)` and `Ignored`).
`apply_start_result` is a convenience wrapper that converts `Ok(pid)` to
`Ok(StartOutcome::Started(pid))` before delegating.

- `next_pending_start() -> Option<usize>` -- pop the next child index to
  start.
- `spec_at(idx: usize) -> &ChildSpec` -- the metadata-only spec for bridge
  starter lookup.
- `child_count() -> usize` -- upper bound on a valid child index.
- `apply_start_outcome<S>(&mut S, idx, Result<StartOutcome, _>) -> Result<(), _>` --
  the primary entry point. On `Ok(StartOutcome::Started(pid))`: install pid,
  monitor, emit `ChildRestarted`. On `Ok(StartOutcome::Ignored)`: the child
  returned `{ok, undefined}`; spec is retained (unless `Temporary`); no pid
  installed; delegates to `register_ignored_child`. On `Err`: emit
  `ChildStartError` + `RestartRetryScheduled`, set `restarting`, clear the
  rest of the queue (OTP `start_children` stop-at-first-failure,
  `supervisor.erl:1550-1561`). **Atomic on monitor failure**: same guarantee
  as `apply_start_result`.
- `apply_start_result<S>(&mut S, idx, Result<Pid, _>) -> Result<(), _>` -- on
  `Ok(pid)`: install pid, monitor, emit `ChildRestarted`. Convenience wrapper
  around `apply_start_outcome` for bridges whose start closure cannot return
  `ignore`. On `Err`: same path as `apply_start_outcome`. **Atomic on
  monitor failure**: `substrate.monitor` runs BEFORE mutating
  `self.children` / `self.monitor_map`, so a `Substrate(E)` error leaves
  the child entry in its pre-call state (typically pid=None, restarting
  flag preserved -- if the call was from a `drive_retries` retry, the
  retry can re-attempt cleanly).
- `register_ignored_child<S>(&mut S, idx) -> Result<(), _>` -- records the
  `Ignored` outcome for a named child: retains the `ChildSpec` (unless
  `Temporary`, in which case it is removed), installs no pid, emits no
  `ChildRestarted`. Called by `apply_start_outcome` on the `Ignored` arm;
  also callable directly by bridges that resolve the ignore case outside the
  standard start protocol.

#### `StartOutcome`

```text
pub enum StartOutcome {
    /// The child was started successfully.
    Started(Pid),
    /// The child returned `ignore` (`{ok, undefined}`): spec retained
    /// unless Temporary; no pid installed. OTP `supervisor.erl` start path.
    Ignored,
}
```

`StartOutcome` is the typed result bridges produce from their closure
invocation. The blocking bridge's `start_dynamic_child` returns
`Result<Option<Pid>, _>` (where `None` maps `Ignored`); a BYO-substrate runtime and other
foreign substrates interact with the outcome directly via
`apply_start_outcome`.

The pid in `Started(Pid)` must be one the substrate recognises as a
process. `register_started_child` monitors it unconditionally, and both
shipped nodes answer a monitor of a local pid they have no trace of with
an immediate `noproc` DOWN. A bare identity -- `Node::local_pid()` with
no `subscribe`, no link and no monitor -- therefore reads as a child that
died the instant it was registered, and the supervisor restarts it in a
loop until `max_restarts` trips. Give the pid a mailbox, or (for an
identity the node hosts on behalf of something else) a link or a
monitor. This is a change in visible behaviour: before the nodes' monitor
`noproc` rule, such a registration hung silently instead.

#### Event handling

- `handle_event<S>(&mut S, SubstrateEvent) -> Result<(), _>` -- the
  substrate-neutral event entry point. When idle, dispatches `MonitorDown`
  / `Exit` (may begin a group-restart termination sequence or queue pending
  starts). When a termination is in flight, only the awaited `MonitorDown`
  advances the state machine; every other event is buffered onto
  `pending_redispatch` and replayed via `next_buffered` once the sequence
  completes (OTP selective-receive ordering).
- `next_buffered() -> Option<SubstrateEvent>` -- pop the next replayed event
  after a termination sequence completes. The bridge feeds these back through
  `handle_event`.

#### Termination

- `request_terminate_child<S>(&mut S, &Atom) -> Result<(), _>` -- send the
  configured exit signal and record a `PendingTermination`, then return. The
  child's entry is removed once its DOWN is fed back through `handle_event`.
  Rejected by id on `SimpleOneForOne` with `SimpleOneForOneTerminateByPid`
  (OTP `supervisor.erl:1098-1101`). Requires idle.
- `escalate_in_flight<S>(&mut S) -> Result<(), _>` -- send the untrappable
  `kill` for an in-flight `Timeout` child whose grace window has elapsed
  (OTP `shutdown/1` escalation, `supervisor.erl:1635-1656`). The bridge
  owns the deadline clock; this op is the substrate-neutral escalation
  action. No-op unless a not-yet-escalated `Timeout` child is awaited.
- `validate_for_restart(&Atom) -> Result<usize, _>` and
  `register_restarted_child<S>(&mut S, &Atom, Pid) -> Result<(), _>` -- the
  closure-out `restart_child/2` protocol. The retained spec must be stopped and
  not already restarting. A bridge invokes its retained starter between these
  calls; a starter failure leaves the spec stopped.
- `delete_child<S>(&mut S, &Atom) -> Result<(), _>` -- remove a stopped child
  spec. Running or restarting specs are rejected, matching
  `supervisor:delete_child/2`.

#### Deferred retry

- `drive_retries<S>(&mut S) -> Result<(), _>` -- retry every `restarting`
  child in insertion order. Records one restart against the intensity tracker
  per call (OTP `add_restart`, `supervisor.erl:1473`). Queues pending starts
  the bridge drains via `next_pending_start` + `apply_start_result`. Requires
  idle.
- `has_pending_retries() -> bool` -- whether any child is in the
  `restarting` state.

#### Observability

- `which_children() -> Vec<WhichChild>` -- snapshot of
  `(id, status, child_type, modules)` matching OTP's `which_children/1`
  4-tuple (`supervisor.erl:1169-1180`). Id is `undefined` for
  `SimpleOneForOne` children (`supervisor.erl:1162-1167`).
  - `ChildStatus`: `Running(Pid)`, `Restarting`, `NotRunning`.
  - `WhichChild::pid() -> Option<&Pid>` -- running-pid convenience.
- `count_children() -> ChildCounts` -- `specs`, `workers`, `supervisors`,
  `active`. Matches OTP `supervisor:count_children/1`.
- `take_events() -> Vec<SupervisorEvent>` -- drain accumulated observability
  events. Call after each drive step. The crate does not log; callers
  observe lifecycle points via this event stream.
- `self_pid() -> &Pid` -- the supervisor's own local pid.
- `mailbox() -> &mut M` -- the supervisor's own mailbox, for the bridge's
  drive loop.
- `has_pending_termination() -> bool` -- whether a child-termination sequence
  is in flight.
- `pending_await() -> Option<PendingAwait>` -- a view of the child whose DOWN
  is currently awaited (`pid`, `mon_ref`, `shutdown`, `escalated`), so a
  foreign driver knows which DOWN to feed and when to escalate.
- `auto_shutdown() -> AutoShutdown` -- the current policy.

#### `killed_term`

```text
pub fn killed_term() -> Term
```

A free function that returns the `kill` atom as a `Term`. Used by both
bridges to synthesise the exit reason when a `MailboxEvent::Killed` is
received: the supervisor's own process was killed (received an untrappable
`kill` signal), so the exit reason is `kill` per OTP semantics. Lives in
the core so both the blocking and tokio bridges can share it without
depending on each other. Callers outside the host family that need the
`kill` atom as a `Term` may use it, but the type is intentionally minimal;
it is not a general OTP-atom utility.

#### `SupervisorEvent` variants

Mirrors OTP `supervisor.erl`'s `report_progress` / `?report_error` call
sites. All variants carry `Atom` ids and `Pid` / `Term` payloads from
canonical `erly-symbols` / `erly-etf` types.

| Variant | OTP call site | Meaning |
|---------|---------------|---------|
| `ChildStarted { id, pid }` | `report_progress` (`supervisor.erl:1024,1028`) | Initial `start_child` / `start_dynamic_child` succeeded. |
| `ChildTerminated { id, pid, reason }` | `?report_error(child_terminated, ...)` (`supervisor.erl:1427,1439,1442`) | Child exited and will be restarted. Not emitted for normal/shutdown exits of transient/temporary children. |
| `ChildRestarted { id, pid }` | `report_progress` on restart path (`supervisor.erl:1531-1534`) | Successful restart after a prior `ChildTerminated` or deferred retry. |
| `ChildStartError { id }` | `?report_error(start_error, ...)` (`supervisor.erl:1013,1524,1538`) | `start_fn` returned an error during a (re-)start attempt. Followed by `RestartRetryScheduled` when the child enters deferred-retry. |
| `RestartRetryScheduled { id }` | `{try_again_restart, Id}` cast (`supervisor.erl:1539`) | Child entered `Restarting` state. |
| `ShutdownError { id, pid, reason }` | `?report_error(shutdown_error, ...)` (`supervisor.erl:1593`) | Child's DOWN reason during synchronous shutdown was not in OTP's clean-exit set (faithful to `shutdown/1`, `supervisor.erl:1609-1657`). |
| `AutoShutdownTriggered { trigger_id }` | `do_auto_shutdown` (`supervisor.erl:1446-1470`) | `auto_shutdown` condition met; pushed before `Err(AutoShutdownTriggered)`. |
| `MaxRestartIntensityReached` | `?report_error(shutdown, reached_max_restart_intensity, ...)` (`supervisor.erl:1488`) | Intensity limit exceeded; pushed before `Err(MaxRestartIntensityExceeded)`. |

Events within a single `handle_event` or `drive_retries` call are in causal
order. Terminal events are pushed before the corresponding `Err` is returned
so the caller sees them even if they match only on `Ok(())`.

#### `SupervisorHostError<E>`

Generic over the substrate error `E` (`NodeSubstrate::Error`; ADR 0034).
The typed substrate error is the `Substrate` variant's source -- never
stringified.

| Variant | Meaning |
|---------|---------|
| `Substrate(E)` | Substrate op failed (spawn / monitor / exit / register). |
| `ChildAlreadyRegistered { id }` | Duplicate id on `start_child`. |
| `ChildNotFound { id }` | Unknown id on `request_terminate_child`. |
| `ChildRunning { id }` | `restart_child` or `delete_child` requires a stopped child. |
| `ChildRestarting { id }` | `restart_child` or `delete_child` cannot interrupt an automatic restart. |
| `ChildStartFailed { id, source: StartError }` | `start_fn` returned an error; the bridge preserves the boxed source and adds child-id context before feeding the result into the core. |
| `MaxRestartIntensityExceeded { max_restarts, max_seconds }` | Restart flood. |
| `SimpleOneForOneRequiresDynamic` | Named `start_child` on a `SimpleOneForOne` supervisor, or dynamic `start_child` on a non-`SimpleOneForOne`. |
| `SimpleOneForOneTerminateByPid` | `terminate_child` by id on `SimpleOneForOne` (OTP `supervisor.erl:1098-1101`). |
| `SimpleOneForOneUnsupported { operation }` | `restart_child` or `delete_child` by id on `SimpleOneForOne`. |
| `InvalidChildSpec { reason }` | Rejected `significant` / `auto_shutdown` combination (`supervisor.erl:2080-2083`, `2207-2210`). |
| `TerminationInProgress` | Mutating op called while a termination sequence is in flight. |
| `AutoShutdownTriggered` | `auto_shutdown` policy fired. Caller tears the tree down. |
| `SupervisorTerminated { reason }` | The supervisor's own mailbox died (the supervisor pid received a non-trapped exit signal). Surfaced by the bridges from `handle_mailbox_event` / `drive_pending` on `MailboxEvent::Killed` or a closed mailbox. The core itself never raises this -- it is a bridge-only outcome but the variant lives on the core's error enum so both bridges share it. |
| `MissingStarter { child_id }` | Bridge invariant violation: core queued a restart for a child whose start closure is no longer in the bridge's starter map. Surfaced instead of panicking; signals a bridge bug (`drain_pending_starts` / `reconcile_starters` out of sync), not a caller error. |

#### Idle precondition on mutating ops

`validate_for_start`, `validate_for_dynamic_start`,
`request_terminate_child`, `validate_for_restart`, `delete_child`,
`drive_retries`, and `apply_start_result` require
the supervisor to be idle (`!has_pending_termination()`) and return
`Err(TerminationInProgress)` otherwise. `handle_event`,
`escalate_in_flight`, `pending_await`, and the read-only accessors are safe
to call mid-termination. The `apply_start_result` gate is defensive: by
construction `pending_starts` is only filled by paths that already require
an idle supervisor, so reaching `apply_start_result` mid-termination
indicates a bridge bug; failing fast is the framework-level invariant
enforcement (`docs/stewardship/resilience.md`).

#### Re-exports

Every workspace type this crate's public surface hands back or demands is
nameable from the crate root, so a consumer needs no direct dependency on
the defining crate:

- `NodeSubstrate`, `SubstrateEvent` (from `erly-node-substrate`) -- the
  substrate contract every generic method is bounded on, and the event type
  `handle_event` / `next_buffered` take and return.
- `Term` (from `erly-etf`) -- the exit reason on
  `SupervisorEvent::ChildTerminated` / `ShutdownError`, and `killed_term`'s
  return.
- `Atom`, `Pid`, `Ref` (from `erly-symbols`) -- child ids and pids on
  `SupervisorEvent` and `ChildStatus`, and `PendingAwait::mon_ref`.

### Out of scope

#### Out of domain

- **No thread or task ownership.** Callers drive from their own poll loop
  or async task (the host-crate model is driver-supplied).
- **No distributed supervisor.** `SupervisorHost` is local-node only.
- **No `which_children` pid liveness verification.** The pid returned is
  the last known pid until a `MonitorDown` fires -- the same trade-off OTP
  makes (`erlang:is_process_alive/1` is explicitly absent from
  `supervisor.erl`'s `which_children/1`).
- **No closure storage.** The user-facing `start_fn` lives in the bridges
  (`erly-supervisor-host-blocking`, `erly-supervisor-host-tokio`). The
  closure shape differs across runtimes; the core stores metadata-only
  `ChildSpec`s and exchanges pids via `next_pending_start` /
  `apply_start_result`. Closure ownership is a bridge concern, not a
  substrate-generic concern.
- **Propagating `substrate.exit` failures from `pump_next` /
   `escalate_in_flight`.** OTP's `exit/2` is fire-and-forget by contract
   (`erlang.erl exit_signal/2`); the discard is OTP-faithful for "target
   gone." Both shipped substrates (`erly-node-blocking`, `erly-node-tokio`)
   are infallible at this op. Foreign substrates (e.g., a BYO-substrate runtime) wanting to
   break out of a stuck `drive_pending` own their own recovery path (they
   control the substrate; if their `exit` can fail meaningfully, they observe
   via their own poll). Surfacing a `SupervisorHostError::Substrate(E)` variant
   for an in-flight bookkeeping case that is not reachable in production is
   unwarranted widening.
- **No `sys:` message handling.** The `sys` module's message protocol
  (`get_status`, `get_state`, `suspend`, `resume`, `change_code`,
  `terminate`) is a `gen_server` convention for exposing process internals
  via the mailbox. This core is substrate-generic and method-call-driven,
  not message-driven; the equivalent observability is available via direct
  methods (`which_children`, `count_children`, `take_events`,
  `pending_await`). Sys-message dispatch belongs in the genserver host or
   the bridge mailbox loop, not the core state machine.

---

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `NodeSubstrate`, `SubstrateEvent` (from `erly-node-substrate`) -- the
  substrate trait and event types this crate's public methods are generic
  over.
- `Atom`, `MonitorTarget`, `Pid`, `Ref` (from `erly-symbols`) -- the identity
  types this crate's public signatures take and return, plus the target
  `NodeSubstrate::monitor` names.
- `GenCallEnvelope`, `LinkTarget`, `SendTarget`, `SpawnOptions`,
  `SpawnResponse`, `TimerError` (from `erly-node-substrate`) -- the
  vocabulary `NodeSubstrate`'s own methods speak in. The trait is
  re-exported here as an *authoring* surface -- a bring-your-own-runtime
  caller writes `impl NodeSubstrate for MyNode` against this root -- so an
  implementor has to be able to spell every one of them.

## Design notes

### Generic over `NodeSubstrate` (ADR 0034) -- non-negotiable

`SupervisorHost<M>` is generic over `S: NodeSubstrate`, never bound to a
concrete `erly-node`. Every substrate operation (`spawn_local`, `monitor`,
`demonitor`, `exit`) goes through the trait. Three runtimes implement it:
`erly-node-blocking`, `erly-node-tokio`, and a BYO cooperative scheduler
.

### Parameterized by the mailbox type `M`, not the substrate `S`

`erly-node-tokio` implements `NodeSubstrate` on a transient
`NodeSubstrateGuard<'a>` (a lock guard re-acquired per drive iteration).
`SupervisorHost<NodeSubstrateGuard<'a>>` would be bound to a single lock
acquisition's lifetime and could never be stored in a struct field.
Parameterizing by `M = S::Mailbox` (which carries no lifetime: `Mailbox`
for blocking, `AsyncMailbox` for tokio, `()` for a foreign stub) keeps the
host long-lived while the substrate-touching methods stay generic over any
`S: NodeSubstrate<Mailbox = M>` acquired transiently at call time. This is
the same pattern as `erly-genserver-core`, `erly-pg-host-core`, and
`erly-code-host-core`. See `docs/by-design.md` for the canonical explanation.

### Closures live in the bridges

The `start_fn` closure shape differs across runtimes: the blocking bridge
uses `Fn(&mut S) -> Result<Pid, _>` (sync); the tokio bridge uses
`Fn(&Node) -> BoxFuture<Result<Pid, _>>` (async). No single signature fits
both. The core stores metadata-only `ChildSpec`s and asks the bridge to start
children via the `next_pending_start` / `apply_start_result` protocol. This
keeps the core substrate-generic without committing to either closure shape.

### Synchronous shutdown as a resumable state machine

OTP's `supervisor` blocks in a selective receive inside `shutdown/1`
(`supervisor.erl:1609-1657`) until the child's DOWN arrives. `NodeSubstrate`
carries no `recv` by design; the core cannot block. A termination is instead
modelled as a `PendingTermination`: the core sends the exit signal and
records the awaited child (`AwaitingChild`: pid, monitor ref, shutdown
policy, escalated flag), then returns. When the awaited `MonitorDown` is fed
back through `handle_event`, the machine advances -- reporting `ShutdownError`
for an unexpected reason, clearing the dead child, then either terminating
the next child in the sequence or running the deferred completion (drop
temporaries + queue restarts via `pending_starts`).

The `Timeout -> kill` escalation keeps the *policy* (`Shutdown`) in the core
and the *clock* in the bridge: the bridge waits up to the grace window, then
calls `escalate_in_flight` (which does `substrate.exit(child, kill)`). The
bridge checks `pending_await().shutdown` + `escalated` to know when and
whether to arm the timer.

Events that arrive while a termination is in flight are buffered onto
`pending_redispatch` (OTP selective receive: only the awaited DOWN advances
the sequence; other events are replayed once the sequence completes). Buffered
events are replayed via `next_buffered` AFTER the sequence completes, not
inline, so `children` indices stay stable across a group restart in progress.

`pump_next` checks `pending_redispatch` for a buffered `MonitorDown`
matching the next child's monitor ref before waiting on the substrate
(`take_buffered_down`). This handles the case where a child crashes on its
own before the group-restart sequence reaches it: the buffered DOWN is
consumed rather than waiting for a DOWN that will never be re-delivered from
the mailbox.

### Intensity semantics

Matches OTP `supervisor.erl`'s `add_restart/1`: a sliding-window deque of
`Instant` timestamps; entries older than `max_seconds` are evicted before
checking the limit; exceeded when `history.len() >= max_restarts`. On exceed
the new restart is NOT recorded (OTP `add_restart/1`'s `{terminate, State}`
branch does not prepend).

### `rest_for_one` restart direction

Terminates and restarts the failed child plus every child started AFTER it in
insertion order; children started before keep running (OTP
`supervisor.erl:82-85`). `SupervisorHost` stores children oldest-first and
slices `[failed_idx, len)`. OTP stores newest-first (prepend at
`supervisor.erl:1821`), so the `split_child`'s `IdsAfter` resolves to the
same set after `children_to_list` reverses on read (`supervisor.erl:1971-1976`).
The distinction is load-bearing for dependency-ordered trees and is asserted
by `rest_for_one_restarts_rest`.

---

## Performance budget

- **Workload:** small supervisor trees (2-20 children), millisecond-scale
  restart latency. Dispatch is `O(n)` over child count for `OneForAll` /
  `RestForOne` -- acceptable at this scale.
- Each live child owns its monitor Ref for constant-time shutdown and
  completion lookup; the Ref-to-index map remains the constant-time DOWN
  dispatch path. Removing a child from the ordered Vec is still O(n), and
  the map's later indices shift in the same pass-order. A stable-slot arena
  would complicate OTP restart ordering without changing the declared
  small-tree workload enough to earn it.
- Deferred benchmarks per ADR 0015 (trigger: profiling shows supervisor
  dispatch on a measured-hot path).

---

## Definition of done

- `SupervisorHost<M>` with all four `RestartStrategy` variants.
- `Shutdown` (`BrutalKill` / `Timeout(ms)` / `Infinity`) with kill escalation.
- `AutoShutdown` (`Never` / `AnySignificant` / `AllSignificant`) with
  per-child `significant` flag (OTP 24+).
- `Modules` (`List` / `Dynamic`) explicitly stated per child.
- `SupervisorEvent` surface (`ChildStarted`, `ChildTerminated`,
  `ChildRestarted`, `ChildStartError`, `RestartRetryScheduled`,
  `ShutdownError`, `AutoShutdownTriggered`, `MaxRestartIntensityReached`).
- Simple-one-for-one shared-spec semantics (`with_substrate_dynamic`,
  `start_dynamic_child`, id=`undefined` in `which_children`).
- Named child start, terminate, explicit restart, and stopped-spec deletion.
- `MailboxEvent::Killed`-vs-Exit intercept documented and handled in bridges.
- Cross-substrate state-machine tests over `StubSubstrate` (no concrete
  Node, no mailbox, no clock).
- A 64-child mixed permanent/temporary group-restart regression covers
  monitor cleanup, ordered survivor restart, repeated Vec removals/index
  shifts, and rejection of a late stale DOWN.
- A deterministic randomized lifecycle regression repeatedly terminates,
  removes or retains, and replaces monitors across temporary and permanent
  children while checking the bidirectional child-Ref/index invariant after
  every step. A monitor-missing pump regression pins the consistent
  already-demonitored path; a direct-Exit regression pins idempotent map
  cleanup and rejection of a later stale DOWN.
- `is_clean_shutdown` truth table pinned by table-driven unit tests
  (hand-port from `supervisor.erl:1609-1657`).
- `next_pending_start` / `apply_start_result` queue protocol for
  closure-out user dispatch.
- Re-exports: `NodeSubstrate`, `SubstrateEvent` (from
  `erly-node-substrate`); `Term` (from `erly-etf`); `Atom`, `Pid`, `Ref`
  (from `erly-symbols`).

---

## Test discipline

Tests are split by concern:

- **`erly-supervisor-host-core/tests/cross_substrate.rs`** -- the
  substrate-generic state machine and closure-out protocol driven over
  `StubSubstrate` (no `Node`, no mailbox, no clock). This is the ADR-0034
  seam proof: the restart logic runs byte-identical over a foreign scheduler.
  Ten tests covering three groupings:
  - Original four: `group_restart_runs_over_foreign_substrate`
    (`one_for_all` multi-child sequential termination + deferred
    restart), `terminate_child_escalation_over_foreign_substrate`
    (`request_terminate_child` + `escalate_in_flight` + DOWN-driven
    completion), `buffered_sibling_down_does_not_strand_group_restart`
    (two near-simultaneous failures under `one_for_all`), and
    `mutating_ops_rejected_mid_termination_over_foreign_substrate`
    (idle-precondition guard).
  - F-0003 regression guards (two tests): `terminate_permanent_child_
    retains_spec_as_not_running` (spec retained as not-running after
    terminate on a running child); `terminate_non_running_permanent_
    child_retains_spec_and_cancels_restart` (pending-starts cleanup
    when terminating a child that is not yet running).
  - F-0007 regression guards (four tests): `register_ignored_child_
    retains_spec_for_non_temporary` and `register_ignored_child_drops_
    temporary_spec` (Ignored start outcome on register path for
    permanent vs temporary children); `apply_start_outcome_ignored_
    retains_non_temporary_spec_on_restart` and `apply_start_outcome_
    ignored_retains_transient_spec_on_restart` (Ignored outcome on
    restart path for non-temporary and transient specs).
- **Bridge tests** prove the per-runtime wiring (sync closure invocation,
  async closure invocation, mailbox-recv ownership, `drive_pending` deadline
  pump, `MailboxEvent::Killed` intercept). See
  `docs/crates/erly-supervisor-host-blocking.md` and
  `docs/crates/erly-supervisor-host-tokio.md`.
- **`src/restart.rs` inline tests** -- `IntensityTracker` unit tests: within
  limit, exceeded on N+1, exceeding restart not recorded in history.
- **`src/host.rs` inline tests** -- `is_clean_shutdown` OTP truth table
  (the `shutdown_error` clean set, by shutdown-type x restart-type), pinned
  by table-driven unit tests. Hand-port from `supervisor.erl:1609-1657`.
- **Differential oracle (ADR 0008):** a real OTP supervisor is run as peer;
  our state machine is validated against OTP behaviour. **Deferred-with-
  engineering-reason** until the "real-OTP-as-client" host harness shape
  lands (`06-concurrency-direction.md`); the cross-substrate + bridge
  integration tests + hand-ported `is_clean_shutdown` truth table pin
  behaviour in the interim. The carve-out is ADR 0036 (host-crate oracle
  carve-out: deferred-until-harness).

---

## Open questions

1. **Differential oracle trigger.** The ADR-0008 oracle against a real OTP
   `supervisor` is deferred until the real-OTP-as-client host harness shape
   lands (`docs/design/06-concurrency-direction.md`). Once the harness
   exists, the follow-up work is to add a `cargo xtask gen-supervisor-host
   -oracle` target (does not exist yet -- shapes alongside the harness
   gain), generate the fixture corpus, and add `tests/realotp.rs`. The
   carve-out covering the deferral is ADR 0036.
