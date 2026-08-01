# erly-file-host-tokio

Status: ready
Release: v0.1
Layer: 8 (host tier; ADR 0031). Same-layer DAG (ADR 0009): depends on
`erly-file-host-core` (8), `erly-node-tokio` (7), and
`erly-node-substrate` (6).

**Dependencies:** `erly-file-host-core` (host semantics and the split
execution seam), `erly-node-tokio` (`Node`, `AsyncMailbox`, and
`MailboxEvent`), `erly-node-substrate` (`SubstrateEvent`), `erly-symbols`
(`Pid`).

## What this crate is

`erly-file-host-tokio` lets a Tokio-driven Rust node answer BEAM
`file_server_2` requests without running synchronous filesystem calls on a
Tokio worker or holding the node substrate mutex over disk I/O. It provides:

- a concrete **`FileHost` wrapper** around
  `erly_file_host_core::FileHost<erly_node_tokio::AsyncMailbox>`;
- async **`handle_mailbox_event`**, which prepares a request, executes its
  filesystem work on Tokio's blocking pool, and briefly reacquires the node
  substrate to update host state and send the reply;
- **`TokioFileHostError`**, which distinguishes a core/substrate failure from
  failure of the blocking task; and
- re-exports of `FileHostConfig`, `FileHostError`, and `FileRoot`.

The core crate remains the authority for request shapes, path policy,
filesystem semantics, reply encoding, and the streaming-device state machine.

## Smallest useful example

```rust
let mut host = {
    let mut substrate = node.substrate().await;
    FileHost::with_substrate(&mut substrate, root, config)?
};

while let Ok(event) = host.mailbox().recv().await {
    handle_mailbox_event(&mut host, &node, event).await?;
}
```

Construction holds a `NodeSubstrateGuard` only long enough to spawn and
register `file_server_2`; the host owns its async mailbox after the guard is
dropped.

## Execution, ordering, and cancellation

`handle_mailbox_event` uses the core's three-step seam:

1. **Prepare** decodes and owns the request while no filesystem operation is
   running.
2. **Execute** performs synchronous `std::fs` work in `spawn_blocking`. This
   step cannot access the node substrate.
3. **Complete** briefly acquires the node substrate to install any newly
   opened device state and reply to the caller.

The wrapper retains at most one `Running` or `Ready` operation. Combined with
the mutable drive API, that preserves the request order of OTP's single
`file_server_2` gen_server: a later request cannot pass an earlier one.
Unrelated node operations can acquire the substrate while disk I/O is
stalled.

Dropping the future returned by `handle_mailbox_event` cannot cancel an OS
filesystem call already running on Tokio's blocking pool. The operation
therefore remains owned by `FileHost`. The next drive call finishes and
completes it before preparing a later event. Cancellation while waiting for
the substrate similarly retains the completed result for the next call.

`TokioFileHostError::Host` reports a core/substrate completion failure.
`TokioFileHostError::BlockingTask` reports that Tokio could not complete the
worker task. Ordinary filesystem errors remain BEAM reply values such as
`{error, enoent}`; they are not Rust errors from the drive helper.

## Relationship to the blocking bridge

Both runtime bridges use the same core semantics and lift a node
`MailboxEvent` to `SubstrateEvent`. The blocking bridge composes prepare,
execute, and complete synchronously. The Tokio bridge offloads only execute,
because `std::fs` is blocking, then completes under the transient
`NodeSubstrateGuard`.

Both node implementations pre-decode inbound `'$gen_call'` wire messages into
`MailboxEvent::GenCall` for subscribed pids. Non-gen_call events are ignored,
matching OTP's `gen_server` default clause.

## Reply path

`reply_gen_call` on `erly-node-tokio` routes through the distribution peer
sender. A local caller pid with no peer connection does not receive that
reply; a real OTP peer does. Core round-trip tests cover the exact reply term,
while this crate's integration tests cover the Tokio scheduling and dispatch
boundary.

## Streaming-device boundary

This bridge currently drives only the registered `file_server_2` mailbox. A
successful `{open, ...}` request creates a `file_io_server` device pid and
mailbox in the core, but this public wrapper does not expose its inner core or
a device-event drive method. Streaming `file:open` device driving is therefore
not yet available through `erly_file_host_tokio::FileHost`. A caller that needs
it today must compose `erly_file_host_core::FileHost` directly, drain the
device mailbox, and call its `handle_device_event`.

The wrapper intentionally does not expose a synchronous device-event shortcut:
device operations also perform filesystem I/O and would recreate the Tokio
worker-blocking problem fixed for `file_server_2`. A Tokio-native device drive
path is a bridge-tier follow-on when an `erly-node-tokio` caller needs
streaming files. BYO-substrate runtimes can already drive the core device path
according to their own scheduling model.

## Definition of done

v0.1 ships:

- a concrete `FileHost` wrapper bound to `AsyncMailbox`;
- blocking-pool execution with no node substrate lock held over filesystem
  I/O;
- one retained in-flight operation per host, including cancellation-safe FIFO
  completion;
- `TokioFileHostError` plus the core configuration/error/root re-exports;
- registration, dispatch, filesystem-error, non-gen_call, ordering,
  cancellation, and stalled-I/O concurrency tests against a real
  `erly-node-tokio::Node`; and
- explicit documentation of the still-undriven streaming-device boundary.

## Test strategy

The integration suite drives a real `Node::start_no_epmd` node and covers:

- construction and double-registration failure;
- successful and missing-file reads, `list_dir`, and `get_cwd`;
- raw-message ignore and local named-message routing;
- ordered writes; and
- on Unix, a stalled FIFO read while an unrelated substrate operation
  continues promptly.

A Unix-only unit test polls and drops an in-progress FIFO request, then proves
that the next drive call completes the retained operation first. Core tests
remain responsible for OTP request/reply semantics; no live OTP peer is needed
for this runtime seam.

## Performance budget

Synchronous filesystem calls must never run on a Tokio worker and must never
hold the node substrate mutex. The wrapper admits at most one filesystem task
per host, bounding per-host blocking-pool work and preserving mailbox order.
Request preparation shares the configured `FileRoot` through `Arc`, avoiding
a full root-path clone per request.

## Runtime stance

Tokio. Filesystem execution uses `spawn_blocking`; host state and replies use
the node substrate only after execution completes.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `NodeSubstrate` (from `erly-node-substrate`) -- the substrate trait and
  event types this crate's public methods are generic over.
- `AsyncMailbox`, `MailboxEvent`, `Node`, `NodeError` (from
  `erly-node-tokio`) -- the node, mailbox and event types this bridge's
  public functions take and return.
- `Atom`, `MonitorTarget`, `Pid`, `Ref` (from `erly-symbols`) -- the identity
  types this crate's public signatures take and return, plus the identity
  half of the substrate vocabulary below.
- `GenCallEnvelope`, `LinkTarget`, `SendTarget`, `SpawnOptions`,
  `SpawnResponse`, `TimerError` (from `erly-node-substrate`) -- the
  vocabulary `NodeSubstrate`'s own methods speak in. The trait is
  re-exported here as an *authoring* surface -- a bring-your-own-runtime
  caller writes `impl NodeSubstrate for MyNode` against this root -- so an
  implementor has to be able to spell every one of them.
- `Term` (from `erly-file-host-core`, which re-exports `erly-etf`'s) -- the
  payload half of the same vocabulary. Routed through the `-core` sibling
  because `erly-etf` is a dev-dependency here, not a runtime one.

## Out of scope

Everything in `erly-file-host-core`'s Out of domain section applies here.
Additionally, the Tokio drive loop for streaming device mailboxes is a
bridge-tier follow-on described above, not part of the current wrapper.

## Open questions

None.
