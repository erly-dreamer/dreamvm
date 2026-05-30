# erly-io-host-core

**Status:** anticipated. The runtime-neutral, substrate-generic core of the
`erly-io-host` family: an io_protocol group-leader host that decodes inbound
`{io_request, From, MRef, Request}` messages and dispatches them to a
consumer-supplied `IoSink` over any `NodeSubstrate`.

Note: the `ready` flip will be made coherently across the host fleet in the
release-readiness pass -- not here.

**Layer:** 8 (host tier; ADR 0031). Generic over `NodeSubstrate` (layer 6,
ADR 0034); depends additionally on `erly-symbols` (layer 1), `erly-etf`
(layer 2), and `erly-io-lib` (layer 2). **Never bound to a concrete `erly-node`.**

**Dependencies:** `erly-node-substrate` (the `NodeSubstrate` seam -- this host
is generic over the substrate, never bound to a concrete `erly-node`; ADR
0034), `erly-symbols` (`Atom`, `Pid`, `Ref`), `erly-etf` (`Term`: mailbox event
payloads, chardata decoding), `erly-io-lib` (io_lib:format / io_lib:write
rendering for the MFA `put_chars` shape). `thiserror` for the error derive.

## Why a `-core` crate (the family split)

The `erly-io-host` family ships as **three** crates, not the usual two:

- `erly-io-host-core` (this crate) -- runtime-neutral host logic, generic over
  any `NodeSubstrate`. No dependency on `erly-node-blocking` or
  `erly-node-tokio`. BYO-substrate runtimes (DREAM) consume this directly.
- `erly-io-host-blocking` -- thin blocking-runtime bridge. A `IoHost<S>` type
  alias over `IoHost<erly_node_blocking::Mailbox, S>` and a
  `handle_mailbox_event` free function.
- `erly-io-host-tokio` -- thin tokio-runtime bridge. Same shape, async.

The three-crate split mirrors `erly-code-host`, `erly-pg-host`, and
`erly-file-host` (ADR 0031, ADR 0034). The io host carries no divergent
dispatch between runtimes (like code-host -- no gen_call handling needed, no
peer lifecycle: just plain message decode + send). The -core holds all the
protocol logic; the bridges are glue only.

## Public surface

- `IoHost<M, S>` -- the group-leader host, generic over mailbox type `M` and
  sink type `S: IoSink`.
  - `with_substrate<Sub>(&mut Sub, sink: S) -> Result<Self, IoHostError<Sub::Error>>`
    -- allocate a pid, subscribe a mailbox, register as `group_leader`.
  - `shutdown<Sub>(&mut Sub) -> Result<(), IoHostError<Sub::Error>>`
    -- unregister `group_leader`, tear down the host. Async runtimes must call
    this explicitly (async-Drop limitation).
  - `pid() -> &Pid` -- the registered group_leader pid.
  - `mailbox() -> &mut M` -- the consumer drive loop reads this.
  - `handle_event<Sub>(&mut Sub, SubstrateEvent) -> Result<(), IoHostError<Sub::Error>>`
    -- route one event. Acts on `SubstrateEvent::Message` shaped as
    `{io_request, ...}`; silently ignores everything else.
- `IoSink` trait -- `fn handle(&mut self, req: &IoRequest)`.
- `IoRequest` enum -- `PutChars { encoding, text }`, `Requests { requests }`,
  `Other(Term)`.
- `IoHostError<E>` -- `Substrate(E)`, `AlreadyRegistered`.

## Wire protocol

Inbound: `{io_request, FromPid, MRef, Request}` -- a plain `!` message.
This is NOT a `'$gen_call'`; the tokio bridge does not need `decode_gen_call`.

Outbound reply: `{io_reply, MRef, ok | {error, request}}`

Reference: `stdlib/src/io.erl:1668-1671` (`execute_request`).

## Chardata decoding

- 3-element `{put_chars, Encoding, Chars}`: accepts deep iolists (nested proper
  lists of integer codepoints and binaries), mirroring
  `unicode:characters_to_binary` chardata semantics. Binary leaves are decoded
  as UTF-8.
- 2-element `{put_chars, Chars}` (backward compat): decodes the binary as
  latin1 (each byte is a codepoint), not UTF-8, matching the wire encoding OTP
  sends when `dflag_unicode_io` is false (`stdlib/src/io.erl:1786-1789`).
- MFA form `{put_chars, Enc, io_lib, format | fwrite, [Fmt, Args]}`: rendered
  via `erly_io_lib::format` (the full control-sequence set).
- MFA form `{put_chars, Enc, io_lib, write, [Term]}`: rendered via
  `erly_io_lib::write`.

## Why parameterized by mailbox type `M`, not substrate `S`

The host owns a registered named pid (`group_leader`) and must hold that pid's
mailbox to receive inbound events. Parameterizing by `S: NodeSubstrate`
directly would store `S::Mailbox` in the host struct -- which breaks the tokio
runtime: `erly-node-tokio` implements `NodeSubstrate` on a **transient**
`NodeSubstrateGuard<'a>` (a lock guard re-acquired per drive iteration), so a
host parameterized by the guard would be bound to a single lock acquisition's
lifetime and could never persist across iterations.

Parameterizing by the mailbox type `M` (which carries no lifetime: `Mailbox`
for blocking, `AsyncMailbox` for tokio, `()` for a foreign stub) keeps the
host long-lived while the substrate-touching methods stay generic over any
`S: NodeSubstrate<Mailbox = M>` acquired transiently at call time. This is
the pattern every mailbox-owning substrate-generic host must use; see
`erly_code_host_core::CodeHost`'s doc comment for the canonical explanation.

---

## Scope

### In scope

- The full public surface listed above.
- Chardata decoding for all OTP-standard `put_chars` shapes (3-element unicode,
  2-element legacy latin1, MFA via io_lib:format / fwrite / write).
- `IoRequest::Other(Term)` for unrecognised request shapes: preserved for sink
  observability, replied with `{error, request}`.
- `{requests, [...]}` batch: decoded recursively; sink receives one `Requests`
  event.

### Out of scope

- **`get_chars` / `get_until` / `get_line`** (deferred): input-mode io requests.
  Trigger: a consumer needs interactive REPL-style IO redirect.
- **Async IoSink** (deferred): `IoSink::handle` is synchronous to avoid
  executor coupling. A future `AsyncIoSink` variant would be `async fn handle`.
  Trigger: a consumer with a slow async sink that blocks the host task.
- **Multiple group leaders per node** (deferred; architecture question).
- **Structured format-argument access** (out-of-domain).
- **Thread / task ownership** (out-of-domain): the host drives no threads.
- **Terminal option semantics for `{setopts, ...}` / `{getopts, ...}`**
  (deferred): unsupported requests receive `{error, request}`.

---

## Design notes

OTP routes I/O through the per-process `group_leader()` BIF -- a PCB field
read directly (`erts/emulator/beam/bif.c`: `BIF_RET(BIF_P->group_leader)`).
The `group_leader` atom registration is a DISCOVERY convenience (a peer can
fetch the pid via `{group_leader, ErlyNode}` / `whereis`); the registration
does not by itself route any process's I/O here. The consumer must point
target processes' group leader at this pid on the OTP side
(e.g. `erlang:group_leader/2`).

---

## OTP compatibility

The `io_protocol` wire shape is stable since OTP R12. OTP 29 adds ANSI-oriented
requests (`{put_ansi, ...}`); v0.1 does not render ANSI directly but replies
`{error, request}`, allowing OTP to fall back to ordinary character output.

---

## Benchmarks

Cold-path, "don't be embarrassing". Deferred per ADR 0015; trigger: a consumer
reporting measurable overhead from io_protocol dispatch in a high-throughput
logging scenario.

---

## Open questions

None.
