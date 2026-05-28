# erly-io-host-tokio

**Status:** anticipated (Wave 9 of the concurrency buildout)

**Layer:** 8 (depends on `erly-node-tokio` at layer 7; ADR 0031)

**Purpose:** Async counterpart of `erly-io-host-blocking`. `IoHost` registers a
local pid as `group_leader` and handles inbound `io_protocol` messages from
peer processes. Messages from connected peers to our local pids can arrive
and are handled.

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
- Chardata decoding: the 3-element `{put_chars, Encoding, Chars}` path
  accepts deep iolists (nested proper lists of integer codepoints and
  binaries), mirroring `unicode:characters_to_binary` chardata semantics.
  The 2-element backward-compat `{put_chars, Binary}` path decodes the
  binary as latin1 (each byte is a codepoint), not UTF-8, matching the
  wire encoding OTP sends when `dflag_unicode_io` is false
  (`stdlib/src/io.erl:1786-1789`).
- Formatted output shape: `{put_chars, unicode, io_lib, format | fwrite,
  Args}` is decoded when the format string is `"~s"` or `"~s~n"` with a
  single string argument. All other format strings (e.g. `~p`, `~w`,
  `~B`) and the `write` function reply `{error, request}`.
- Unsupported top-level and nested requests, including OTP 29's
  `{put_ansi, ...}`, are preserved for sink observability and replied to
  with `{error, request}`.
- `IoHost::shutdown(&Node)` (async): unregisters the `group_leader` name
  and tears down the host. Drop does NOT unregister (async-Drop
  limitation); callers must invoke `shutdown` for clean teardown.
- `IoHostError`: `Node`, `AlreadyRegistered`.

### Out of scope

- **Faithful `io_lib:format` / `io_lib:write` rendering** (deferred):
  a full control-sequence interpreter covering `~p`, `~w`, field
  width/precision, `~B`, `~t*` unicode directives, float formats, and
  depth-limited term pretty-printing for `write`. This is a substantial
  self-contained capability -- an `io_lib:format`-equivalent renderer --
  that does not exist anywhere in the workspace yet. Only `~s`/`~s~n`
  with a single string argument are rendered today; all other format
  strings and `write` reply `{error, request}`. This is the headline gap
  for logging-redirect fidelity. Trigger: when an `io_lib:format`
  renderer is built (likely its own focused module or crate).
- **`get_chars` / `get_until` / `get_line`** (deferred): input-mode io
  requests. Trigger: a consumer needing interactive REPL-style IO
  redirect.
- **Multiple group leaders per node** (deferred): see
  `erly-io-host-blocking` Out-of-scope for the reasoning.
- **Async `IoSink`** (deferred): the `handle` method is synchronous to
  avoid executor coupling. A future `AsyncIoSink` variant would be
  `async fn handle`. Trigger: a consumer with a slow async sink that
  blocks the host task.
- **Terminal option semantics for `{setopts, ...}` / `{getopts, ...}`**
  (deferred): terminal option queries are not implemented. The host
  returns `{error, request}` for these unsupported requests today.
  Trigger: a consumer needs terminal option state.
- **Thread ownership** (out-of-domain): the host does not own tokio
  tasks.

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
