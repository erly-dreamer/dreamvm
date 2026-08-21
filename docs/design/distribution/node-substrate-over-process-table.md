# Node substrate over scheduler-owned residents

Status: implemented. [ADR 0015](../../decisions/0015-node-substrate-over-process-table.md)
defines the host boundary; [ADR 0014](../../decisions/0014-multi-scheduler-runtime.md)
defines the scheduler ownership it preserves.

## Purpose

`dreamvm-node-substrate` lets native Rust services participate in DREAM's
process model without sharing mutable VM state with an async task. Its
`DreamSubstrateTx` type implements erly's synchronous, sans-I/O
`NodeSubstrate` trait. Native hosts can therefore use ordinary BEAM identities,
mailboxes, registered names, links, monitors, timers, and `gen_call` replies
while every state change still runs on the scheduler that owns the affected
process.

The same boundary also carries off-VM eval, native callbacks into BEAM,
process-home effects, and maintainer queries. These are DREAM extensions around
the same ownership rule; they are not additions to erly's trait.

## Ownership and data flow

Each scheduler owns one `ProcessState` and one `ResidentStore`. A Tokio task
may not borrow either owner or move it behind a shared lock. Work crosses the
boundary as typed messages instead:

```text
BEAM or native process mailbox
    -> RustProcess bridge
    -> native host task
    -> DreamSubstrateTx
       HostOp -> scheduler drain -> ProcessState / Store / dist
       SubstrateQuery -> owning scheduler -> one-shot reply
```

`HostOpSender` is the ordered effect lane. Production senders pair its
`std::sync::mpsc` channel with the scheduler's idle notification, so work queued
after the run loop parks wakes it promptly. The scheduler drains effects at a
run-loop boundary and applies them through one owner operation over its
`ProcessState` and `ResidentStore`. Local delivery, cross-scheduler delivery,
signals, wakeups, and distribution then use the same primitives as
BEAM-originated work.

`SubstrateQuery` is the read lane. Pid-scoped reads follow the target's fixed
owner through the current PID-directory route. Node-wide reads fan out where
the state is sharded and fail rather than returning a plausible partial answer
when a required scheduler has stopped. Registered names and other genuinely
shared state are read once from their node-wide owner.

The two lanes are intentionally separate. Channel order is preserved within
one effect producer, but a query is not a fence for an effect sent on another
lane or by another producer. Callers that need an effect-then-read guarantee use
the applied-quiescence fence before issuing the read.

## Layering

`dreamvm-node-substrate` is a layer-7 adapter. Its production dependencies stop
below `dreamvm-sched`; the scheduler depends on the adapter to consume its
messages, never the reverse. Scheduler integration appears as a dev-dependency
only for end-to-end contract tests.

The ownership split is:

- erly defines `NodeSubstrate`, its event and envelope types, and the
  substrate-generic host behavior;
- [`dreamvm-node-substrate`](../../crates/dreamvm-node-substrate.md) translates
  host operations into typed effects and queries;
- [`dreamvm-process`](../../crates/dreamvm-process.md) owns process lifecycle,
  mailboxes, names, aliases, signals, relationships, and timer semantics;
- [`dreamvm-sched`](../../crates/dreamvm-sched.md) owns drain ordering,
  cross-scheduler routing, BEAM execution, and scheduler-local resources;
- [`dreamvm-host-runtime`](../../crates/dreamvm-host-runtime.md) owns native task
  supervision, mailbox bridges, service installation, and process-driver
  lifecycle; and
- [`dreamvm-node`](../../crates/dreamvm-node.md) owns distribution coordination
  and transport rather than the substrate adapter.

Pids, references, atoms, ports, and node names remain canonical
`erly-symbols` identities as required by
[ADR 0004](../../decisions/0004-identity-types-live-once.md).
`dreamvm-term` wraps those identities for in-VM storage; it does not redefine
them.

## Boundary contracts

### Identity, terms, and mailboxes

`DreamSubstrateTx` receives the VM's shared `PidGenerator` and `AtomTable`.
Host-minted pids therefore cannot collide with scheduler-minted pids, and pid
locality compares both node name and creation. References use the same
VM-scoped identity rules.

erly hosts speak `erly_etf::Term`; scheduler effects carry detached DREAM
terms. Conversion happens before an effect is queued, so a conversion failure
cannot expose a partial scheduler-side operation. Terms retained across a task
or channel boundary never borrow a process heap.

`NodeSubstrate::Mailbox` is the opaque `HostMailbox` marker. The actual mailbox
and process slot remain in `ResidentStore`. Minting a pid through
`spawn_local` does not install a runnable process by itself: the host-runtime
adapter must install the matching `RustProcess` or device driver and tie its
lifecycle to that pid.

### Effects

The scheduler maps host effects onto existing runtime operations:

| Effect family | Runtime contract |
| --- | --- |
| Send and reply | Use ordinary local, alias, cross-scheduler, or distribution routing and the normal wake path. |
| Registration | Update the VM-wide name registry through `ProcessState`; duplicate names retain the existing owner. |
| Monitor, link, unlink, and exit | Use the same local, remote, and signal semantics as their BEAM counterparts. Name monitors retain the `{Name, Node}` DOWN object and an absent name produces `noproc`. |
| Process teardown | `TerminateLocal` reclaims the slot and publishes lifecycle effects; `Exit` sends a possibly trappable exit signal. Hosted services may use the two-phase exit operations to clean up children before publishing DOWN. |
| Timers | Route arm, read, and cancel operations to the owner's scheduler wheel and acknowledge the result to the host thread. |
| Distributed spawn reply | Preserve the actual requester pid as the `DOP_SPAWN_REPLY` destination. |
| BEAM apply and eval | Start ordinary scheduled BEAM work and return the detached result through a one-shot capability. |
| Quiescence | Confirm that already accepted effects, including transitive sibling work, have reached an applied boundary. |

Trusted host effects use an unbounded channel because they come from VM-scoped
runtime handles and compiled-in services and must remain usable for
cancellation and teardown. Application-facing eval and direct-call request
ingress uses bounded channels where backpressure is an application-facing
contract.

Async process-home monitor and link creation is prepared before it is
published. The process home queues the commit immediately before returning the
handle or success to the caller. Dropping a future before that point therefore
does not leave lifecycle state to roll back.

### `gen_call` replies

A decoded `GenCallEnvelope` contains both the caller and its reply tag.
`DreamSubstrateTx::reply_gen_call` preserves that capability:

- a bare monitor-reference tag becomes `{Mref, Reply}` and is sent to the
  caller pid;
- an alias tag becomes `{[alias | Mref], Reply}` and is sent through alias
  routing, even when the caller is local.

The alias route is load-bearing. It lets a timed-out call deactivate its reply
capability and lets off-VM calls resolve into a channel alias. Shortcutting a
local alias reply directly into the caller's mailbox would turn an OTP-style
late-reply drop into mailbox garbage and would bypass Rust callers entirely.

The scheduler applies the resulting send at a run-loop boundary. A local BEAM
caller resumes through its ordinary receive wakeup; a remote caller uses the
distribution path. The extra boundary is expected asynchronous-message
latency, not a reason to block the scheduler on a host task.

### Authoritative reads and synchronous trait calls

`DreamSubstrateTx::with_query` supplies authoritative `whereis`, liveness,
registered-name, connected-node, process-summary, memory, and maintainer views.
The query is answered on scheduler-owned state and routed to the current process
owner where necessary.

`DreamSubstrateTx::new` is the push-only form. It can resolve names registered
through that transmitter, treats arbitrary liveness conservatively as alive,
and returns empty values for wider introspection. It is suitable only for hosts
whose behavior does not depend on those reads.

The erly trait is synchronous, so query-backed reads and substrate timer
operations may wait on their one-shot reply. They run on a host or application
thread, never on a scheduler thread. On a multithreaded Tokio runtime the wait
uses `block_in_place`; the scheduler remains on its own OS thread and continues
driving the operation.

## Hosted-service lifecycle

A BEAM-visible native service has two cooperating owners:

- a scheduler-owned `RustProcess` holds the pid, mailbox, pending-work
  accounting, links, monitors, and exit state; and
- an off-scheduler task holds the erly host or Rust callback state and performs
  work that may await or block outside the scheduler.

The process bridge forwards mailbox messages to the task. The task replies or
changes process state only through `DreamSubstrateTx`. Dropping the process
bridge closes the task's input; task panics are contained and become abnormal
process exits. Composite services use controlled or two-phase exit so owned
children are released before the parent's exit becomes observable.

Rust-authored gen servers and supervisors now use this boundary directly
through the host runtime. That is separate from Erlang's `gen_server` and
`supervisor` modules, which continue to run as ordinary BEAM bytecode.

## Runtime adapters and current limits

The substrate is complete enough to support the current native-service
adapters. Installing an adapter does not imply that it replaces an already
running OTP service:

| Adapter | Current role |
| --- | --- |
| File | Implements `file_server_2` and per-open device processes. The CLI installs it only when the name is unbound; a normal OTP kernel boot keeps OTP's file server, and whole-file operations may still use the scheduler's `prim_file` path. The coordinated replacement is tracked in the [backlog](../../process/backlog.md) and the [native file front-door design](../otp-surface/ka3-ka4-native-file-front-door.md). |
| Code | Answers `get_object_code` and `all_loaded` from a code-server snapshot when no process already owns `code_server`. Loading, `on_load`, deletion, and purge remain scheduler-owned under [ADR 0034](../../decisions/0034-scheduler-owned-code-load-transactions.md); purge keeps its owner-routed live-frame scan. |
| I/O | Provides an additive group-leader protocol device. The default daemon install uses a discard sink and does not rewrite any process's group leader or replace the existing terminal paths. Embedders may supply another sink. |
| Global | Provides local-node registration, lookup, and send when `global_name_server` is otherwise unbound. Cluster locks, synchronization, conflict resolution, and tracing are not implemented by the local erly core; distributed takeover serialization remains a [backlog](../../process/backlog.md) concern owned above this adapter. |
| Network kernel | Provides a bounded fallback host for node state, connect requests, tick synchronization, and node-event forwarding when neither OTP nor DREAM's BEAM shim owns `net_kernel`. Unsupported control or mutation calls return `{error, not_supported}`. Distribution lifecycle and policy remain outside this adapter. |
| erpc | The supervised adapter and requester-preserving spawn-reply path exist, but the default install does not forward inbound distribution requests into the Rust host. The complete BEAM `erpc:execute_call/4` path remains authoritative; the limitation is owned by the [host-runtime scope](../../crates/dreamvm-host-runtime.md). |
| Rust gen server and supervisor | Application-facing Rust services use erly's substrate-generic cores over `DreamSubstrateTx`, including timers, system messages, restart strategy, dynamic children, and orderly teardown. |

The `pg` compatibility host is separate. DREAM's live `pg:*` behavior follows
the BEAM/BIF path and does not cross this mailbox-reply boundary.

These limits belong to the service or transport that owns the missing behavior,
not to `NodeSubstrate` itself. Adding another generic effect is appropriate only
when a real host operation cannot be expressed through the existing send,
relationship, timer, apply, query, or lifecycle contracts.

## Failure and shutdown behavior

- A closed effect lane returns `SubstrateError::ChannelClosed`; infallible trait
  teardown becomes a no-op after the scheduler has stopped.
- ETF conversion and process-limit failures are reported before an invalid
  process or partial effect is published.
- Most synchronous trait reads degrade conservatively during shutdown. The
  application-facing `QueryHandle` instead reports `QueryError::SchedulerStopped`.
- Forwarded queries and node-wide aggregates fail closed when an owning
  scheduler cannot answer.
- No host callback, query, or timer wait may block the scheduler thread.

This is an in-process integration boundary, not a hostile-tenant security or
crash-isolation boundary.

## Verification

The maintained coverage is split by owner:

- `dreamvm-node-substrate` unit tests cover identity, conversion, reply tags,
  routing, registration, closed channels, and sender identity;
- `tests/conformance.rs` runs erly's shared substrate contract through a real
  scheduler drain;
- `tests/substrate_query.rs` and `tests/native_timer_contract.rs` cover
  authoritative reads, scheduler fan-out, fixed-owner routing, stopped
  siblings, and timer ownership;
- `dreamvm-sched` tests effect and query drain behavior against real process,
  signal, alias, timer, apply, fixed-owner, and distribution paths; and
- `dreamvm-host-runtime` integration tests cover file, code, I/O, global,
  network-kernel, erpc, gen-server, and supervisor adapters.

Run the focused boundary tests with:

```bash
cargo test -p dreamvm-node-substrate
```

Repository-wide documentation, layer, and compile checks run under `just gate`.

## Related decisions

- [ADR 0004](../../decisions/0004-identity-types-live-once.md):
  canonical identity types.
- [ADR 0014](../../decisions/0014-multi-scheduler-runtime.md): per-scheduler
  ownership and queued cross-scheduler effects.
- [ADR 0015](../../decisions/0015-node-substrate-over-process-table.md): the
  accepted host-substrate boundary.
- [ADR 0022](../../decisions/0022-decouple-delivery-from-scheduler-placement.md):
  delivery follows process residency rather than inferred scheduler placement.
- [ADR 0029](../../decisions/0029-rust-interop-architecture.md): Rust and BEAM
  process ownership and public interop boundaries.
