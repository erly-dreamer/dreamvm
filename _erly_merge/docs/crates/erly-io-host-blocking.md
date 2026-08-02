# erly-io-host-blocking

Status: ready
Release: v0.1
Layer: 8 (host tier; ADR 0031). Same-layer DAG (ADR 0009): depends on
`erly-io-host-core` (8) and `erly-node-blocking` (7); also depends on
`erly-node-substrate` (6) for `SubstrateEvent`.

**Dependencies:** `erly-io-host-core` (the host machinery), `erly-node-blocking`
(concrete `Node`, `Mailbox`, `MailboxEvent`, `NodeError`),
`erly-node-substrate` (`SubstrateEvent`).

## What this crate is

`erly-io-host-blocking` is a thin convenience layer. It provides:

- A concrete **`IoHost<S>` type alias** over
  `erly_io_host_core::IoHost<erly_node_blocking::Mailbox, S>`, hiding the
  mailbox type parameter from callers.
- A **`handle_mailbox_event`** free function that converts a blocking
  `MailboxEvent` into a `SubstrateEvent` (via the existing `From<MailboxEvent>`
  impl in `erly-node-blocking`) and dispatches to `IoHost::handle_event`.

All host logic (protocol decoding, reply construction, `IoSink` dispatch) lives
in `erly-io-host-core`. This crate is glue only.

## Public surface

```rust
// Type alias (hides the mailbox type parameter)
pub type IoHost<S> = erly_io_host_core::IoHost<erly_node_blocking::Mailbox, S>;

// Methods available through the alias
impl<S: IoSink> IoHost<S> {
    pub fn with_substrate(node: &mut Node, sink: S) -> Result<Self, IoHostError<NodeError>>;
    pub fn shutdown(self, node: &mut Node) -> Result<(), IoHostError<NodeError>>;
    pub fn pid(&self) -> &Pid;
    pub fn mailbox(&mut self) -> &mut Mailbox;
    pub fn handle_event(
        &mut self,
        node: &mut Node,
        event: SubstrateEvent,
    ) -> Result<(), IoHostError<NodeError>>;
}

// Re-exports from erly-io-host-core
pub use erly_io_host_core::{IoHostError, IoRequest, IoSink};

// Blocking drive-loop helper
pub fn handle_mailbox_event<S: IoSink>(
    host: &mut IoHost<S>,
    node: &mut Node,
    event: MailboxEvent,
) -> Result<(), IoHostError<NodeError>>;
```

## Drive-loop sketch

```ignore
use erly_io_host_blocking::{IoHost, IoRequest, IoSink, handle_mailbox_event};
use erly_node_blocking::{Node, NodeConfig};

struct StderrSink;
impl IoSink for StderrSink {
    fn handle(&mut self, req: &IoRequest) {
        if let IoRequest::PutChars { text, .. } = req {
            eprint!("{text}");
        }
    }
}

let mut node = Node::start_no_epmd(config)?;
let mut io = IoHost::with_substrate(&mut node, StderrSink)?;

loop {
    let _ = node.poll(timeout);
    while let Ok(Some(ev)) = io.mailbox().try_recv() {
        handle_mailbox_event(&mut io, &mut node, ev)?;
    }
}
```

## OTP routing note

OTP routes I/O through the per-process `group_leader()` BIF (not a registered
name lookup). The `group_leader` atom registration is a DISCOVERY convenience
only. The caller must point target processes' group leader at
`io.pid()` on the OTP side (e.g. `erlang:group_leader/2`). See
`docs/crates/erly-io-host-core.md` for the full routing contract.

## `handle_node_event` driver helper

This crate does not expose a `handle_node_event` helper (unlike the pg-host
and erpc-host bridges): the io host has no peer-lifecycle behaviour. Node
events (`PeerConnected` / `PeerDisconnected`) do not need to be routed into
the io host; only `{io_request, ...}` plain messages matter, and those arrive
on the host's own mailbox.

---

## Scope

### In scope

All functionality in `docs/crates/erly-io-host-core.md`. This crate adds
only the concrete type alias, the `handle_mailbox_event` bridge helper, and
the `erly-node-blocking` wiring.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Mailbox`, `MailboxEvent`, `Node`, `NodeError` (from
  `erly-node-blocking`) -- the node, mailbox and event types this bridge's
  public functions take and return.

## Out of scope

### Out of domain

Everything in `erly-io-host-core`'s Out of domain section applies here.

### Deferred (with engineering reason)

Same deferred items as `erly-io-host-core.md`.

---

## Definition of done

v0.1 ships:

- **`IoHost<S>` type alias** bound to `erly_node_blocking::Mailbox`.
- **`handle_mailbox_event`**: lifts `MailboxEvent` -> `SubstrateEvent` and
  dispatches.
- **Re-exports**: `IoHostError`, `IoRequest`, `IoSink` from `erly-io-host-core`.
- **Unit tests** in `tests/io_host.rs`: all request shapes, nested-batch order
  and exact inner failure propagation, atom/binary format terms, split-leaf
  UTF-8, deep iolists, latin1, and shutdown/re-registration against a real
  `erly-node-blocking` `Node`.
- **Real-OTP integration test** in `tests/realotp.rs`: OTP node issues
  `io_request` via the gleader-RPC mechanism; sink text asserted.

## Performance budget

Inherits `erly-io-host-core`'s budget; "don't be embarrassing" framing per
ADR 0015 (deferred-with-trigger: measurable overhead in a high-throughput
logging scenario).

## Runtime stance

Blocking-runtime bridge over `erly-io-host-core`. Drive-loop on the caller's
blocking thread.

## Test strategy

- **Unit tests** (`tests/io_host.rs`, 25 tests): request shapes, nested-batch
  ordering and failure propagation, atom/binary format terms, split-leaf UTF-8,
  deep iolists, latin1, shutdown/re-registration via a real
  `erly-node-blocking` `Node`.
- **Real-OTP differential** (`tests/realotp.rs`, 1 test): real OTP peer
  issues `io_request` via `io_ansi:fwrite` (OTP-29-gated gleader-RPC);
  sink text asserted. ADR-0036 "owns" posture -- see
  `erly-io-host-core.md` Test strategy for the full rationale.

## Open questions

None beyond those tracked in `erly-io-host-core.md`.
