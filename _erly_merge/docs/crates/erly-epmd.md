# erly-epmd

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; no workspace deps at v0.1)

## What this crate is

The Erlang Port Mapper Daemon (EPMD) client, as a sans-io state
machine. Encodes the four EPMD requests we care about into byte
buffers and decodes EPMD's replies into typed events. Owns no
sockets, no timers, no runtime; the synchronous adapter
(`erly-epmd-blocking`, phase 4) is what drives the wire. Per
ADR 0002 this is the protocol-crate variant of the foundation
cadence -- captured byte streams in the place format crates use
compiled artefacts.

Reference: `erts/doc/guides/erl_dist_protocol.md` (the EPMD
section is the canonical wire-format spec) and
`lib/kernel/src/erl_epmd.erl` (the OTP client; our request
encoders mirror its `do_register_node`, `get_port`, and
`do_get_names` shapes).

This crate is small and well-bounded; per the phase-3 cadence
note in `docs/design/02-roadmap.md` it goes first as the
lightest validation of the protocol-crate cadence. The four
message pairs we cover (`ALIVE2_REQ` / `ALIVE2_*_RESP`,
`PORT_PLEASE2_REQ` / `PORT2_RESP`, `NAMES_REQ` / NAMES response,
`KILL_REQ` / KILL response) are stable across every supported
OTP version and the wire formats are short. The reason it is
layer 3 rather than 2 is that it consumes nothing the format
readers provide: it speaks raw bytes (no atoms or other
identity types are needed at the v0.1 surface; node names cross
the wire as UTF-8 byte slices), and the protocol layer's
runtime stance differs from the format layer's (sans-io state
machine vs sans-io decoder).

## Scope

A small set of request-builder functions plus matching reply
decoders, paired so that the encode side and the decode side can
be exercised independently. Surface shaped to mirror OTP's
`erl_epmd` split between "construct request bytes" and "parse
response bytes."

### Entry points

The public surface is one transaction at a time. Each
transaction is a pair `(bytes_to_send, decoder)` where the
adapter writes the bytes, reads the reply, and feeds the bytes
back into the decoder until a typed value surfaces.

- `pub fn encode_register(req: &RegisterRequest) -> Result<Vec<u8>, EpmdError>`
  -- builds an `ALIVE2_REQ` frame (2-byte length prefix + tag
  120 + body). Reference: `lib/kernel/src/erl_epmd.erl:438-447`.
  Returns `Err(NameLengthExceeded)` or `Err(NameContainsNul)` on
  bad inputs so a malformed request never reaches the wire.
- `pub fn encode_port_please(name: &str) -> Result<Vec<u8>, EpmdError>`
  -- builds a `PORT_PLEASE2_REQ` frame (length prefix + tag 122
  + name as UTF-8 bytes, no nul terminator on the wire).
  Reference: `erts/epmd/src/epmd_srv.c:845-872`.
- `pub fn encode_names() -> Vec<u8>` -- builds a `NAMES_REQ`
  frame (length prefix + single tag-110 byte). Reference:
  `erl_epmd.erl:660-661`.
- `pub fn encode_kill() -> Vec<u8>` -- builds a `KILL_REQ` frame
  (length prefix + single tag-107 byte). Reference:
  `erts/epmd/src/epmd.h:37`.
- `pub fn decode_register_response(bytes: &[u8]) -> Result<RegisterResponse, EpmdError>`
  -- parses an `ALIVE2_X_RESP` (tag 118, 32-bit creation) *or*
  the legacy `ALIVE2_RESP` (tag 121, 16-bit creation) and
  surfaces a typed `RegisterResponse { raw_result: u8, creation: u32 }`
  with an `accepted() -> bool` method. The 16-bit creation is
  widened to `u32` so callers do not branch on tag age.
  Reference: `epmd_srv.c:817-830` (daemon-side selection on
  `highvsn >= 6`) and `erl_epmd.erl:489-510` (client-side parser).
- `pub fn decode_port_response(bytes: &[u8]) -> Result<PortResponse, EpmdError>`
  -- parses a `PORT2_RESP` (tag 119) into either
  `PortResponse::Found(NodeRegistration)` for `Result == 0` or
  `PortResponse::NotFound { result: u8 }` for `Result > 0`.
  Reference: `epmd_srv.c:875-907`.
- `pub fn decode_names_response(bytes: &[u8]) -> Result<NamesResponse, EpmdError>`
  -- parses the `[EpmdPortNo:32, NodeInfo*]` reply into
  `NamesResponse { epmd_port: u32, entries: Vec<NamesEntry> }`
  where each `NamesEntry { name: String, port: u16 }` comes from
  one `name <Name> at port <Port>\n` line. Reference: the
  `parse_line` / `parse_name` loop at `erl_epmd.erl:691-721`.
  The leading `EpmdPortNo` is a 32-bit big-endian integer; we
  surface it as `u32` (the wire width). Real EPMD always emits
  a value that fits `u16`, but narrowing in this crate would
  invent a typed error for an unrealistic input -- callers
  that need narrowing do `try_into()` themselves.
- `pub fn decode_kill_response(bytes: &[u8]) -> Result<KillResponse, EpmdError>`
  -- parses the 2-byte ASCII reply: `b"OK"` -> `KillResponse::Ok`,
  `b"NO"` -> `KillResponse::Refused` (the daemon refuses when
  registered nodes are present and `brutal_kill` is off; this
  branch is documented in source but not in the spec).
  Reference: `epmd_srv.c:1018-1037`.

The decode entry points take `&[u8]` rather than a streaming
reader because every EPMD reply is small and bounded (the
largest -- a `PORT2_RESP` with maximum-length name and extras
-- fits in a few hundred bytes). The adapter is responsible for
reading until EOF (the daemon closes the socket after every
reply except `ALIVE2_*_RESP`) and handing the buffer in. A
streaming `Decoder::feed_bytes(&[u8]) -> Vec<Event>` shape is in
Open questions for the case where a future EPMD-shaped wire
adds longer replies.

### Version-negotiation helpers

Re-exported from `negotiate.rs` at the crate root for adapters
that need to compute a negotiated dist protocol version when
constructing a `RegisterRequest` with non-default version fields:

- `pub const OUR_DIST_HIGH: u16 = 6` -- the highest dist version
  this library advertises. Mirrors `ERL_DIST_VER_HIGH` from
  `dist.hrl` (OTP 25+).
- `pub const OUR_DIST_LOW: u16 = 6` -- the lowest dist version
  this library supports. Mirrors `ERL_DIST_VER_LOW`.
- `pub fn best_version(their_low: u16, their_high: u16) -> u16`
  -- computes the negotiated dist version from the peer's
  advertised range (from `NodeRegistration`) and our
  `OUR_DIST_LOW`/`OUR_DIST_HIGH`. Returns the highest mutually
  supported version.

Adapters (`erly-epmd-blocking`, `erly-epmd-tokio`) use these to
set `RegisterRequest::highest_version` / `lowest_version` and to
negotiate the version in `PortResponse::Found(NodeRegistration)`.

### Identity types

- Node-name input is `&str` at the public surface. The EPMD
  wire carries the *short* node name (the `name` part of
  `name@host`) without the host -- registration is per-host and
  the host is implicit in which EPMD the client reaches.
  Callers that hold a `erly_symbols::NodeName` pass
  `node_name.name()` directly; callers that hold an `Atom`
  pass `atom.as_str()`.
- `NamesEntry::name` and `NodeRegistration::name` are owned
  `String` rather than `Atom`. EPMD's reply is bytes; we do not
  intern unless a caller asks. The bytes are validated UTF-8
  on decode and surfaced as `String`. An `Atom`-typed
  convenience accessor is speculative ergonomics; per
  `simplicity.md` it waits for a consumer to justify the shape.

### `RegisterRequest` shape

```text
RegisterRequest {
    name: String,        // short node name, UTF-8, non-empty, <= 255 code points
    port: u16,           // distribution-protocol listen port
    node_type: NodeType, // Normal | Hidden
    protocol: Protocol,  // TcpIpv4
    highest_version: u16,
    lowest_version: u16,
    extra: Vec<u8>,      // typically empty per OTP
}
```

`NodeType` is `Normal` (77, `'M'`) or `Hidden` (72, `'H'`); it
implements `Default` (`Normal`) and `TryFrom<u8>`. `Protocol` is
`TcpIpv4` (0); IPv6 is **not a separate protocol value** at this
layer. It is carried by the address family of the underlying socket,
which is the adapter's concern. `Protocol` implements
`Default` (`TcpIpv4`) and `TryFrom<u8>`.
`highest_version` and `lowest_version` default to `6` per
`dist.hrl`'s `ERL_DIST_VER_LOW` / `ERL_DIST_VER_HIGH` (both 6
in OTP 25+); we expose them as fields rather than constants so a
future dist version can be set without recompiling the crate.
`extra` is a free-form bytes field that OTP's client always sends
as empty (`erl_epmd.erl:435`); we expose it for completeness.

Name validation applies OTP's two-tier check: byte length <= 1020
(MAXSYMLEN = 255 * 4 bytes) and character count <= 255. Empty
names are rejected (`epmd_srv.c:771-775`). Rejection is at encode
time; a malformed request never reaches the wire.

`RegisterRequest::new(name: impl Into<String>, port: u16) -> Self`
is the default-everything constructor; callers that need
hidden-node registration or non-default version fields go through
the struct-literal path.

### `PortResponse` shape

`PortResponse::Found(NodeRegistration)` carries the full record
the daemon emits:

```text
NodeRegistration {
    port: u16,
    node_type: NodeType,
    protocol: Protocol,
    highest_version: u16,
    lowest_version: u16,
    name: String,
    extra: Vec<u8>,
}
```

This mirrors `epmd_srv.c:875-891`'s emission order. Callers
typically only need `port` and the version range (to negotiate
the dist protocol version downstream); the rest is exposed for
parity.

### `EpmdError`

Typed errors covering encode-rejection and decode-failure
modes. No `panic!` on input bytes; no `unwrap` outside tests.

- `Truncated { needed: usize, got: usize }` -- decode input
  shorter than the message body required.
- `BadResponseTag { expected: &'static [u8], got: u8 }` -- the
  first byte of the reply is not one of the expected tags for
  this transaction. For `decode_register_response` the expected
  set is `[118, 121]`; for `decode_port_response` it is `[119]`;
  for `decode_names_response` the bytes are not tag-prefixed
  and this variant does not apply. For `decode_kill_response`
  the reply is bare ASCII (`b"OK"` or `b"NO"`) with no leading
  tag byte either; only `KillResponseUnknown` and `Truncated`
  apply there.
- `EmptyNodeName` -- the request builder rejected an empty node
  name. Reference: `epmd_srv.c:771-775` (daemon silently rejects
  `ALIVE2_REQ` with `bsize <= 13`). Encoder-side reject.
- `NameLengthExceeded { kind: NameLimitKind, len: usize, max: usize }`
  -- request builder rejects names that exceed OTP's two-tier
  length cap. `kind` indicates which cap fired: `Bytes` (byte
  length > 1020, MAXSYMLEN) or `Chars` (character count > 255).
  Reference: `epmd_srv.c:1378-1380` (post-decode validation on
  `ALIVE2_REQ`); `epmd_srv.c:870` (parallel cap on
  `PORT_PLEASE2_REQ`). We reject at encode time so a bad input
  never reaches the wire.
- `TrailingBytes { decoder: &'static str, expected: usize, actual: usize }`
  -- a reply decoder received more bytes than the fully-decoded
  message requires. OTP's client uses exact-length pattern
  matching and surfaces extra bytes as `{error, {garbage_from_epmd,
  Garbage}}` (`erl_epmd.erl:489-510`). `decoder` names the entry
  point that detected the trailer.
- `NameContainsNul { position: usize }` -- request builder
  rejects names containing ASCII 0. Reference: `epmd_srv.c:807-811`
  (per-byte scan on `ALIVE2_REQ`); `epmd_srv.c:857-862` (parallel
  scan on `PORT_PLEASE2_REQ`).
- `BadUtf8InResponse { source: std::str::Utf8Error }` -- a reply
  field claimed to be UTF-8 was not.
- `MalformedNamesLine { line: String }` -- a `NAMES_RESP` line
  did not match `name <Name> at port <Port>\n`. The OTP client
  silently drops malformed lines (`erl_epmd.erl:697`); we
  surface them so a regression in the format is visible.
- `KillResponseUnknown { bytes: [u8; 2] }` -- the kill reply was
  neither `b"OK"` nor `b"NO"`.
- `UnknownNodeType { value: u8 }` -- a `PORT2_RESP` carried a
  `NodeType` byte that is neither `Normal` (77) nor `Hidden` (72).
- `UnknownProtocol { value: u8 }` -- a `PORT2_RESP` carried a
  `Protocol` byte that is not `TcpIpv4` (0).
- `ExtraLengthExceeded { len: usize, max: usize }` -- the encoder
  rejected a `RegisterRequest` whose `extra` field exceeded the
  daemon's MAXSYMLEN (1020 bytes; `epmd_int.h:262`). The daemon's
  `node_reg2` rejects `extralen > MAXSYMLEN` with a generic
  rejection indistinguishable from a duplicate-name error;
  rejected at encode time so the opaque daemon rejection is never
  observed.

Note on the registration-rejected path: `RegisterResponse`
exposes `accepted() -> bool` and the `raw_result: u8` byte
rather than raising a typed error. The wire carries a single
`Result` byte and `Result > 0` is "error" per the spec; the
daemon emits `1` in every error path (`epmd_srv.c:820`) so we do
not synthesise typed reject reasons. The historical OTP client
returns `duplicate_name` for any non-zero result
(`erl_epmd.erl:498`); our typed posture leaves the byte raw and
lets callers decide. A successful decode is not a successful
registration; `accepted()` must be checked.

## Out of scope

### Out of domain

- **TLS.** EPMD has no TLS variant. The protocol is plaintext;
  any "secure EPMD" deployment is a network-level concern (bind
  to localhost, firewall, alternate name service). A different
  protocol family, not this crate's domain.
- **The `EPMD_STOP_REQ` (tag 115).** The protocol doc literally
  labels it "Not Used"; the daemon only honours it under
  `relaxed_command_check`. A debug/test escape hatch in the
  daemon, not a protocol client feature.
- **Implicit unregister-on-close.** Per `erl_dist_protocol.md`
  closing the registration socket unregisters the node -- there
  is no message to encode, so the state machine has no opcode
  for it. Socket lifetime is the adapter's concern.
- **The EPMD daemon side.** This crate is a client. A daemon
  reimplementation is a different responsibility.
- **Persistent connection lifecycle.** Where the `ALIVE2_REQ`
  socket lives -- which thread holds it, what happens on adapter
  shutdown, how a re-registration is sequenced -- is the blocking
  adapter's concern, not the state machine's. See Open
  question 1 for the adapter's design pass.
- **Reconnection / retry policy.** The state machine produces
  typed results; the adapter decides whether to reconnect.
- **Address family and host resolution.** "Connect to EPMD on
  host X" is the adapter's concern -- DNS, IPv4 vs IPv6
  selection, port (default 4369 per `erl_epmd.erl:47`) override
  -- none of it touches this crate. The state machine consumes
  already-connected bytes.
- **Salsa, async, logging.** Per ADRs 0002 and 0003 the
  runtime-bearing siblings `erly-epmd-blocking` (sync) and
  `erly-epmd-tokio` (async) are separate crates per the ADR
  0029 capability-triplet rule; this crate stays sans-io and
  `Send + Sync + 'static`.
- **DoS hardening.** Per stewardship trust model, protocol
  crates trust authenticated peers; EPMD is unauthenticated but
  its surface is local-only by default. We bound reply size and
  surface truncation as a typed error; attacker-tuned EPMD
  impersonation is out of trust-model scope.

### Deferred (with engineering reason)

- **A legacy `ALIVE_REQ` / `ALIVE_RESP` (without the `2`).**
  Tool-builder test: a forensic-tool builder reading captured
  pre-OTP-21 traffic might want encode/decode for the older
  registration shape. Engineering reason for deferral:
  pre-OTP-21 EPMDs are outside the project-wide OTP 23+
  baseline; adding the legacy shape requires a separate
  captured-bytes fixture from a pre-OTP-21 source, which is not
  in the workspace. The decoder surfaces unknown response tags
  via `EpmdError::BadResponseTag`. See Open question 3.
- **The `EPMD_DUMP_REQ` (tag 100).** Tool-builder test: a
  forensic or ops tool reaching for an EPMD client would expect
  this debug feature. Engineering reason for deferral: the
  response shape is fully specified in `epmd_srv.c:952-1016`
  (4-byte big-endian EPMD port followed by per-node lines, with
  registered nodes formatted as
  `"active name     <NAME> at port P, fd = F\n"` and
  unregistered slots as
  `"old/unused name <NAME>, port = P, fd = F \n"`; the punctuation
  differences between the two line shapes are load-bearing) but a
  captured-bytes fixture from a live daemon is required to anchor
  the oracle, and that capture has not yet been done. See Open
  question 4.
- **`erly-symbols` types in the surface.** The functional
  surface (pass node names in, get them back) is complete via
  `&str` / `String`. The additive accessors
  (`RegisterRequest::with_node_name`,
  `NamesEntry::name_atom()`) are speculative ergonomics layered
  on that complete surface; per `simplicity.md`'s
  "zero-user abstraction is worse" rule they wait for a
  consumer to justify the shape. See Open question 5.
- **Oracle gap: `PORT2_RESP` with non-empty `extra`.** The wire
  field is exercised by the unit tests but no oracle entry pins
  OTP-emitted `extra` bytes. The oracle xtask's pre-register
  helper would have to be extended to thread an `extra` payload
  through `erl_epmd:register_node/3` (which OTP's client always
  sends empty); without that, regenerating the oracle cannot
  produce an entry that exercises this branch. See Open
  question 7.

## Definition of done for v0.1

- The four `encode_*` entry points, the four `decode_*` entry
  points, the `RegisterRequest` / `PortResponse` /
  `NamesResponse` / `KillResponse` / `NodeRegistration`
  structures, and `EpmdError` implemented per the surface above.
  No `panic!` on user input; no `unwrap` outside tests.
- Wire format parity with OTP for every byte in scope: tag
  values, byte order (big-endian per
  `erl_dist_protocol.md:48`), field widths, length-prefix
  framing (2-byte big-endian per
  `erl_dist_protocol.md:114-119`).
- Both `ALIVE2_RESP` (16-bit creation, tag 121) and
  `ALIVE2_X_RESP` (32-bit creation, tag 118) decoded; encoder
  always emits the modern `ALIVE2_REQ` (tag 120) with version
  fields requesting dist version 6 by default. We never emit the
  legacy `ALIVE_REQ` (out of scope).
- Captured-byte-stream fixtures committed under
  `crates/erly-epmd/tests/fixtures/`: one capture per
  request/response pair (a registration replied to with
  `ALIVE2_X_RESP`, a port lookup replied to with both `Found`
  and `NotFound`, a names reply for a multi-node cluster, and a
  kill reply for both `OK` and `NO`). Captured by the oracle
  xtask and re-used by the decoder unit tests.
- Differential oracle (per ADR 0008) at
  `crates/erly-epmd/tests/fixtures/epmd_oracle.toml`, generated
  by `cargo xtask gen-epmd-oracle` driving
  `oracles/epmd/probe.erl`. The probe runs `erl_epmd` against a
  real EPMD started by the xtask, captures the byte streams for
  each curated transaction, and emits an oracle entry per
  transaction `(input -> wire bytes -> structural parse)`. Test
  asserts: our decoder on the captured bytes produces a
  structural value matching the oracle's parse, and our encoder
  of the structural request produces bytes matching the captured
  request.
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`
  (depends only on `erly-symbols`). All five gates green:
  `cargo build --workspace`, `cargo clippy --workspace
  --all-targets -- -D warnings`, `cargo test --workspace`,
  `cargo fmt --check --all`, `cargo xtask check-layers`.
- Public API has no `unsafe`, no panics on user input, no
  `unwrap` in non-test code.
- Scope-doc Status is `ready`, Release is `v0.1`, and the
  Per-crate at-a-glance row in `02-roadmap.md` updated.

## Performance budget

- Workload: cold path. Each EPMD transaction is one-shot:
  registration happens once at node startup; a port lookup
  happens once per outbound distribution connection; names /
  kill are interactive operations. The state machine never runs
  in a hot loop.
- Budget: "don't be embarrassing." Encode and decode of any EPMD
  message complete in sub-millisecond on any platform. The
  largest message in scope (a `NAMES_RESP` with a few hundred
  entries) decodes in linear time bounded by entry count plus
  per-entry `String` allocation; a registration is bounded by
  name length (max 1020 bytes / 255 code points per
  `epmd_srv.c:1378-1380`).
- Benchmarks: none. Cold-path per ADR 0015 shape 1; no
  consumer presses a latency budget on a one-shot startup or
  interactive operation. A measured workload (e.g. an
  observability tool polling `NAMES_RESP` at high rate against
  a wide cluster) would force the issue; the measurement
  target would be `NAMES_RESP` decode for a thousand-entry
  cluster.

## Test strategy

- **Unit tests.** `tests/epmd_unit.rs` (57 tests). Per-message
  encode-success and decode-success with hand-constructed
  canonical bytes for every variant in scope: `ALIVE2_REQ` with
  default and custom version fields, `ALIVE2_X_RESP` (modern)
  and `ALIVE2_RESP` (legacy) accepted, registration rejected
  (`Result > 0`), `PORT_PLEASE2_REQ` for short and long names,
  `PORT2_RESP` Found / NotFound / mid-name truncation /
  unknown NodeType / unknown Protocol, `NAMES_REQ`, `NAMES_RESP`
  parsing for empty / single-node / multi-node clusters, `KILL_REQ`,
  KILL `OK` / `NO` / unknown.
- **Per-error unit tests.** One test per `EpmdError` variant
  asserting the specific typed error is produced for a
  hand-constructed malformed input: truncation, bad tag, empty
  name, name byte length exceeded, name character count exceeded
  (multibyte CJK), name containing nul, unknown NodeType, unknown
  Protocol, malformed names line, unknown kill response, oversized
  extra (MAXSYMLEN). Plus positive tests
  asserting 254-char names pass `PORT_PLEASE2_REQ`, 255-char names
  pass `ALIVE2_REQ`, max-extra (1020 bytes) passes `ALIVE2_REQ`, and
  multibyte names within the two-tier cap are accepted.
- **Captured-bytes real fixtures.** Folded into the differential
  oracle (`tests/fixtures/epmd_oracle.toml`). Each oracle entry
  carries the captured request and response bytes; the oracle
  test re-decodes them and asserts structural shape. A
  free-standing `tests/realfixture.rs` would be redundant with
  the oracle's per-entry byte-level coverage.
- **Differential oracle (ADR 0008).** `tests/epmd_oracle.rs`.
  `cargo xtask gen-epmd-oracle` drives `oracles/epmd/probe.erl`
  against a real EPMD started by the xtask (the xtask manages
  the daemon's lifecycle; the contributor needs OTP and `epmd`
  on `PATH` only when regenerating). Curated cluster shapes:
  - empty cluster (no registered nodes; `NAMES_RESP` is just
    the 4-byte EPMD port);
  - single node (`NAMES_RESP` is one `name X at port P\n` line,
    `PORT_PLEASE2_REQ` for that node returns
    `Found(NodeRegistration)`, `PORT_PLEASE2_REQ` for an absent
    node returns `NotFound`);
  - multi-node (three registered nodes with varied port
    numbers);
  - long-name node (a node registered with a name near the
    255-byte cap, exercising the length-field accounting on
    both `ALIVE2_REQ` and `PORT2_RESP`);
  - kill OK (an EPMD with no registered nodes accepts
    `KILL_REQ`) and kill NO (an EPMD with one registered node
    refuses, daemon source `epmd_srv.c:1025-1029`).

  Per-transaction, the oracle entry pins `(input shape -> wire
  request bytes -> wire response bytes -> structural parse)`.
  Our test asserts: our encoder of the input shape produces the
  wire request bytes; our decoder of the wire response bytes
  produces the structural parse.
- **Round-trip property tests.** Shipped in
  `tests/proptest_round_trip.rs`. The EPMD protocol is
  request-encoder / response-decoder asymmetric at this crate's
  boundary, so the proptest suite works response-side: local wire
  assemblers synthesise arbitrary response payloads and assert
  `decode_*(assemble(x)) == x`. Covers `RegisterResponse` (both
  modern tag-118 and legacy tag-121 paths), `PortResponse::Found`
  / `NotFound`, `NamesResponse`, and `KillResponse`. Request
  encoder output remains pinned by the oracle.
- **Fuzz target.** Deferred. Same posture as `erly-etf` and
  `erly-beam-format`: oracle + per-error unit tests cover the
  wire-shape branches; fuzzing infrastructure is not yet in the
  workspace. The trigger for adding it is a regression that the
  existing oracle / unit tests fail to catch.

## Runtime stance

Sans-io per ADR 0002. Pure data + parsers. `Send + Sync +
'static` value types. Std-only at the public surface plus
`erly-symbols`. No async, no salsa, no logging. The blocking
adapter (`erly-epmd-blocking`, phase 4) is the only crate that
reaches for sockets; it owns the `ALIVE2_REQ` connection's
lifetime, the close-after-reply behaviour of the other
transactions, and the default-port (4369) / DNS / address-family
choices.

## Open questions

1. **Persistent-connection ergonomics.** Resolved in the
   `erly-epmd-blocking` scope doc: an `EpmdRegistration`
   newtype that owns a `TcpStream`, exposes `creation()` /
   `name()` / `listen_port()` / `poll_alive()` / `into_inner()`,
   and unregisters via `Drop`-driven `shutdown(Both)`. Out of
   domain in this crate (sans-io); referenced here so the
   shape is discoverable from the protocol doc.
2. **Streaming decode shape.** Speculative ergonomics. The
   existing buffer-at-a-time API is sufficient for all current
   EPMD message sizes; a `Decoder::feed_bytes(&[u8]) -> Vec<Event>`
   shape is sugar layered on that complete surface and waits
   for an adapter pattern to justify the shape per
   `simplicity.md`.
3. **Legacy `ALIVE_REQ` interop.** Deferred pending pre-OTP-21
   captured-bytes fixture. See Out of scope / Deferred section.
4. **`EPMD_DUMP_REQ`.** Deferred pending reference probing of
   the DUMP response shape. See Out of scope / Deferred section.
   (`EPMD_STOP_REQ` is out of domain; see Out of scope / Out of
   domain.)
5. **`erly-symbols` types in the surface.** Speculative
   ergonomics on a complete surface; waits for a consumer to
   justify the shape. See Out of scope / Deferred section.
6. **EPMD address override.** Resolved in the
   `erly-epmd-blocking` scope doc:
   `ConnectOptions::from_env()` honours `ERL_EPMD_PORT` and
   `ERL_EPMD_ADDRESS`; malformed values surface as
   `EpmdBlockingError::InvalidEnv` rather than silent
   fallback. Out of domain in this crate (sans-io);
   referenced here so the env-var posture is discoverable.
7. **Oracle gap: `PORT2_RESP` with non-empty `extra`.** Deferred.
   See Out of scope / Deferred section.

## Notes on design choices

Three load-bearing decisions, surfaced because the alternatives
are tempting:

- **Encoder / decoder pair functions, not a `Client` struct.**
  v0.1 exposes free functions because every EPMD transaction is
  one-shot at the protocol level (the only stateful transaction
  is `ALIVE2_REQ`, and its state lives in the TCP socket the
  adapter owns, not in the state machine). A `Client` shape
  would be more "state machine"-like but would hide the simple
  pairing behind framework. The free-function shape mirrors
  OTP's own `do_register_node` / `wait_for_reg_reply` split and
  is easier to test. A `Client` shape can be added additively
  if the speculative streaming-decode surface of Open question
  2 ever justifies it.
- **Both `ALIVE2_*_RESP` shapes accepted at decode, only modern
  emitted at encode.** The decoder accepts tag 118
  (`ALIVE2_X_RESP`, 32-bit creation) and tag 121
  (`ALIVE2_RESP`, 16-bit creation) and widens both to a `u32`
  creation; the encoder always emits an `ALIVE2_REQ` with
  highest version >= 6 so the daemon picks tag 118 in reply
  (`epmd_srv.c:821-824`). Callers never branch on reply-tag
  age; the typed `RegisterResponse` is uniform.
- **Names parsed at decode, not handed back as raw bytes.**
  `NAMES_RESP` is text-formatted (`name X at port N\n`) per
  `erl_epmd.erl:691-721`. We could surface raw bytes and let
  callers parse; we choose to parse here so the
  cross-implementation truth (the format string) lives in one
  place and the oracle pins it. A caller that wants the raw
  bytes can ignore the structural parse and read the captured
  buffer directly.

## Notes on shape

The public API is designed against
`erts/doc/guides/erl_dist_protocol.md`'s EPMD section as the
canonical spec, with `lib/kernel/src/erl_epmd.erl` as the
reference client and `erts/epmd/src/{epmd.h, epmd_srv.c}` for
the canonical tag values and daemon-side reply shapes. The
typed `RegisterRequest` / `PortResponse` / `NamesResponse` /
`EpmdError` enums and the encoder/decoder split are this
crate's choices; the wire-format claims are verbatim from the
OTP source.
