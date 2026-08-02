# erly-io-host-tokio

Status: ready
Release: v0.1
Layer: 8 (host tier; ADR 0031). Same-layer DAG (ADR 0009): depends on
`erly-io-host-core` (8), `erly-node-tokio` (7), and `erly-node-substrate` (6).

**Dependencies:** `erly-io-host-core` (the host machinery), `erly-node-tokio`
(concrete `Node`, `AsyncMailbox`, `MailboxEvent`, `NodeError`,
`NodeSubstrateGuard`), `erly-node-substrate` (`SubstrateEvent`), `tokio`.

## What this crate is

`erly-io-host-tokio` is a thin convenience layer. It provides:

- A concrete **`IoHost<S>` type alias** over
  `erly_io_host_core::IoHost<erly_node_tokio::AsyncMailbox, S>`, hiding the
  mailbox type parameter from callers.
- An async **`handle_mailbox_event`** free function that maps
  `MailboxEvent::Message(t)` -> `SubstrateEvent::Message(t)` and dispatches
  via `node.substrate().await`.

All host logic (protocol decoding, reply construction, `IoSink` dispatch) lives
in `erly-io-host-core`. This crate is glue only.

## Inbound delivery

The io protocol (`{io_request, From, ReplyAs, Request}`) is a plain `!`
message, not a `'$gen_call'`. Both node substrates route it via
`SubstrateEvent::Message` identically; no `decode_gen_call` bridge
step is needed (unlike `erly-code-host-tokio`).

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

## `handle_node_event` driver helper

This crate does not expose a `handle_node_event` helper: the io host has no
peer-lifecycle behaviour. Node events (`PeerConnected` / `PeerDisconnected`)
do not need to be routed into the io host; only `{io_request, ...}` plain
messages matter, and those arrive on the host's own mailbox. This matches the
blocking bridge; both bridges are purely mailbox-driven.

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

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `AsyncMailbox`, `MailboxEvent`, `Node`, `NodeError` (from
  `erly-node-tokio`) -- the node, mailbox and event types this bridge's
  public functions take and return.

## Out of scope

### Out of domain

Everything in `erly-io-host-core`'s Out of domain section applies here.

### Deferred (with engineering reason)

Same deferred items as `erly-io-host-core.md`.

---

## Definition of done

v0.1 ships:

- **`IoHost<S>` type alias** bound to `erly_node_tokio::AsyncMailbox`.
- **`handle_mailbox_event`**: maps `MailboxEvent::Message(t)` ->
  `SubstrateEvent::Message(t)`, acquires `NodeSubstrateGuard`, dispatches; all
  other event types ignored.
- **Re-exports**: `IoHostError`, `IoRequest`, `IoSink` from `erly-io-host-core`.
- **Unit tests** in `tests/io_host.rs`: all request shapes, atom/binary format
  terms, split-leaf UTF-8, deep iolists, latin1, shutdown/re-registration
  against a real `erly-node-tokio` `Node`.
- **Real-OTP integration test** in `tests/realotp.rs`: OTP node issues
  `io_request` via the gleader-RPC mechanism; sink text asserted. ADR-0036
  "owns" posture.

## Performance budget

Inherits `erly-io-host-core`'s budget; "don't be embarrassing" framing per
ADR 0015 (deferred-with-trigger: measurable overhead in a high-throughput
logging scenario).

## Runtime stance

Tokio-runtime bridge over `erly-io-host-core`. Drive-loop on the caller's
tokio task.

## Test strategy

- **Unit tests** (`tests/io_host.rs`, 21 tests): request shapes, atom/binary
  format terms, split-leaf UTF-8, deep iolists, latin1,
  shutdown/re-registration via a real
  `erly-node-tokio` `Node`.
- **Real-OTP differential** (`tests/realotp.rs`, 1 test): real OTP peer
  issues `io_request` via `io:format/2` with the Rust io host as
  group-leader (gleader-RPC mechanism, stable across the full supported
  OTP range). The sink text is asserted. ADR-0036 "owns" posture -- see
  `erly-io-host-core.md` Test strategy for the full rationale.
- A companion `erly_erldist_blocking::DistConnection` drives the RPC
  control path; the tokio `Node` drives the io_request receipt and io_reply
  routing. The two-thread `#[tokio::test]` runtime ensures the blocking
  `conn.poll` on one thread does not stall the async io_reply flush on the
  other.

## Open questions

None beyond those tracked in `erly-io-host-core.md`.
