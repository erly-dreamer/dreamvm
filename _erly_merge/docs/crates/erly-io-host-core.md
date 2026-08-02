# erly-io-host-core

Status: ready
Release: v0.1
Layer: 8 (host tier; ADR 0031). Generic over `NodeSubstrate` (layer 6,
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
  `erly-node-tokio`. BYO-substrate runtimes  consume this directly.
- `erly-io-host-blocking` -- thin blocking-runtime bridge. A `IoHost<S>` type
  alias over `IoHost<erly_node_blocking::Mailbox, S>` and a
  `handle_mailbox_event` free function.
- `erly-io-host-tokio` -- thin tokio-runtime bridge. Same shape, async.

The three-crate split mirrors `erly-code-host`, `erly-pg-host`, and
`erly-file-host` (ADR 0031, ADR 0034). The io host carries no divergent
dispatch between runtimes (like code-host -- no gen_call handling needed, no
peer lifecycle: just plain message decode + send). The -core holds all the
protocol logic; the bridges are glue only.

## What this crate is

`erly-io-host-core` is the runtime-neutral, substrate-generic core of the
`erly-io-host` family: an io_protocol group-leader host that decodes inbound
`{io_request, From, ReplyAs, Request}` messages and dispatches them to a
caller-supplied `IoSink` over any `NodeSubstrate`.

## Public surface

- `IoHost<M, S>` -- the group-leader host, generic over mailbox type `M` and
  sink type `S: IoSink`.
  - `with_substrate<Sub>(&mut Sub, sink: S) -> Result<Self, IoHostError<Sub::Error>>`
    -- allocate a pid, subscribe a mailbox, register as `group_leader`.
  - `shutdown<Sub>(&mut Sub) -> Result<(), IoHostError<Sub::Error>>`
    -- unregister `group_leader`, tear down the host. Async runtimes must call
    this explicitly (async-Drop limitation).
  - `pid() -> &Pid` -- the registered group_leader pid.
  - `mailbox() -> &mut M` -- the caller drive loop reads this.
  - `handle_event<Sub>(&mut Sub, SubstrateEvent) -> Result<(), IoHostError<Sub::Error>>`
    -- route one event. Acts on `SubstrateEvent::Message` shaped as
    `{io_request, ...}`; silently ignores everything else.
- `IoSink` trait -- `fn handle(&mut self, req: &IoRequest)`.
- `IoRequest` enum -- `PutChars { encoding, text }`, `PutCharsFailed { error_reason }`,
  `Requests { requests }`, `Other(Term)`.
- `IoHostError<E>` -- `Substrate(E)`, `AlreadyRegistered`.

## Wire protocol

Inbound: `{io_request, FromPid, ReplyAs, Request}` -- a plain `!` message.
`ReplyAs` may be any Erlang term and is echoed unchanged in the reply.
This is NOT a `'$gen_call'`; the tokio bridge does not need `decode_gen_call`.

Outbound reply: `{io_reply, ReplyAs, ok | {error, request} | {error, F} | {error, {put_chars, Enc, Chars}}}`

- `{error, request}` -- unrecognized request shape (`IoRequest::Other`).
- `{error, F}` -- MFA render failure; `F` is the function atom (e.g. `format`).
  Reference: `group.erl:637` and `group.erl:646`.
- `{error, {put_chars, Enc, Chars}}` -- chardata decode failure for the
  3-element `{put_chars, Enc, Chars}` shape. Reference: `group.erl:618-624`.

Reference: `stdlib/src/io.erl:1668-1671` (`execute_request`).

## Chardata decoding

- 3-element `{put_chars, Encoding, Chars}`: accepts arbitrarily deep iolists
  of integer codepoints and binaries, including a final binary improper tail,
  mirroring `unicode:characters_to_binary` chardata semantics. The iterative
  cursor stack grows with nesting depth rather than consuming the native call
  stack. `unicode` binary leaves decode as UTF-8; `latin1` leaves map every byte
  to the same-numbered codepoint. Adjacent unicode binary leaves are one UTF-8
  byte stream across empty and nested-list separators, so a multibyte scalar
  may be split between leaves; an integer boundary or end of input requires
  the current scalar to be complete.
- 2-element `{put_chars, Chars}` (backward compat): decodes the binary as
  latin1 (each byte is a codepoint), not UTF-8, matching the wire encoding OTP
  sends when `dflag_unicode_io` is false (`stdlib/src/io.erl:1786-1789`).
- MFA form `{put_chars, Enc, io_lib, format | fwrite, [Fmt, Args]}`: rendered
  via `erly_io_lib::format_chardata` (the full control-sequence set), then
  validated as unicode chardata at the host/device seam. This preserves OTP's
  split for unicode `~tc`: `io_lib` may return an arbitrary-precision or
  negative integer, surrogate, or above-U+10FFFF integer, but the device
  rejects it and the host replies `{error, format | fwrite}`. Render or
  conversion failure produces
  `IoRequest::PutCharsFailed { error_reason: function_atom }`.
  `Fmt` follows `io_lib_format:scan/2` independently of `Enc`: atoms scan as
  `atom_to_list`, top-level binaries scan as `binary_to_list` (raw bytes), and
  proper lists scan integer syntax while preserving nested list/binary terms
  as opaque literal chardata. A nested term cannot supply width, precision,
  modifiers, or the final control character to a top-level `~`; the exact OTP
  exception is the second-dot pad slot, which accepts any term and is rewritten
  to a dynamically woven pad argument. Improper lists, literal-interrupted
  controls outside that slot, and non-format terms fail the MFA. Each top-level
  non-integer list element is validated independently: binary elements must be
  complete UTF-8 regardless of output `Enc`, but their original bytes are then
  rendered under that output encoding (`<<C3,A9>>` becomes `é` for `unicode`
  and `Ã©` for `latin1`). A nested list remains one opaque chardata item, so
  its binary leaves stream together and are converted under the output
  encoding.
- MFA form `{put_chars, Enc, io_lib, write, [Term]}`: rendered via
  `erly_io_lib::write`.
- 4-element BC form `{put_chars, M, F, As}`: produced by `bc_req` in
  `io.erl:1744` when `dflag_unicode_io` is false. Rewritten to
  `{put_chars, latin1, M, F, As}` and dispatched through the MFA path.
  Reference: `group.erl:656-657`.
- 3-element chardata decode failure: produces
  `IoRequest::PutCharsFailed { error_reason: {put_chars, Enc, Chars} }`.
  Reference: `group.erl:618-624`.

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
- `{requests, [...]}` batch: nested wrappers are flattened iteratively in wire
  order; the host dispatches each leaf request to the sink individually and
  short-circuits with that leaf's exact error on the first failure, never
  dispatching subsequent leaves. Mirrors OTP's `putc_requests/4` short-circuit
  at `group.erl:669-678`. Sinks see individual leaf events, not a `Requests`
  event.
- `IoRequest::PutCharsFailed { error_reason }`: produced on chardata decode
  failure or MFA render failure; carries the OTP-faithful error reason for the
  reply. Sink observes the failure variant before the host sends the reply.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `NodeSubstrate`, `SubstrateEvent` (from `erly-node-substrate`) -- the
  substrate trait and event types this crate's public methods are generic
  over.
- `Atom`, `MonitorTarget`, `Pid`, `Ref` (from `erly-symbols`) -- the identity
  types this crate's public signatures take and return, plus the identity
  half of the substrate vocabulary below.
- `GenCallEnvelope`, `LinkTarget`, `SendTarget`, `SpawnOptions`,
  `SpawnResponse`, `TimerError` (from `erly-node-substrate`) -- the
  vocabulary `NodeSubstrate`'s own methods speak in. The trait is
  re-exported here as an *authoring* surface -- a bring-your-own-runtime
  caller writes `impl NodeSubstrate for MyNode` against this root -- so an
  implementor has to be able to spell every one of them.

## Out of scope

### Out of domain

- **Structured format-argument access.** The host renders MFA
  `put_chars` requests to text via `erly_io_lib`; the raw
  format arguments (`Fmt`, `Args`) are not exposed as structured
  data. A caller needing the pre-render arguments intercepts
  before the host, not through it.
- **Terminal option semantics (`{setopts, ...}` / `{getopts, ...}`).**
  Terminal options (echo mode, canonical mode, binary mode,
  expand_fun) are terminal-driver concerns. A programmatic
  `IoSink` has no terminal to configure. Unsupported requests
  receive `{error, request}`, which lets OTP fall back to
  ordinary character output (`group.erl:499-500`).
- **Thread / task ownership.** The host drives no threads;
  thread / task concerns live at the `-blocking` / `-tokio`
  bridge tier.

### Deferred (with engineering reason)

- **`get_chars` / `get_until` / `get_line`** -- input-mode io
  requests. *Engineering reason:* the output path is synchronous
  dispatch (decode request, call sink, send reply). Input
  requests need the host to produce data from a source, which
  requires a new `IoSource` trait alongside `IoSink` and a
  pending-state machine: a sans-io host cannot block waiting for
  source data, so `handle_event` would need to return a "pending"
  variant and gain a resume entry point for when the source
  produces data. That is a different control-flow shape from the
  current fire-and-forget output dispatch, not just a new encoder.
- **Async IoSink.** `IoSink::handle` is synchronous to avoid
  executor coupling. *Speculative ergonomics:* a future
  `AsyncIoSink` variant (`async fn handle`) is sugar on the
  complete synchronous trait; waits for a caller with a slow
  async sink that would otherwise block the host task.
- **Parameterising the registered name.** The host registers as
  `group_leader`; a caller wanting an alternative registration
  (`user`, `standard_error`) cannot change it.
  *Speculative ergonomics:* the name is a discovery convenience
  only (I/O routing is via the per-process `group_leader()` BIF,
  not the registered name); parameterising `with_substrate` is a
  small API change that waits for a caller running multiple
  named hosts.

---

## Definition of done

v0.1 ships:

- **`IoHost<M, S>` and `IoHostError<E>`** public API as declared above.
- **`IoSink` trait** and **`IoRequest` enum**.
- **Chardata decoding** for all OTP-standard `put_chars` shapes.
- **`{requests, [...]}` batch** flattened iteratively and dispatched per leaf,
  preserving wire order and the first leaf's exact error while short-circuiting
  all later leaves (OTP `putc_requests/4` semantics).
- **`IoRequest::PutCharsFailed`** with OTP-faithful error reason (chardata decode
  failure: `{put_chars, Enc, Chars}`; MFA render failure: function atom).
- **4-tuple BC MFA** `{put_chars, M, F, As}` handled as `latin1` MFA form.
- **`IoRequest::Other(Term)`** for unrecognised requests (replied `{error, request}`).
- **Unit tests** covering all request shapes, atom/binary/list format-term scan
  rules, split-leaf UTF-8, deep iolists and 50,000-level nested request batches
  on a small native stack, latin1, shutdown and re-registration. Protocol-only
  cases live in this crate;
  concrete-node coverage lives in `erly-io-host-blocking` and
  `erly-io-host-tokio`.

## Performance budget

**Workload.** Hot logging path: many `io:format/2` calls per second from a
peer application. **Budget:** "don't be embarrassing" -- the bottleneck is
the network, not the host plumbing. Reply construction reuses cached protocol
atoms (`io_reply`, `ok`, `error`, and `request`) and only clones their shared
handles; it does not allocate fresh atom text for each response. Request
dispatch compares borrowed atom text, without allocating a tag `String`. No
benchmark required at v0.1 (ADR 0015 deferred-with-trigger: a caller reporting
measurable overhead from io_protocol dispatch in a high-throughput logging
scenario).

## Runtime stance

Sans-io. Substrate-generic via `NodeSubstrate` (ADR 0034).

## Test strategy

- **Unit tests** in `erly-io-host-blocking/tests/io_host.rs` and
  `erly-io-host-tokio/tests/io_host.rs`: all request shapes, deep iolists,
  latin1, shutdown/re-registration; driven via `MockMailbox` / `AsyncMailbox`
  without a dist connection. Core protocol tests additionally pin unicode
  `~tc` device validation (including arbitrary-precision integers), encoding-
  specific binary decoding (including scalars split across nested leaves),
  `io_lib_format:scan/2` atom/binary/list format terms, improper binary tails,
  independent top-level versus nested-list binary scan validation across
  unicode/latin1, noncanonical signed BigInt zero, a 50,000-level iolist, and a 50,000-level
  request batch on a 128 KiB native stack. A 100,000-token alternating
  literal/integer format regression pins the structured scanner's linear,
  small-stack traversal. Both concrete bridges route
  split-leaf scalars and valid/invalid atom/binary/list format terms through a
  real node and assert sink text plus exact replies.
- **Real-OTP bridge integration tests** in
  `erly-io-host-blocking/tests/realotp.rs` and
  `erly-io-host-tokio/tests/realotp.rs`: real OTP node issues `io_request`
  messages into the host via the gleader-RPC mechanism; host replies `{io_reply,
  ..., ok}`; sink text is asserted. These are the ADR-0036 "owns" oracle (below).
- **ADR-0036 oracle posture: "Owns"** -- there is no `erly-io` sans-io codec
  crate whose round-trip tests could pin the `{io_request, ...}` wire shape.
  The oracle ships in the bridge integration tests (`realotp.rs` in both
  runtime crates). Per ADR 0036, this is the "owns" posture (parallel to
  `erly-pg-host-core`). No deferred-until-harness carve-out applies here.

## Design notes

OTP routes I/O through the per-process `group_leader()` BIF -- a PCB field
read directly (`erts/emulator/beam/bif.c`: `BIF_RET(BIF_P->group_leader)`).
The `group_leader` atom registration is a DISCOVERY convenience (a peer can
fetch the pid via `{group_leader, ErlyNode}` / `whereis`); the registration
does not by itself route any process's I/O here. The caller must point
target processes' group leader at this pid on the OTP side
(e.g. `erlang:group_leader/2`).

---

## OTP compatibility

The `io_protocol` wire shape is stable since OTP R12. OTP 29 adds ANSI-oriented
requests (`{put_ansi, ...}`); v0.1 does not render ANSI directly but replies
`{error, request}`, allowing OTP to fall back to ordinary character output.

---

## Open questions

None.
