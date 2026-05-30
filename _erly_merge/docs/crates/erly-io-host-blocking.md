# erly-io-host-blocking

**Status:** anticipated. Thin blocking-runtime bridge over
`erly-io-host-core`. See `docs/crates/erly-io-host-core.md` for the full
behaviour, scope, and design notes.

Note: the `ready` flip will be made coherently across the host fleet in the
release-readiness pass -- not here.

**Layer:** 8 (host tier; ADR 0031). Same-layer DAG (ADR 0009): depends on
`erly-io-host-core` (8) and `erly-node-blocking` (7); also depends on
`erly-node-substrate` (6) for `SubstrateEvent`.

**Dependencies:** `erly-io-host-core` (the host machinery), `erly-node-blocking`
(concrete `Node`, `Mailbox`, `MailboxEvent`, `NodeError`),
`erly-node-substrate` (`SubstrateEvent`).

## What this crate is

`erly-io-host-blocking` is a thin convenience layer. It provides:

- A concrete **`IoHost<S>` type alias** over
  `erly_io_host_core::IoHost<erly_node_blocking::Mailbox, S>`, hiding the
  mailbox type parameter from consumers.
- A **`handle_mailbox_event`** free function that converts a blocking
  `MailboxEvent` into a `SubstrateEvent` (via the existing `From<MailboxEvent>`
  impl in `erly-node-blocking`) and dispatches to `IoHost::handle_event`.

All host logic (protocol decoding, reply construction, `IoSink` dispatch) lives
in `erly-io-host-core`. This crate is glue only.

## Public surface

```rust
// Type alias (hides the mailbox type parameter)
pub type IoHost<S> = erly_io_host_core::IoHost<erly_node_blocking::Mailbox, S>;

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
only. The consumer must point target processes' group leader at
`io.pid()` on the OTP side (e.g. `erlang:group_leader/2`). See
`docs/crates/erly-io-host-core.md` for the full routing contract.

---

## Scope

### In scope

All functionality in `docs/crates/erly-io-host-core.md`. This crate adds
only the concrete type alias, the `handle_mailbox_event` bridge helper, and
the `erly-node-blocking` wiring.

### Out of scope

Same as `docs/crates/erly-io-host-core.md`.

---

## Benchmarks

Deferred per ADR 0015. Same trigger and budget as `erly-io-host-core`.

---

## Open questions

None.
