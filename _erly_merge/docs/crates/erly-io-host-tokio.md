# erly-io-host-tokio

**Status:** anticipated. Thin tokio-runtime bridge over `erly-io-host-core`.
See `docs/crates/erly-io-host-core.md` for the full behaviour, scope, and
design notes.

Note: the `ready` flip will be made coherently across the host fleet in the
release-readiness pass -- not here.

**Layer:** 8 (host tier; ADR 0031). Same-layer DAG (ADR 0009): depends on
`erly-io-host-core` (8), `erly-node-tokio` (7), and `erly-node-substrate` (6).

**Dependencies:** `erly-io-host-core` (the host machinery), `erly-node-tokio`
(concrete `Node`, `AsyncMailbox`, `MailboxEvent`, `NodeError`,
`NodeSubstrateGuard`), `erly-node-substrate` (`SubstrateEvent`), `tokio`.

## What this crate is

`erly-io-host-tokio` is a thin convenience layer. It provides:

- A concrete **`IoHost<S>` type alias** over
  `erly_io_host_core::IoHost<erly_node_tokio::AsyncMailbox, S>`, hiding the
  mailbox type parameter from consumers.
- An async **`handle_mailbox_event`** free function that maps
  `MailboxEvent::Message(t)` -> `SubstrateEvent::Message(t)` and dispatches
  via `node.substrate().await`.

All host logic (protocol decoding, reply construction, `IoSink` dispatch) lives
in `erly-io-host-core`. This crate is glue only.

## Asymmetry vs the blocking bridge

`erly-node-blocking` surfaces inbound `'$gen_call'` messages as structured
`MailboxEvent::GenCall` variants. `erly-node-tokio` does NOT: its `MailboxEvent`
has no `GenCall` variant. However, the io_protocol
(`{io_request, From, MRef, Request}`) is a **plain `!` message**, not a
`'$gen_call'`, so this asymmetry is irrelevant here. Both bridges route
inbound messages through `SubstrateEvent::Message` identically. No
`decode_gen_call` step is needed (unlike `erly-code-host-tokio`).

## Public surface

```rust
// Type alias (hides the mailbox type parameter)
pub type IoHost<S> = erly_io_host_core::IoHost<erly_node_tokio::AsyncMailbox, S>;

// Re-exports from erly-io-host-core
pub use erly_io_host_core::{IoHostError, IoRequest, IoSink};

// Async drive-loop helper
pub async fn handle_mailbox_event<S: IoSink>(
    host: &mut IoHost<S>,
    node: &Node,
    event: MailboxEvent,
) -> Result<(), IoHostError<NodeError>>;
```

## Drive-loop sketch

```ignore
use erly_io_host_tokio::{IoHost, IoRequest, IoSink, handle_mailbox_event};
use erly_node_tokio::{Node, NodeConfig};

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
struct StderrSink;
impl IoSink for StderrSink {
    fn handle(&mut self, req: &IoRequest) {
        if let IoRequest::PutChars { text, .. } = req {
            eprint!("{text}");
        }
    }
}

let node = Node::new(config)?;
let mut io = {
    let mut sub = node.substrate().await;
    IoHost::with_substrate(&mut sub, StderrSink)?
}; // guard dropped; host persists as IoHost<AsyncMailbox, StderrSink>

loop {
    let event = io.mailbox().recv().await.expect("mailbox alive");
    handle_mailbox_event(&mut io, &node, event).await?;
}
# Ok(())
# }
```

## Shutdown

`Drop` does **not** unregister the `group_leader` name -- async teardown is
not possible in `Drop`. Call `IoHost::shutdown(&mut sub)` explicitly
(using `node.substrate().await`) before dropping if the node will be reused
or another `IoHost` will be started on the same node.

## OTP routing note

Same as `erly-io-host-blocking`. See `docs/crates/erly-io-host-core.md` for
the full routing contract.

---

## Scope

### In scope

All functionality in `docs/crates/erly-io-host-core.md`. This crate adds
only the concrete type alias, the async `handle_mailbox_event` bridge helper,
and the `erly-node-tokio` wiring.

### Out of scope

Same as `docs/crates/erly-io-host-core.md`.

---

## Benchmarks

Deferred per ADR 0015. Same trigger and budget as `erly-io-host-core`.

---

## Open questions

None.
