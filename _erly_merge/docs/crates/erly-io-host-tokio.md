# erly-io-host-tokio

**Status:** anticipated (Wave 9 of the concurrency buildout)

**Layer:** 8 (depends on `erly-node-tokio` at layer 7; ADR 0031)

**Purpose:** Async counterpart of `erly-io-host-blocking`. `IoHost` registers a
local pid as `group_leader` and handles inbound `io_protocol` messages from
peer processes. At v0.1 `erly-node-tokio` is Mode A (initiator-only); messages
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
  and sends `{io_reply, MRef, ok}` for supported requests or
  `{io_reply, MRef, {error, request}}` for unsupported request shapes.
- `IoSink` trait: `fn handle(&mut self, req: &IoRequest)`.
- `IoRequest` enum: `PutChars { encoding, text }`, `Requests { requests }`,
  `Other(Term)`.
- Formatted output shape: `{put_chars, unicode, io_lib, format | fwrite |
  write, Args}` is treated as supported output. The host preserves the
  supported reply semantics and provides a best-effort rendered string for the
  sink.
- Unsupported top-level and nested requests, including OTP 29's
  `{put_ansi, ...}`, are preserved for sink observability and replied to with
  `{error, request}`.
- `IoHostError`: `Node`, `AlreadyRegistered`.

### Out of scope

- **`get_chars` / `get_until` / `get_line`** (deferred): input-mode io requests.
  Trigger: a consumer needing interactive REPL-style IO redirect.
- **Multiple group leaders per node** (deferred): see `erly-io-host-blocking`
  Out-of-scope for the reasoning.
- **Async `IoSink`** (deferred): the `handle` method is synchronous to avoid
  executor coupling. A future `AsyncIoSink` variant would be `async fn handle`.
  Trigger: a consumer with a slow async sink that blocks the host task.
- **Terminal option semantics for `{setopts, ...}` / `{getopts, ...}`**
  (deferred): terminal option queries are not implemented. The host returns
  `{error, request}` for these unsupported requests today. Trigger: a consumer
  needs terminal option state.
- **Thread ownership** (out-of-domain): the host does not own tokio tasks.

---

## Design notes

Mirrors `erly-io-host-blocking` with `async fn with_node` and `async fn
handle_mailbox_event`. The `IoSink::handle` method is sync because logging
sinks are typically cheap synchronous operations; a future async variant
is easy to add.

---

## OTP compatibility

Same as `erly-io-host-blocking`. The `io_protocol` wire shape is stable
since OTP R12. OTP 29 ANSI-oriented requests are handled by the same
unsupported-request fallback as the blocking crate.

---

## Benchmarks

Deferred per ADR 0015; same trigger as `erly-io-host-blocking`.

---

## Open questions

None.
