# erly-io-host-blocking

**Status:** anticipated (Wave 9 of the concurrency buildout)

**Layer:** 8 (depends on `erly-node-blocking` at layer 7, ADR 0031; and on
`erly-io-lib` at layer 2 for OTP-faithful format/write rendering)

> **Substrate seam (ADR 0034) -- non-negotiable.** This host MUST be
> generic over the `NodeSubstrate` trait (`erly-node-substrate`), never
> bound to a concrete `erly-node-blocking` `Node`. The same host logic then serves
> `erly-node-blocking`, `erly-node-tokio`, and a bring-your-own
> cooperative scheduler (e.g. DREAM). The Node operations this host calls
> (spawn / send / monitor / link / exit / register / `reply_gen_call`
> and the driver-fed `MailboxEvent` stream) are exactly the coarse,
> non-blocking `NodeSubstrate` surface; bind to the trait, not the
> concrete type. Pre-1.0 there is no backcompat cost to doing this right
> now. See ADR 0034.

**Purpose:** `io_protocol` group-leader host for `erly-node-blocking`. `IoHost`
subscribes a local pid that decodes inbound `io_protocol` messages from peer
processes (peer-side `io:format/1,2`, `io:write/1,2`, `io:put_chars/1,2`,
`io:nl/0,1`) and dispatches each decoded request to a consumer-supplied
`IoSink`. Routing peer I/O to this host is the consumer's responsibility (set
the target processes' group leader to this pid, OTP-side); see the routing
note below.

Primary use case: logging redirect -- peer-side IO output dispatched to a
consumer-chosen sink (stderr, a structured logger, a buffer for test
assertions).

---

## Scope

### In scope

- `IoHost<S: IoSink>::with_node(&mut Node, sink: S) -> Result<Self, IoHostError>`
  -- constructs the host, allocates a local pid, subscribes a mailbox, and
  registers the pid under the `group_leader` atom.
- `IoHost::mailbox() -> &mut Mailbox` -- consumer drive-loop access.
- `IoHost::pid() -> &Pid` -- the registered group_leader pid.
- `IoHost::handle_mailbox_event(MailboxEvent, &mut Node) -> Result<(), IoHostError>`
  -- decodes `{io_request, From, MRef, Request}`, calls the sink, and sends
  `{io_reply, MRef, ok}` for supported requests or
  `{io_reply, MRef, {error, request}}` for unsupported request shapes.
- `IoSink` trait: `fn handle(&mut self, req: &IoRequest)`.
- `IoRequest` enum: `PutChars { encoding, text }`, `Requests { requests }`,
  `Other(Term)`.
- Wire encoding: charlist (list of codepoint integers) or binary; both decoded
  to Rust `String` via UTF-8 lossless conversion.
- Formatted output shape: `{put_chars, Enc, io_lib, format | fwrite, [Fmt,
  Args]}` is rendered through `erly_io_lib::format` (the full
  control-sequence set: `~c ~f ~e ~g ~s ~w ~p ~W ~P ~B ~b ~x ~X ~# ~+ ~n ~i
  ~~ ~*`, field width / precision / pad-char / left-adjust modifiers, and the
  `t` / `l` modifiers), and `{put_chars, Enc, io_lib, write, [Term]}` through
  `erly_io_lib::write`. A render failure (arg-count or type mismatch, or a
  format that is not decodable chardata) falls back to `IoRequest::Other` and a
  `{error, request}` reply.
- `{requests, [...]}` batch: decoded recursively; sink receives one `Requests`
  event. If any nested request is unsupported, the batch receives
  `{error, request}`.
- Unsupported top-level requests, including OTP 29's `{put_ansi, ...}`, are
  preserved as `IoRequest::Other(Term)`, dispatched to the sink for
  observability, and replied to with `{error, request}` so OTP can fall back
  when it has a fallback path.
- `IoHostError`: `Node`, `AlreadyRegistered`.

### Out of scope

- **`get_chars` / `get_until` / `get_line`** (deferred): input-mode io requests
  require a reply carrying the read data. Only the output path (`put_chars`) is
  implemented at v0.1. Trigger: a consumer needs interactive REPL-style IO
  redirect.
- **Multiple group leaders per node** (deferred; architecture question): OTP
  allows per-process group leaders; erly's node tracks a single `group_leader`
  registration. A consumer wanting per-pid group leaders would need the node
  to expose a `set_group_leader(pid, gl)` API. Trigger: a consumer with a
  multi-group-leader scenario files an issue.
- **Structured format-argument access** (out-of-domain): the host renders the
  formatted string via `erly_io_lib` and hands the sink the rendered text; it
  does not expose the parsed format directives or the individual argument terms
  to the sink as a structured value. A consumer wanting the raw `(Fmt, Args)`
  pair would observe it as `IoRequest::Other`.
- **Thread ownership** (out-of-domain): the host does not own or spawn threads.
- **Terminal option semantics for `{setopts, ...}` / `{getopts, ...}`**
  (deferred): terminal option queries are not implemented. The host returns
  `{error, request}` for these unsupported requests today, which is the
  honest io_protocol response for an unsupported operation. Trigger: a
  consumer needs terminal option state.

---

## Design notes

The `{io_request, From, MRef, Request}` wire shape is defined at
`stdlib/src/io.erl:1668`. The `Request` field carries the typed request; the
`MRef` is used as the reply correlation tag in `{io_reply, MRef, Reply}`
(`io.erl:1671`).

OTP routes I/O through the per-process `group_leader()` BIF -- a PCB field
read directly (`erts/emulator/beam/bif.c`: `BIF_RET(BIF_P->group_leader)`),
consulted by `io:request/_` (`io.erl`: `request(standard_io, ...) ->
request(group_leader(), ...)`). It is NOT a registered-name lookup; no OTP
code does `whereis(group_leader)`. So a process sends `io_request` here only
when its group leader IS this host's pid. The consumer arranges that on the
OTP side -- `erlang:group_leader(HostPid, TargetPid)`, or spawning the target
under a tree whose group leader is already this pid.

The host registers its pid under the `group_leader` atom purely as a DISCOVERY
convenience (a peer can fetch it via `{group_leader, ErlyNode}` / `whereis`);
the registration does not by itself route any process's I/O here.

`IoSink` is synchronous (`fn handle`, not `async fn`) to keep the blocking
host free of executor concerns. The sink may block; io replies are delayed
while it does, which is acceptable for logging-redirect.

---

## OTP compatibility

The `io_protocol` wire shape is stable since OTP R12. The `put_chars` request
shape (`{put_chars, unicode, Chars}`) is unchanged across OTP 23-29. OTP 29
adds ANSI-oriented requests such as `{put_ansi, ...}`; v0.1 does not render
ANSI directly, but replying `{error, request}` lets OTP fall back to ordinary
character output where the OTP caller implements that fallback.

---

## Benchmarks

Cold-path, "don't be embarrassing". Deferred per ADR 0015; trigger: a consumer
reporting measurable overhead from io_protocol dispatch in a high-throughput
logging scenario.

---

## Open questions

None.
