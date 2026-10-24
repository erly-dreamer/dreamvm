# dreamvm-rust-process

Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## Purpose

This crate hosts Rust values as DREAM processes. A `RustProcess` receives terms
from an ordinary resident mailbox and has the same pid, registration,
link, monitor, trace-token, and exit lifecycle as a bytecode process.
`RustProcessHost` keeps the Rust value in a resource so process teardown closes
the value deterministically.

Most application code should use the process and service APIs in
`dreamvm-native`. This crate owns the lower scheduler adapter used by those
APIs and by DREAM's Rust implementations of OTP services.

## Owned surface

- `RustProcess` is the synchronous message callback. Its move-only
  `handle_message_owned` and `handle_exit_owned` callbacks pass `OwnedTerm`
  values across the host boundary. Untrappable kill selects `handle_kill`
  instead of an orderly exit callback, then closes the same resource.
- The hidden contained-shutdown hook defaults to immediate cancellation with
  no callback. Hosted adapters may return `Deferred` only when their original
  task watcher completes the generation-bound exit after state and captures
  retire. This does not invoke an orderly terminate callback.
- `spawn_rust_process` is the doc-hidden bare-table adapter for low-level
  composition and focused tests. Production scheduler roots instead use one
  typed admission that prepares the host and tracker before joining resident
  publication to its scheduler-owned attachment.
- `RustProcessHost` drives one concrete implementation through the scheduler's
  exact term lease and resident scope.
- `DriveRustProcess` is the object-safe scheduler view used to store and drive
  heterogeneous native hosts. A selected drive call receives a
  `SchedulerTermLease` plus `ResidentOps`, never raw process storage.
- `take_native_message_with_residents` is the doc-hidden semantic
  mailbox-consumption seam. It retains the owned message and trace token for
  scheduler settlement.

## Runtime contract

Native processes use the same pid generator, ProcessState, and resident Store
as bytecode processes. The returned pid and the host's retained pid preserve their
`VmIdentityDomain` provenance; they cannot accidentally authorize a
same-number process in another VM. An external pid with identical visible BEAM
fields is likewise not local authority. Message consumption validates the
wrapper before touching the mailbox, and a host cannot be driven or exited
through another VM's resident authority. Messages sent to their pid enter a normal
DREAM mailbox. The
scheduler drives a host on initial activation and existing resident service
nomination, charges one reduction for each message removed from that mailbox,
and owns the complete exit cleanup across process,
port, ETS, native-route, and resource-owner state.

Before a scheduler-hosted callback runs, drive gating, deferred-message
builder ordering, and PID attribution complete under scheduler ownership. One
call-scoped `ResidentOps` bind then supplies the only mailbox authority. It
returns an owned term plus an optional owned trace event, adds no cache, and
cannot escape the callback. The selected Inbox removes its source only after
the payload, live trace label, and any missing receiver cold state are prepared
fallibly. Rejection preserves the message, both save cursors, packed root and
message counts, receiver token, and absent cold state.

Demand-driven implementations use the hidden `take_message_owned` hook to
arbitrate receive intent and cancellation around the existing bounded resident
take. Async homes keep unrequested messages resident; committed results pass
through the same receive-trace settlement before external delivery. Canceled
preparation retires under owner service without touching the source message.
The scheduler does not periodically poll idle receive hooks. Demand-driven
homes prompt the existing resident service owner when intent, cancellation or
a deadline changes. One outstanding prompt retains its original receipt until
owner entry, so cancellation and rearming cannot flood the trusted effect lane.
Explicit standalone `RustProcessHost::drive` calls retain their manual contract.

The hidden `service_cancelled_receive` hook is narrower: a retained effect
head may use it to settle an already-cancelled receive or an idle request
tombstone before retrying that exact effect. It cannot select mail or invoke
`handle_message_owned`. The scheduler keeps ordinary host callbacks blocked
until the original receive or request owner acknowledges idle.

Channel-backed implementations publish a generation-local pending-message
tracker when they are spawned. Each forwarded envelope retains that count
until the receiving body takes it or teardown drops it. This keeps queue limits
and Rust introspection truthful after the scheduler-owned mailbox has drained;
a supervised replacement starts with a fresh tracker.

Root system hosts are prepared while their process reservation is private.
The scheduler forces off-heap messages, installs the pending-message tracker,
stamps the native initial call and exit policy, and preflights attachment
capacity before publication. Resident publication and attachment seating then
complete without a fallible allocation between them. Optional root gen_server
registration follows immediately; a collision extracts the unstarted host,
tears down the exact PID and runtime claims, and drops user state last.

`RustProcess::handle_message_owned` runs
synchronously on its driver. It must not block a scheduler thread. Selected
driving dispatches at most one message per call, which gives receive tracing,
allocation retry, and reduction charging one exact scheduler boundary.
Application work that waits on I/O or performs blocking calls belongs in the
async, thread, or fiber process homes exposed by `dreamvm-native`, not in this
callback.

Every native process forces the Erlang-facing
`message_queue_data = off_heap` flag. This flag does not place the canonical
mailbox outside the resident heap. Scheduler-owned native delivery imports
payloads under the exact RustHost heap lease, with the complete process, Store,
state, and native attachment root inventory available to moving installation
and collection. Native hosts do not execute bytecode, but their heap operations
still use this scheduler-owned root and collection authority.

A native receive detaches the selected message and trace token into immutable
owned terms before removing the mailbox coordinate. Those owned values can
outlive the scheduler turn and reach a host task without borrowing the resident
heap.

### Exit and panic behavior

A normal direct exit propagates linked exits and monitor `DOWN` messages,
removes the process-table entry, and closes the resource. Scheduler-owned
composition performs the wider VM cleanup before removal. Dropping a host
without an explicit exit still closes the Rust resource, but cannot remove the
process-table entry because `Drop` has no table access.

A panic from the message callback is caught at the drive boundary. The host
closes the resource. Driving reports a rootless bounded panic
message which the scheduler materializes during its exact owner-exit
transaction. Panics from VM invariants outside the callback remain fail-fast.

If a retained resource handle closes the process state independently, the next
drive reports an abnormal `closed` exit even when the mailbox is empty. The
scheduler applies the same lifecycle cleanup instead of panicking or leaving a
resident process without a driver.

### Replies and effects

The message callback returns `()`. Scheduler-hosted OTP services and application
processes reply through channels, tasks, or their scheduler-owned host-effect
channel. The object-safe driver returns only the work count, optional owned
receive-trace event, and typed stop outcome.

## Feature flags

- `beam` is the default. It enables ordinary BEAM receive and sequential-trace
  events and includes `native-processes`.
- `native-processes` keeps mailbox and trace-token state transitions without
  depending on the Erlang BIF implementation crate. This is the mode used by
  the native-only SDK build.

## Verification

The crate tests cover:

- guarded spawn, process-limit rejection, and capacity recovery after exit;
- rejection of foreign and external same-visible pids without mailbox mutation;
- mailbox arrival order and message dispatch;
- normal exit, link propagation, monitor delivery, and resource closure;
- contained callback panics and bounded exit reasons;
- receive and sequential-trace behavior in BEAM-capable builds;
- the object-safe scheduler drive contract.

The workspace SDK checks exercise the higher-level native process homes and
hosted services that use this adapter.

## Dependencies and boundaries

- `dreamvm-process` owns process records, mailboxes, admission, and lifecycle.
- `dreamvm-term` supplies terms and provenance-bearing VM pid identity;
  `erly-symbols` remains the explicit canonical projection used at BEAM
  boundaries.
- `dreamvm-resources` owns the typed resource wrapper and panic-dispatch guard.
- `dreamvm-gc` owns `ForceCloseResourceDropHook`.
- `dreamvm-bif-erlang` supplies BEAM receive-trace behavior when the `beam`
  feature is enabled.

This crate does not execute BEAM bytecode, schedule Tokio tasks, or define the
application-facing native SDK. Those responsibilities belong to
`dreamvm-interp`, `dreamvm-host-runtime`, and `dreamvm-native`, respectively.
