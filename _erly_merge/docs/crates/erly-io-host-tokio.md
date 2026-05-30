# erly-io-host-tokio

**Status:** anticipated (Wave 9 of the concurrency buildout)

**Layer:** 8 (depends on `erly-node-tokio` at layer 7, ADR 0031; and on
`erly-io-lib` at layer 2 for OTP-faithful format/write rendering)

> **Substrate seam (ADR 0034) -- non-negotiable.** This host MUST be
> generic over the `NodeSubstrate` trait (`erly-node-substrate`), never
> bound to a concrete `erly-node-tokio` `Node`. The same host logic then serves
> `erly-node-blocking`, `erly-node-tokio`, and a bring-your-own
> cooperative scheduler (e.g. DREAM). The Node operations this host calls
> (spawn / send / monitor / link / exit / register / `reply_gen_call`
> and the driver-fed `MailboxEvent` stream) are exactly the coarse,
> non-blocking `NodeSubstrate` surface; bind to the trait, not the
> concrete type. Pre-1.0 there is no backcompat cost to doing this right
> now. See ADR 0034.

**Purpose:** Async counterpart of `erly-io-host-blocking`. `IoHost` registers a
local pid under the `group_leader` atom (a discovery convenience so peers can
locate the host pid via `whereis`) and handles inbound `io_protocol` messages
from peer processes whose `group_leader()` BIF field has been set to this
pid. The registration alone does not route any process's I/O here; the
consumer must point target processes' group leader at the host pid on the OTP
side (e.g. `erlang:group_leader/2`).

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
- Formatted output shape: `{put_chars, Enc, io_lib, format | fwrite, [Fmt,
  Args]}` is rendered through `erly_io_lib::format` (the full
  control-sequence set: `~c ~f ~e ~g ~s ~w ~p ~W ~P ~B ~b ~x ~X ~# ~+ ~n ~i
  ~~ ~*`, field width / precision / pad-char / left-adjust modifiers, and the
  `t` / `l` modifiers), and `{put_chars, Enc, io_lib, write, [Term]}` through
  `erly_io_lib::write`. A render failure (arg-count or type mismatch, or a
  format that is not decodable chardata) falls back to `IoRequest::Other` and a
  `{error, request}` reply.
- Unsupported top-level and nested requests, including OTP 29's
  `{put_ansi, ...}`, are preserved for sink observability and replied to
  with `{error, request}`.
- `IoHost::shutdown(&Node)` (async): unregisters the `group_leader` name
  and tears down the host. Drop does NOT unregister (async-Drop
  limitation); callers must invoke `shutdown` for clean teardown.
- `IoHostError`: `Node`, `AlreadyRegistered`.

### Out of scope

- **Faithful `io_lib:format` / `io_lib:write` rendering** (implemented):
  the full control-sequence interpreter is provided by `erly-io-lib` and
  wired into the `{put_chars, _, io_lib, format | fwrite | write, _}` path.
  Supported: `~c ~f ~e ~g ~s ~w ~p ~W ~P ~B ~b ~x ~X ~# ~+ ~n ~i ~~ ~*` with
  field-width / precision / pad-char / left-adjust modifiers and the `t` / `l`
  modifiers, plus `io_lib:write/1`. The single-line `~p`/`~P` pretty form is
  faithful; the `~p`/`~P` multi-line column-breaking layout and `chars_limit`
  soft truncation remain deferred in `erly-io-lib` itself (see
  `docs/crates/erly-io-lib.md`), not in this host.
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
