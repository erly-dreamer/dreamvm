# rizer-io-host-tokio

**Status:** anticipated (Wave 9 of the concurrency buildout)

**Layer:** 8 (depends on `rizer-node-tokio` at layer 7; ADR 0031)

**Purpose:** Async counterpart of `rizer-io-host-blocking`. `IoHost` registers a
local pid as `group_leader` and handles inbound `io_protocol` messages from
peer processes. At v0.1 `rizer-node-tokio` is Mode A (initiator-only); messages
from outbound connections (peer sending to our local pids) can arrive and are
handled.

Primary use case: logging redirect -- peer-side IO output dispatched to a
consumer-chosen sink.

---

## Scope

### In scope

- `IoHost<S: IoSink>::with_node(&Node, sink: S) -> Result<Self, IoHostError>` (async)
  -- constructs the host, allocates a local pid, subscribes an async mailbox,
  and registers the pid under the `group_leader` atom.
- `IoHost::mailbox() -> &mut AsyncMailbox` -- consumer drive-loop access.
- `IoHost::pid() -> &Pid` -- the registered group_leader pid.
- `IoHost::handle_mailbox_event(MailboxEvent, &Node) -> Result<(), IoHostError>` (async)
  -- decodes `{io_request, From, MRef, Request}`, calls the sink synchronously,
  and sends `{io_reply, MRef, ok}` back to the sender.
- `IoSink` trait: `fn handle(&mut self, req: &IoRequest)`.
- `IoRequest` enum: `PutChars { encoding, text }`, `Requests { requests }`,
  `Other(Term)`.
- `IoHostError`: `Node`, `AlreadyRegistered`.

### Out of scope

- **`get_chars` / `get_until` / `get_line`** (deferred): input-mode io requests.
  Trigger: a consumer needing interactive REPL-style IO redirect.
- **Multiple group leaders per node** (deferred): see `rizer-io-host-blocking`
  Out-of-scope for the reasoning.
- **Async `IoSink`** (deferred): the `handle` method is synchronous to avoid
  executor coupling. A future `AsyncIoSink` variant would be `async fn handle`.
  Trigger: a consumer with a slow async sink that blocks the host task.
- **`{setopts, ...}` / `{getopts, ...}`** (deferred): terminal option queries.
- **Thread ownership** (out-of-domain): the host does not own tokio tasks.

---

## Design notes

Mirrors `rizer-io-host-blocking` with `async fn with_node` and `async fn
handle_mailbox_event`. The `IoSink::handle` method is sync because logging
sinks are typically cheap synchronous operations; a future async variant
is easy to add.

---

## OTP compatibility

Same as `rizer-io-host-blocking`. The `io_protocol` wire shape is stable
since OTP R12.

---

## Benchmarks

Deferred per ADR 0015; same trigger as `rizer-io-host-blocking`.

---

## Open questions

None.
