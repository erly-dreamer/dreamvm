# erly-erldist

Status: ready
Release: v0.1
  - Wave 1 atom-cache: shipped (encode + decode + 3 oracle scenarios)
  - Wave 1 SPAWN family + typed handshake errors: shipped
    (ops 29-32 encode/decode, DFLAG_SPAWN gating via
    `FeatureNotNegotiated`, `EarlyStatus` /
    `ChallengeReplyMismatch` / `FlagNegotiationFailed`
    handshake events, 2 oracle scenarios -- request-side basic
    and with-options; reply-side scenarios deferred until a
    caller demands typed reply-decode coverage)
Layer: 4 (see xtask layer map; depends on `erly-symbols`, `erly-etf`)

## What this crate is

The Erlang distribution protocol, as a sans-io state machine.
Owns the handshake exchange between two nodes, the post-handshake
framing of distribution messages, and the typed shapes of the
control messages that flow over a connected channel. Owns no
sockets, no timers, and no runtime; the synchronous adapter
(`erly-erldist-blocking`, phase 4) is what drives the wire,
keeps the keepalive (tick) timer, manages the framing buffer, and
coalesces writes. Per ADR 0002 this is the protocol-crate variant
of the foundation cadence.

References: `~/github/erlang/otp/erts/doc/guides/erl_dist_protocol.md`
(canonical wire spec for the handshake and post-handshake
message protocol), `lib/kernel/src/dist_util.erl` (the OTP
handshake driver; our `Handshake` state machine mirrors its
`send_name` / `recv_status` / `send_challenge` /
`recv_challenge_reply` / `recv_challenge_ack` flow), and
`erts/emulator/beam/dist.h` (the canonical `DFLAG_*` table and
the `enum dop` opcode enumeration).

This crate is the largest and riskiest crate in the foundation
stack. The cluster-introspection dataflow in
`docs/design/01-architecture.md` puts it between `erly-epmd`
(port lookup before connecting) and `erly-rpc` (the caller
above). The validation plateau spans phases 3+4+5, with
`erly-cluster` in phase 5 the first non-trivial exerciser.
Per the phase-3 sequencing prose in `docs/design/02-roadmap.md`,
oracle plus captured fixtures are the correctness bar; the
declared domain covers the handshake, the post-handshake
control-message family, the atom-cache header path, and the
SPAWN family that `erpc:call` routes through.

## Implemented

The crate covers the declared scope; the items below describe the
public surface and the OTP-source-cited subset each item maps to.

- Two-stage state machine: `Handshake` (initiator + acceptor)
  and `Connection` with `feed_bytes` / `send` / `send_tick` /
  `into_connection` surface.
- Post-handshake control-message family for the OTP-22 baseline
  plus PAYLOAD variants, OTP-23 unlink protocol, OTP-21
  `SEND_SENDER`, and OTP-24 `ALIAS_SEND`.
- Handshake events (`HandshakeComplete`, `AuthFailed`,
  `MissingMandatoryFlag`, `StatusAlive`, `DynamicNameProposed`
  acceptance, `Closed`, `UnsupportedVersion`).
- Pass-through (`'p'`) and atom-cache (`'D'`) distribution-header
  paths, with fixed/reusable per-connection `tix` (`2048`-slot `cix -> tix`
  map and `255`-entry `attab` scratch) so steady-state message packing and
  decoding allocate zero per-message heap collections.
- Prepared framing for runtimes that already own bounded ETF output.
  `PreencodedEtfTerm` retains version-free chunks.
  Before any byte is written, the prepared frame can return an obsolete
  sequence-token segment and patch its factory-owned plain control shape.
  Original encoded options and payload segments stay in place, so callers
  retain their exact residual publication-hook debt without re-encoding.
  Its selected immutable-segment constructor can retain a caller-owned byte
  window through a protocol-local erased source, without a term dependency or
  byte copy. Source-seat admission is fallible before ownership transfer;
  failed term validation returns the same segment vector. Wrapped segments
  retain and return their exact prefix and suffix alongside that vector. Existing copied
  and wrapped constructors keep their exact original refusal storage.
  The source must expose a stable immutable window. The existing frame cursor
  alone advances these segments, and the frame owns them until retirement. `PreparedDistSend`
  restricts ordinary delivery to process, registered-name, and alias targets,
  while
  `PreparedDistSpawnRequest` retains the variable options, optional sequence-trace
  token, and arguments of ops 29 and 30 without placing them in the scalar
  control allocation. `PreparedDistSpawnReply` retains the optional token of
  op 32 after its scalar reply fields. Both keep token chunks in the original
  frame cursor, and rejection returns the complete unchanged source. The
  spawn-request term allowance covers options, token, and arguments together.
  `SpawnOptList::encode_term` borrows the original ordered option source for
  receiver trace recipes, including unknown graphs and improper-list heads.
  It shares the canonical recognized-option serializer and leaves the decoded
  message intact for admission retry.
  `Connection::prepare_preencoded_send` and
  `Connection::prepare_preencoded_spawn_request` construct exact-connection,
  cache-neutral frames without rebuilding or flattening any term. When
  atom-cache headers or
  fragments were negotiated, the frame carries an empty `'D'` header as OTP's
  fallback transcoder does. Otherwise it carries the ordinary `'p'` header.
  Capability, allocation, and wire-width failures return the exact source.
  `PreparedDistFrame` exposes only retained front-chunk advancement for an I/O
  adapter.
- Differential oracle for handshake plus baseline control
  messages.
- **Initiator-side dynamic node names** (`DFLAG_NAME_ME`).
  `Handshake::initiate` advertises NAME_ME instead of PUBLISHED
  and sends only the host in `send_name` with creation 0
  (`dist_util.erl:148` publish-flag path, `dist_util.erl:696`
  creation). On the `'named:'` status response it validates the
  proposed name, creation, and host (`dist_util.erl:1041-1051`),
  then pauses before challenge processing. The caller resolves
  the exact pair with `resolve_dynamic_name(true | false)`.
  Acceptance adopts it and drains a challenge that arrived in
  the same read. Rejection fails locally without a wire reply
  because the protocol has no retry response after `named:`.
- **`ALTACT_SIG_SEND`** (op 37, OTP 28+). Typed
  `DistMessage::AltactSigSend { from, to: AltactTarget, is_exit,
  prio, payload, trace_token }` with full decode and encode.
  `AltactTarget` is `Pid | Alias | Name` per `dist.h:182,188-192`;
  decode follows `dist.c:2579`, encode follows `dist.c:1646`.
  `DFlag::AltactSig` is now in `DFlags::default()` (part of OTP's
  `DFLAG_DIST_HOPEFULLY` / `DFLAG_DIST_DEFAULT`), so an OTP-28+
  peer delivers alias replies (every `rpc:call` reply) as op 37;
  `erly-rpc`, `erly-node-blocking`, and `erly-erldist-blocking` reply
  matchers handle it. Op 37 no longer surfaces as `UnsupportedOp`.
- **Inflight traffic-capture hook.** `TrafficObserver` trait
  (`Send + Sync`): `on_inbound(bytes, &DistEvent)` /
  `on_outbound(bytes, &DistMessage)` /
  `on_outbound_prepared(&PreparedDistFrame)`; registered via
  `Connection::set_traffic_observer` / `clear_traffic_observer`,
  exposed also on the blocking and TLS-blocking `DistConnection`s.
  Frame-aligned full wire bytes; caller owns buffering; zero-cost
  when unset.
- **Full mandatory-flag-set enforcement.** The handshake enforces
  OTP's full `DFLAG_DIST_MANDATORY` (=
  `DFLAG_DIST_MANDATORY_25 | DFLAG_DIST_MANDATORY_26`,
  `dist.h:80-98`) against the peer's flags after
  `expand_mandatory_25_flag` (honoring the OTP-25 digest
  shorthand -- this also fixed a latent bug where the prior
  raw-bit check ignored the digest). Missing flags
  (`Handshake23`, `UnlinkId`, `V4Nc`, `BigCreation`,
  `NewFunTags`) surface as `MissingMandatoryFlag` events; the
  terminal error is `DistError::MandatoryFlagsMissing { missing:
  DFlags }` (replaced the old single-flag `RequiredFlagMissing`).
- **Acceptor-side up_pending simultaneous-connect path with
  wait_pending hook.** When two visible cluster members connect
  simultaneously, OTP's `dist_util.erl` resolves the tiebreak by
  putting the acceptor in `up_pending`: it sends
  `send_status("alive")` to ask the initiator whether to proceed,
  then waits for the initiator's reply before continuing with
  `send_challenge`. After `recv_challenge_reply` is validated, OTP
  calls `wait_pending/1` (`dist_util.erl:237-240`,
  `dist_util.erl:371-381`), which sends `{wait_pending, Node}` to
  the kernel and blocks on `{Kernel, pending}` until the old
  connection is confirmed dead before `send_challenge_ack` is
  written. `Handshake::mark_up_pending` signals the up_pending
  intent; `handle_recv_name` emits `WriteBytes("salive")` and
  transitions to `HandshakeState::AwaitingAliveReply`. The state
  machine handles the reply frame automatically: `"strue"` emits
  `WriteBytes(challenge)` and continues; `"sfalse"` surfaces
  `DistError::PeerAbortedAlive`; unexpected bytes surface
  `DistError::BadAliveReply`. After `recv_challenge_reply` validates
  successfully, the machine emits
  `HandshakeEvent::WaitPending { peer_name }` and pauses at
  `HandshakeState::AwaitingPendingResolution` instead of sending the
  ack immediately. The caller calls
  `Handshake::resolve_pending()` once coordination is complete;
  `resolve_pending` emits `WriteBytes(ack)` + `HandshakeComplete`
  and transitions to `Complete`. The blocking adapter
  (`AcceptDecision::UpPending` in `erly-erldist-blocking`)
  auto-resolves immediately since it has no kernel to coordinate
  with. Reference: `dist_util.erl` `mark_pending/1` ~326-368
  (`up_pending` branch), `do_alive/1` ~385-388,
  `recv_status_reply/1` ~1092-1110, `wait_pending/1` ~371-381,
  and the up_pending branch at ~237-240.

**Deferred (with engineering reason):**

- SPAWN reply-side oracle scenarios (`spawn_reply_success`,
  `spawn_reply_error`): would require the probe to fabricate
  SPAWN_REPLY frames in response to OTP's SPAWN_REQUEST.
  Request-side scenarios shipped in Wave 1; reply-side probe
  fabrication is deferred alongside the EXIT_TT / EXIT2_TT
  scenarios (Open question 9) for the same engineering reason.

## Scope

A two-stage state machine: a `Handshake` driver that consumes
"got bytes" inputs and emits handshake events plus
"send these bytes" effects, and a `Connection` driver that
takes over once the handshake completes and parses the
post-handshake message stream. Plus the typed `DistMessage` /
`DistEvent` / `HandshakeEvent` / `DistError` enums that surface
the protocol's shapes to callers.

### Entry points

The public surface is two state machines, used in sequence.
The handshake state machine is constructed once per outbound
or inbound connection, fed bytes until `HandshakeComplete`
emerges, and then consumed (`into_connection()`) into the
post-handshake state machine.

- `pub enum Framing { Packet2, Packet4 }`
  -- selects the packet-length prefix width for the handshake
  stage. OTP plaintext dist (`inet_tcp_dist`) uses `Packet2`
  (`{packet, 2}`, 2-byte big-endian length prefix); OTP TLS
  dist (`inet_tls_dist`) uses `Packet4` (`{packet, 4}`, 4-byte
  big-endian). References: `inet_tcp_dist.erl:143` for
  plaintext; `inet_tls_dist.erl:657` (initiator) and
  `inet_tls_dist.erl:367` (acceptor) for TLS. Note: the
  post-handshake `Connection` always uses 4-byte framing on
  both transports; `Framing` applies only to the handshake
  stage.
- `pub fn Handshake::initiate(local: HandshakeIdentity, peer_name: NodeName, cookie: &str, peer_creation: u32, framing: Framing) -> (Handshake, Vec<u8>)`
  -- builds an outbound handshake state machine ready to write
  the initial `send_name` message. The returned `Vec<u8>` is the
  first payload framed with the caller-specified `Framing`.
  `peer_creation` is what EPMD's `PORT2_RESP` told us about the
  peer (see Open questions, item 1: it is needed only for
  hidden-node bookkeeping in OTP 23+, not for the wire bytes;
  we accept it for parity with `dist_util:start_dist_cntrlr`).
  Reference: `dist_util.erl` for the encoder shape;
  `dist.h` for `DFLAG_DIST_DEFAULT` (the recommended
  outgoing flag set).
- `pub fn Handshake::accept(local: HandshakeIdentity, cookie: &str, framing: Framing) -> Handshake`
  -- builds an inbound handshake state machine that waits for
  the peer's `send_name` before producing a status reply plus a
  `send_challenge`. No initial bytes; the adapter reads first.
  `framing` must match what the transport uses for length
  prefixes during the handshake stage.
  Reference: `dist_util.erl` for the accept-side sequence.
- `pub fn Handshake::feed_bytes(&mut self, bytes: &[u8]) -> Vec<HandshakeEvent>`
  -- the universal byte-input driver. Buffers partial messages
  internally; emits zero or more events per call. The framing
  configured at construction (`Framing::Packet2` = 2-byte
  big-endian, `Framing::Packet4` = 4-byte big-endian) is
  consumed inside this method. The post-handshake framing is
  always 32-bit regardless of which `Framing` was selected.
- `pub type AcceptCookieFuture = Pin<Box<dyn Future<Output = Result<Option<String>, CookieResolverError>> + Send>>`
- `pub type AcceptCookieResolver = Arc<dyn Fn(NodeName) -> AcceptCookieFuture + Send + Sync>`
- `pub fn Handshake::with_deferred_accept_cookie(self) -> Self`
- `pub fn Handshake::resolve_accept_cookie(&mut self, result: Result<Option<String>, CookieResolverError>) -> Vec<HandshakeEvent>`
  pause inbound authentication at `CookieSelection { peer }` after validation
  or dynamic assignment fixes the full name. An accepted alive exchange uses
  the same original boundary. The adapter owns and awaits its source future;
  the protocol machine owns no executor or future. `None` keeps the
  construction cookie, and `Some("")` selects empty-cookie authentication.
  Typed failure closes before challenge publication without fallback. The
  selected cookie then authenticates both reply and ack. Repeated or stale
  resolutions outside the pending state cannot emit another challenge.
  Buffered frames remain under the original machine during the pause.
  This follows `dist_util.erl` `handshake_other_started/1`, which queries
  `auth:get_cookie(Node)` after pending admission and before its challenge.
  Debug output omits cookie material and the resolver.
- `pub fn Handshake::resolve_dynamic_name(&mut self, accept: bool) -> Vec<HandshakeEvent>`
  -- resolves a validated initiator-side `named:` proposal.
  Acceptance adopts the proposed name and creation and processes
  any already-buffered challenge. Rejection enters
  `Failed(DynamicNameRejected)` and emits no bytes. Calls outside
  `AwaitingDynamicNameDecision` are no-ops.
- `pub fn Handshake::into_connection(self) -> Result<Connection, Box<Handshake>>`
  -- consumes the handshake once `HandshakeEvent::HandshakeComplete`
  has been emitted; returns the original handshake (boxed,
  since the type is large enough that clippy's
  `result_large_err` lints the unboxed shape) if the state
  machine is not yet complete. The adapter polls events
  before calling this; the method is a programmer-error
  guard.
- `pub fn Handshake::resolve_pending(&mut self) -> Vec<HandshakeEvent>`
  -- resumes the up_pending path after the caller finishes
  coordinating teardown of the old connection. Must be called
  after `HandshakeEvent::WaitPending` is emitted and the state
  machine is in `HandshakeState::AwaitingPendingResolution`;
  calling it in any other state is a no-op. Emits
  `WriteBytes(ack)` + `HandshakeComplete` and transitions to
  `Complete`. Reference: `dist_util.erl:371-381`
  (`wait_pending/1` return path).
- `pub fn Handshake::is_awaiting_pending_resolution(&self) -> bool`
  -- returns `true` when the state machine is in
  `HandshakeState::AwaitingPendingResolution`. Useful for
  adapters that inspect state before deciding whether to call
  `resolve_pending`.
- `pub fn Handshake::into_connection_with_remainder(self) -> Result<(Connection, Vec<u8>), Box<Handshake>>`
  -- variant of `into_connection` that also returns any post-handshake
  bytes already buffered in the handshake state machine. Useful for
  adapters where the TCP read arrives in a single buffer that straddles
  the handshake/post-handshake boundary. Same error semantics as
  `into_connection` (returns the boxed handshake if not yet complete).
- `pub fn Connection::establish(negotiated_flags: DFlags, local_creation: u32, peer_creation: u32) -> Self`
  -- construct a `Connection` directly from a completed handshake's
  negotiated flag set and creation values, bypassing the
  `Handshake::into_connection` path. Useful for tests and for the
  `AllowSimultaneous` acceptor path that previously needed an in-memory
  TCP loopback pair to obtain a `Connection`. The caller is responsible
  for providing values that match a real completed handshake; there is
  no enforced invariant beyond what `DFlags` and `u32` express.
- `pub fn Connection::feed_bytes(&mut self, bytes: &[u8]) -> Vec<DistEvent>`
  -- post-handshake byte input. Consumes one or more
  4-byte-prefixed dist messages per call
  (`erl_dist_protocol.md` message-protocol section); emits a
  `DistEvent::Message` per parsed control message plus a
  `DistEvent::Tick` for keep-alive ticks (an empty
  4-byte-prefixed frame, per the tick convention in
  `dist_util.erl`).
- `pub fn Connection::send(&mut self, msg: DistMessage) -> Result<Vec<u8>, DistError>`
  -- encodes a typed control message into a length-prefixed
  frame ready for the adapter to write. The bytes include the
  4-byte big-endian length, the appropriate header byte for
  the negotiated state -- `'D'` followed by atom-cache update
  entries when `DFLAG_DIST_HDR_ATOM_CACHE` is on (see the
  atom-cache section below), or the `'p'` PASS_THROUGH header
  byte when both cache and fragments are off (per
  `external.c:407-411`) -- the encoded control tuple, and
  (where applicable) the encoded message payload. The decoder
  accepts the following inbound shapes (`body[0]` after the
  4-byte length prefix):
  - `[131, 'D', ...]` -- canonical atom-cache header
    (VERSION_MAGIC + `DIST_HEADER`); `N == 0` yields no
    translation table, `N > 0` walks the atom-cache flag and
    new-entry fields per `erl_ext_dist.md:108-189`. This is
    what real OTP nodes emit when
    `DFLAG_DIST_HDR_ATOM_CACHE` is negotiated.
  - `['p', 131, ...]` -- legacy `PASS_THROUGH` header. What
    real OTP nodes emit when neither atom cache nor fragments
    are negotiated, per `external.c:407-411`.
  - `[131, 'E', ...]` / `[131, 'F', ...]` -- canonical
    `DIST_FRAG_HEADER` / `DIST_FRAG_CONT` shapes. The
    `DIST_FRAG_HEADER('E')` tag *replaces* the
    `[131, 'D']` (VERSION_MAGIC + `DIST_HEADER`) prefix of a
    non-fragmented frame -- the `'E'` and `'D'` branches are
    mutually exclusive (`external.c:456` vs `:458`), so the
    `NumberOfAtomCacheRefs` byte follows the 8-byte FragmentId
    DIRECTLY (`external.c:440-460`; `erl_ext_dist.md`
    §Fragments START table). There is NO nested `131 'D'`
    inside a fragment; emitting one makes C BEAM reject the
    frame as a "corrupted distribution header". Consumed by
    the in-`feed_bytes` reassembler when `DFLAG_FRAGMENTS`
    was negotiated; routed through `DistEvent::FragmentFrame`
    otherwise (safety-valve path -- see
    `DistEvent::FragmentFrame` docs).
  - `['D', 0x00, ...]` -- bare `DIST_HEADER` with `N == 0` and
    no preceding VERSION_MAGIC. Treated as equivalent to
    `[131, 'D', 0x00, ...]`; the decoder skips the version
    prefix since the header path strips it (per
    `erl_ext_dist.md:108-114`). Forward-compatibility hook
    for implementations that omit VERSION_MAGIC on the
    zero-entry header; real OTP nodes do not emit this shape,
    but our decoder accepts it.
  - `['D', N, ...]` with `N > 0` -- bare `DIST_HEADER` with
    non-zero cache entries and no preceding VERSION_MAGIC.
    Routes through the normal atom-cache header path; only
    valid when `DFLAG_DIST_HDR_ATOM_CACHE` is negotiated.
    Same forward-compat posture as the zero-entry bare shape.
  - `['E', ...]` / `['F', ...]` -- bare fragment tags with no
    preceding VERSION_MAGIC. Emitted as
    `DistEvent::FragmentFrame` (skip path); not reassembled.
    Real OTP nodes do not emit this shape; the decoder accepts
    it for the same forward-compat reason as the bare `'D'`
    shapes.
  Encoder side: the `send()` path always emits the canonical
  `[131, 'D', ...]` / `['p', 131, ...]` shape per the
  negotiated flag set; the bare-tag shapes are decoder-only.
- `pub fn Connection::send_tick(&mut self) -> [u8; 4]`
  -- emits a keepalive tick frame (4 bytes of zero;
  `dist_util.erl`'s tick convention). The adapter's timer
  wheel calls this on its tick interval; the state machine
  itself owns no clock.

The state-machine shape diverges from `erly-epmd`'s
free-function pair shape because the handshake is genuinely
multi-step: the wire exchange is a sequence of distinct
messages with intermediate state (`send_name` ->
`recv_status` -> `recv_challenge` -> `send_challenge_reply` ->
`recv_challenge_ack` for the initiator; the symmetric variant
for the acceptor). A streaming `feed_bytes` driver mirrors the
`gen_statem`-style transitions in OTP's `dist_util` more
faithfully than a sequence of free functions could.

### Identity types

- `HandshakeIdentity { node_name: NodeName, creation: u32, role: HandshakeRole }`
  -- the local identity the handshake announces. ADR 0012
  accepts creation=0 as a valid wire-format value (OTP emits
  it for local-encoding fast paths); this type does not enforce
  non-zero and trusts the caller to pass an EPMD-assigned
  non-zero creation in distribution context. `role` is
  `Initiator` or `Acceptor`; the wire-shape rules differ
  slightly between them. `set_creation(u32)` replaces the
  creation post-construction: the EPMD-assigned value is unknown
  when the identity is first built, so an adapter constructs with
  a placeholder and adopts the registration creation after the
  `ALIVE2` round trip (the `net_kernel:set_node` analogue --
  `erly-erldist-tokio::bind` is the caller).
- `NodeName` from `erly-symbols`. Validates `name@host` shape
  at construction; the handshake never sees a malformed node
  name on the wire because the wire bytes are validated at
  parse time and the typed `NodeName` exposes them as
  `node.name()` and `node.host()`.
- `Pid`, `Port`, `Reference` from `erly-symbols`. Surfaced on
  every control message that carries an identity (`SEND`'s
  `ToPid`, `LINK`'s `FromPid`/`ToPid`, `MONITOR_P`'s `Ref`,
  etc.).
- `Term` from `erly-etf`. The post-handshake message-payload
  side uses ETF directly: control tuples are a fixed set of
  shapes (each variant a `DistMessage` enum case below) but
  message payloads are arbitrary `Term` values per
  `erl_dist_protocol.md`'s message-protocol section.
- `DFlags` -- a typed wrapper around the 64-bit capability
  flag word (`u64` underneath; `pub fn contains(self, flag:
  DFlag) -> bool`). Construction is `DFlags::default()` for
  the recommended outgoing set (mirroring `DFLAG_DIST_DEFAULT`
  in `dist.h`); flags can be added or removed for testing.
  The 64-bit width matches the new-handshake `'N'` message
  format.

### Re-exports

```text
pub use erly_etf::{DecodeError, Term, TermDescription};
pub use erly_symbols::{Atom, NodeName, Pid, Ref};
```

All seven appear on this crate's own public surface -- `Term` as the
`SEND` payload, the identity types on every control message,
`NodeName` on `Handshake::initiate`, `DecodeError` as
`DistError::EtfDecode`'s `#[source]`, and `TermDescription` on the
malformed-shape error variants. `MonitorTarget` is already re-exported
from `message` per ADR 0004. Nameable from this crate's root so an
adapter author needs no direct `erly-etf` / `erly-symbols` dependency
to spell what the protocol hands them.

### Handshake state shape

```text
Handshake {
    role: HandshakeRole,                  // Initiator | Acceptor
    state: HandshakeState,                // see below
    local: HandshakeIdentity,
    peer_name: Option<NodeName>,          // known up-front for Initiator
    peer_creation: Option<u32>,           // filled by recv_challenge/recv_name
    peer_flags: Option<DFlags>,           // filled by recv_challenge/recv_name
    cookie: String,                       // owned per-handshake
    defer_accept_cookie: bool,            // consumed at the cookie query event
    pending_accept_cookie: Option<PendingAcceptCookie>, // original name/alive continuation
    challenge_sent: Option<u32>,          // holds local challenge during send, then peer's challenge
                                          // after recv_challenge (local value consumed before overwrite)
    buffer: Vec<u8>,                      // partial-frame accumulator
}
```

`HandshakeState` is a sum over the wire stages, mirroring
`dist_util.erl`:

```text
enum HandshakeState {
    // Initiator path
    AwaitingStatus,                       // sent send_name, awaiting recv_status
    AwaitingAliveDecision,                // recv_status "alive"; paused for resolve_alive
    AwaitingDynamicNameDecision,          // recv_status "named:"; paused for admission
    AwaitingChallenge,                    // status ok, awaiting recv_challenge
    AwaitingChallengeAck,                 // sent send_challenge_reply
    // Acceptor path
    AwaitingName,                         // start; awaiting recv_name
    AwaitingDynamicNameAssignment,        // DFLAG_NAME_ME; await assigned name
    AwaitingCookieSelection,              // await typed adapter cookie selection
    AwaitingAliveReply,                   // sent "alive" (up_pending); awaiting reply
    AwaitingChallengeReply,               // sent send_challenge, awaiting reply
    AwaitingPendingResolution,            // up_pending: challenge_reply valid; await resolve_pending()
    // Terminal
    Complete,
    Failed(DistError),
}
```

### `HandshakeEvent`

`CookieSelection { peer: NodeName }` pauses at the final-name boundary. The
adapter resumes it once through `resolve_accept_cookie`; cancellation drops
the handshake rather than publishing a late result into a new connection.


- `WriteBytes(Vec<u8>)` -- the adapter must write these bytes
  to the socket. Multiple writes per `feed_bytes` call are
  possible (e.g. a status `ok` plus a follow-up
  `send_challenge`).
- `HandshakeComplete { peer: PeerInfo, negotiated_flags: DFlags }`
  -- the handshake succeeded. `PeerInfo { name: NodeName,
  creation: u32 }` carries the peer identity: `name` is parsed
  via `NodeName::parse` (validated as a syntactically correct
  node name); `creation` is read verbatim from the wire (ADR
  0012 accepts creation=0). Negotiated
  flags are the bitwise AND of local and peer flags after
  `expand_mandatory_25_flag` (`dist_util.erl`).
- `DynamicNameProposed { name: NodeName, creation: u32 }`
  -- the acceptor returned a concrete local identity for a
  `DFLAG_NAME_ME` request. The pair is validated but not yet
  adopted. The caller resolves it explicitly before any
  challenge reply can be emitted; see `resolve_dynamic_name`.
- `AuthFailed { stage: AuthStage }` -- authentication failed
  while computing or comparing the digest in
  `recv_challenge_reply` or `recv_challenge_ack`. The state
  transitions to `Failed`; a terminal `Closed` event follows so
  adapters relying on `Closed` for teardown receive the same
  signal on auth failures as on protocol failures.
- `CookieEncodingError { stage: AuthStage }` -- local cookie
  characters could not be represented as Latin-1 bytes for OTP's
  `gen_digest/2` algorithm. Emitted before `AuthFailed` and
  `Closed`, so operators can distinguish a local cookie encoding
  problem from a peer digest mismatch.
- `UnsupportedVersion { peer_supports: Option<u16> }` -- the
  peer's `send_name` shape was the legacy `'n'` packet. v0.1
  rejects this (we target dist version 6, OTP 23+; legacy
  `'n'` is from OTP 22 or earlier and is out of scope per
  the roadmap).
- `MissingMandatoryFlag { flag: DFlag }` -- the peer did not
  set a flag we require. The mandatory set is OTP's full
  `DFLAG_DIST_MANDATORY` (= `DFLAG_DIST_MANDATORY_25 |
  DFLAG_DIST_MANDATORY_26`, `dist.h:80-98`), checked after
  `expand_mandatory_25_flag` so the OTP-25 digest shorthand
  is honored. One event per missing flag; when any flag is
  missing the terminal error is
  `DistError::MandatoryFlagsMissing { missing: DFlags }` and
  the state transitions to `Failed`.
- (No `BadCapabilities` event.) Rejectable flags per
  `dist.h`'s `DFLAG_DIST_REJECTABLE` are masked out via the
  `peer & local` negotiation, never raised as a fault. With
  atom cache now in scope, our outgoing flag set includes
  `DFLAG_DIST_HDR_ATOM_CACHE`, so the cache engages whenever
  the peer also sets it; if a peer clears the flag, the
  protocol falls back to pass-through. `DFLAG_FRAGMENTS` is
  asserted in our outgoing set; outbound messages exceeding
  64 KiB are split into `'E'`/`'F'` frames, and inbound
  fragments are reassembled before delivery.
- `StatusAlive { peer: NodeName }` -- the initiator received
  `send_status("alive")` from the acceptor, meaning an existing
  connection from this node is already active on the acceptor
  side. The state machine pauses at
  `HandshakeState::AwaitingAliveDecision`; the adapter calls
  `Handshake::resolve_alive(true)` to claim/replace the existing
  connection (emits `WriteBytes("strue")`) or `resolve_alive(false)`
  to decline (emits `WriteBytes("sfalse")`).
- `AcceptorUpPending { peer: PeerInfo }` -- the acceptor entered
  the up_pending simultaneous-connect path: it has sent
  `send_status("alive")` to the initiator and is waiting for a
  reply. Emitted after `Handshake::mark_up_pending` was set and
  `recv_name` was processed. State transitions to
  `HandshakeState::AwaitingAliveReply`; the state machine handles
  the reply automatically. The adapter uses this event for
  observability. Reference: `dist_util.erl` `do_alive/1` ~385-388.
- `WaitPending { peer_name: NodeName }` -- challenge_reply has
  been validated on the up_pending path; the state machine is
  paused at `HandshakeState::AwaitingPendingResolution` waiting
  for the caller to coordinate teardown of the old connection
  before the wire-level ack is sent. The adapter must call
  `Handshake::resolve_pending()` once coordination is complete;
  `resolve_pending` emits `WriteBytes(ack)` +
  `HandshakeComplete` and transitions to `Complete`.
  `peer_name` mirrors the `Node` argument in OTP's
  `{wait_pending, Node}` kernel message.
  Reference: `dist_util.erl:237-240` (up_pending branch before
  `send_challenge_ack`) and `dist_util.erl:371-381`
  (`wait_pending/1`).
- `Closed { reason: CloseReason }` -- the peer closed the
  connection mid-handshake. `CloseReason` is `Eof`,
  `Truncated`, or `ProtocolError(DistError)`.

### Post-handshake message shapes

`DistMessage` is the closed enumeration of control-message
tuples we encode and decode, one variant per `enum dop` value
in `dist.h` that v0.1 supports. The ETF payload of each
control tuple is a fixed shape per
`erl_dist_protocol.md`'s control-message section;
`DistMessage` carries the shape directly, with `Pid` /
`Port` / `Reference` / `Atom` typed fields and `Term` for
free-form content.

v0.1 supports the following control-message variants
(grouped by phase in which OTP introduced them):

- **OTP-22-and-earlier baseline.** `Link { from: Pid, to: Pid }`
  (op 1), `Send { to: Pid, message: Term, trace_token:
  Option<Term> }` (op 2; the `Unused` slot in `{2, Unused,
  ToPid}` is sent as `nil` and ignored on decode), `Exit {
  from: Pid, to: Pid, reason: Term, trace_token: Option<Term> }`
  (op 3; pre-`PAYLOAD_EXIT` shape), `RegSend { from: Pid,
  to_name: Atom, message: Term, trace_token: Option<Term> }`
  (op 6), `GroupLeader { from: Pid, to: Pid }` (op 7),
  `Exit2 { from: Pid, to: Pid, reason: Term, trace_token:
  Option<Term> }` (op 8), `MonitorP { from: Pid, to:
  MonitorTarget, ref_: Reference }` (op 19), `DemonitorP {
  from: Pid, to: MonitorTarget, ref_: Reference }` (op 20),
  `MonitorPExit { from: MonitorTarget, to: Pid, ref_:
  Reference, reason: Term }` (op 21). `MonitorTarget` is
  `Pid(Pid)` or `Name(Atom)`. The trace-token fields are
  populated when the `_TT` opcode form arrived on the wire
  (ops 12, 13, 16, 18 respectively); see the trace-token
  subsection below.
- **OTP-22 PAYLOAD variants** (selected when
  `DFLAG_EXIT_PAYLOAD` is negotiated, which
  `DFLAG_DIST_DEFAULT` includes): `PayloadExit { from: Pid,
  to: Pid, reason: Term, trace_token: Option<Term> }`
  (op 24), `PayloadExit2 { from: Pid, to: Pid, reason: Term,
  trace_token: Option<Term> }` (op 26),
  `PayloadMonitorPExit { from: MonitorTarget, to: Pid,
  ref_: Reference, reason: Term }` (op 28). v0.1 emits
  these (preferred over the non-PAYLOAD variants when the
  flag is negotiated, per the OTP 22 guidance in
  `erl_dist_protocol.md`); on decode we accept either
  shape and surface the parsed message. The trace-token
  fields are populated when the `_TT` opcode form arrived
  (ops 25, 27 respectively); `DOP_PAYLOAD_MONITOR_P_EXIT`
  has no `_TT` sibling in `dist.h`.
- **OTP-23 unlink protocol** (`DFLAG_UNLINK_ID`, mandatory
  in OTP 26): `UnlinkId { id: u64, from: Pid, to: Pid }`
  (op 35), `UnlinkIdAck { id: u64, from: Pid, to: Pid }`
  (op 36).
- **OTP-21 SEND_SENDER** (selected when `DFLAG_SEND_SENDER`
  is negotiated): `SendSender { from: Pid, to: Pid,
  message: Term, trace_token: Option<Term> }` (op 22). Per
  the OTP guidance "once a `SEND_SENDER` has been sent, no
  more `SEND` will be sent in the same direction", v0.1
  emits `SendSender` exclusively when the flag is
  negotiated and accepts both shapes on decode. The
  trace-token field is populated when the `_TT` opcode form
  arrived (op 23).
- **OTP-24 alias send** (`DFLAG_ALIAS`): `AliasSend { from:
  Pid, alias: Reference, message: Term, trace_token:
  Option<Term> }` (op 33). The canonical OTP
  `gen_server`-reply path for alias-tagged `From` values:
  `gen.erl:549-550` does `Alias ! {Tag, Reply}` where
  `Tag = [alias|Alias]`, so any `gen_call` reply (including
  `rpc:call`) from a real BEAM peer arrives via this op.
  Wire shape: `{33, FromPid, AliasRef}` + ETF payload, per
  `erts/emulator/beam/dist.c:1675-1681` (emit) and
  `dist.c:2555-2576` (receive). v0.1 sets `DFLAG_ALIAS` in
  `DFlags::default()` so OTP-side replies route here. The
  trace-token field is populated when the `_TT` opcode
  form arrived (op 34).

- **OTP-23 SPAWN family** (selected when `DFLAG_SPAWN` is
  negotiated; bit 32 per `dist.h:64`): `SpawnRequest {
  request_id: Reference, from: Pid, group_leader: Pid,
  module: Atom, function: Atom, arity: u32, arg_list: Term,
  options: SpawnOptList, trace_token: Option<Term> }`
  (op 29 `DOP_SPAWN_REQUEST`; the `_TT` form op 30
  `DOP_SPAWN_REQUEST_TT` decodes to the same variant with
  `trace_token: Some(_)` populated and encodes as the
  `_TT` op when `Some`). `SpawnReply { request_id:
  Reference, to: Pid, flags: SpawnReplyFlags, result:
  SpawnResult, trace_token: Option<Term> }` (op 31
  `DOP_SPAWN_REPLY`; op 32 `DOP_SPAWN_REPLY_TT` likewise).
  Tuple shapes verbatim from
  `~/github/erlang/otp/erts/emulator/beam/dist.c:1847-1848`
  (request emit) and `dist.c:1889-1890` (reply emit); the
  receiving-node validation + spawn dispatch path is
  `dist.c:2884-3009`. `SpawnReplyFlags` carries the
  `link_setup` (bit 0) and `monitor_setup` (bit 1) bits
  from the on-wire flag integer. `SpawnResult` is
  `Spawned(Pid)` for success or `Error(Atom)` for a typed
  failure (`'badarg'`, `'noproc'`, `'system_limit'`, etc.
  per the receiving-node validation paths). `SpawnOption`
  is the enumeration of option *elements* the requester
  passes, and `SpawnOptList` is the `Opts` field as a whole:

  ```text
  pub enum SpawnOption {
      Link,
      Monitor,
      Priority(Atom),                              // 'low' | 'normal' | 'high' | 'max'
      MaxHeapSize(u64),                            // integer form only; map form -> Other
      Other(Term),                                 // unmodelled shape; verbatim pass-through
  }

  pub struct SpawnOptList {                        // private fields
      // options:       Vec<SpawnOption>
      // improper_tail: Option<Term>
  }

  impl SpawnOptList {
      pub fn proper(options: Vec<SpawnOption>) -> Self;
      pub fn improper(options: Vec<SpawnOption>, tail: Term) -> Self;
      pub fn options(&self) -> Result<&[SpawnOption], &Term>;
      pub fn into_options(self) -> Result<Vec<SpawnOption>, Term>;
      pub fn improper_tail(&self) -> Option<&Term>;
      pub fn is_proper(&self) -> bool;
  }

  impl From<Vec<SpawnOption>> for SpawnOptList;    // == SpawnOptList::proper
  ```

  `SpawnOption::Other` carries the raw `Term` for shapes this
  crate does not model so the encoder can round-trip what the
  decoder saw, preserving forward-compat with options OTP adds.
  The encoder
  only emits these variants when `DFLAG_SPAWN` is negotiated;
  if a caller attempts `Connection::send(SpawnRequest { .. })`
  on a connection where the flag was not agreed, the call
  returns `DistError::FeatureNotNegotiated { flag: DFlag::Spawn }`.

  OTP recognises the following spawn options per
  `erts_parse_spawn_opts` at
  `~/github/erlang/otp/erts/emulator/beam/erl_process.c:12222-12433`:
  `link`, `monitor`, `{priority, low|normal|high|max}`,
  `{async_dist, true|false}`, `{message_queue_data,
  on_heap|off_heap}`, `{min_heap_size, _}`, `{max_heap_size, _}`,
  `{min_bin_vheap_size, _}`, `{fullsweep_after, _}`,
  `{scheduler, _}`, `{reply, _}`, `{reply_tag, _}`, and the
  tuple forms of `{link, _}` / `{monitor, _}`. Note what is
  *not* there: `{group_leader, _}` is not a spawn option at all
  -- the group leader travels in the dedicated control-tuple
  field -- so a peer sending one gets `badopt` back. v0.1
  surfaces the commonly used shapes (`Link`, `Monitor`,
  `Priority(_)`, `MaxHeapSize(_)`) as named variants and routes
  everything else through `Other(Term)` for forward-compat. Tool
  builders needing a specific option (e.g. `async_dist` for
  fire-and-forget cluster control) construct `Other(...)` with
  the literal term; a future release adds named variants when a
  caller surfaces.

  **Decoding the `Opts` field never fails.** An option element
  this crate does not model -- an unknown key, a `{priority, V}`
  whose `V` is not an atom, the map form of `{max_heap_size, _}`
  that `erts_max_heap_size` accepts (`erl_gc.c:3794`) -- is a
  well-formed term carrying a shape we do not type, not bytes we
  cannot parse, so it becomes `Other(Term)` verbatim. Likewise
  an improper `Opts` list, or an `Opts` field that is not a list
  at all, is carried on `SpawnOptList` rather than failing the
  control-message decode. Consecutive ETF `LIST_EXT` segments with
  a final `nil` tail are one proper list; the decoder follows every
  segment before deciding whether the final tail is improper. This
  mirrors where OTP draws the line:
  `erts_parse_spawn_opts` returns `-1` for an option it does not
  accept and `1` for a non-`nil` tail
  (`erl_process.c:12425-12427`, the only positive value it can
  return), and `dist.c:2931-2935` folds *every* non-zero return
  into a `spawn_reply` carrying `badopt` while keeping the
  connection -- making its `if (opts_error > 1) goto
  invalid_message` guard unreachable. `invalid_message`, which
  does drop the connection, is reserved for structural faults:
  wrong control-tuple arity, a non-external ref or pid, a
  malformed MFA. Those still surface as
  `DistError::BadFraming`.

  `SpawnOptList`'s fields are private and `options()` returns
  `Result<&[SpawnOption], &Term>` so that reaching the option
  sequence forces a caller past the improper case rather than
  letting it slip by unread; the elements decoded before an
  improper tail are deliberately unreachable, matching OTP,
  which discards its parse on hitting one. The `From<Vec<
  SpawnOption>>` impl is the sender-side construction path,
  where a proper list is the only correct choice.

  **`_TT` trace-token wire shape** (verified at
  `dist.c:1873-1879` for the emit side and `dist.c:2884-2890`
  for the receive side): `DOP_SPAWN_REQUEST_TT` encodes as
  `{30, Ref, From, GL, MFA, Opts, Token}` -- a 7-tuple where
  the seventh element is the sequential-trace token. The
  scope-doc surface treats the token opaquely (`Option<Term>`
  carrying the decoded ETF term); it is not interpreted at
  the dist layer. `DOP_SPAWN_REPLY_TT` (op 32) follows the
  same pattern: `{32, ReqRef, To, Flags, Result, Token}` per
  the `erts_dsig_send_spawn_reply` emit logic at
  `dist.c:1881-1928`. The opaque-`Term` treatment is the
  right shape for v0.1 because the spawn-side caller (the
  receiving node's process) treats the token opaquely too;
  callers running their own sequential-trace inspector
  surface the token typed via a future `erly-seqtrace` shape.

### Trace-token (`_TT`) opcode enumeration

`dist.h:140-183` defines a `_TT` counterpart for several
control-message opcodes. Each `_TT` shape is the non-TT tuple
with one extra trailing element: the sequential-trace token
term. v0.1 handles every `_TT` opcode `dist.h` enumerates;
the codec collapses each `_TT` opcode onto the same
`DistMessage::*` variant as its non-TT sibling, with the
trace token carried as a pass-through `trace_token:
Option<Term>` field.

- **Decode.** `_TT` opcode -> non-TT variant with
  `trace_token: Some(decoded_token)`. Non-TT opcode ->
  non-TT variant with `trace_token: None`. The token term
  is decoded as opaque ETF; the dist layer never inspects
  its shape.
- **Encode.** `trace_token: Some(_)` -> emit the `_TT`
  opcode form. `trace_token: None` -> emit the non-TT
  form. The encoder never invents a token; it only honours
  what the caller supplied.

Per-opcode mapping (all in scope for v0.1):

- `DOP_SEND_TT` (12) -> `DistMessage::Send` with
  `trace_token: Some(_)`. Wire shape `{12, Unused, ToPid,
  Token}` + payload, per `dist.c` `dop_send_tt` emit logic.
- `DOP_EXIT_TT` (13) -> `DistMessage::Exit` with
  `trace_token: Some(_)`. Wire shape `{13, FromPid, ToPid,
  Token, Reason}`.
- `DOP_REG_SEND_TT` (16) -> `DistMessage::RegSend` with
  `trace_token: Some(_)`. Wire shape `{16, FromPid, Unused,
  ToName, Token}` + payload.
- `DOP_EXIT2_TT` (18) -> `DistMessage::Exit2` with
  `trace_token: Some(_)`. Wire shape `{18, FromPid, ToPid,
  Token, Reason}`.
- `DOP_SEND_SENDER_TT` (23) -> `DistMessage::SendSender`
  with `trace_token: Some(_)`. Wire shape `{23, FromPid,
  ToPid, Token}` + payload.
- `DOP_PAYLOAD_EXIT_TT` (25) -> `DistMessage::PayloadExit`
  with `trace_token: Some(_)`. Wire shape `{25, FromPid,
  ToPid, Token}` + payload-carried reason.
- `DOP_PAYLOAD_EXIT2_TT` (27) -> `DistMessage::PayloadExit2`
  with `trace_token: Some(_)`. Wire shape `{27, FromPid,
  ToPid, Token}` + payload-carried reason.
- `DOP_SPAWN_REQUEST_TT` (30) -> `DistMessage::SpawnRequest`
  with `trace_token: Some(_)`. Wire shape per the SPAWN
  family entry above.
- `DOP_SPAWN_REPLY_TT` (32) -> `DistMessage::SpawnReply`
  with `trace_token: Some(_)`. Wire shape per the SPAWN
  family entry above.
- `DOP_ALIAS_SEND_TT` (34) -> `DistMessage::AliasSend`
  with `trace_token: Some(_)`. Wire shape `{34, FromPid,
  Alias, Token}` + payload, per `dist.c:1675-1681` emit
  logic (the trace-token form adds the trailing token
  element).

`DOP_PAYLOAD_MONITOR_P_EXIT` (28) has no `_TT` sibling per
`dist.h:169` and so `PayloadMonitorPExit` has no
`trace_token` field. `DOP_ALTACT_SIG_SEND` (37) carries its
sequential-trace token via the
`ERTS_DOP_ALTACT_SIG_FLG_TOKEN` flag bit (`dist.h:189`)
rather than a separate opcode; `DistMessage::AltactSigSend`
exposes this as the `trace_token` field on the variant (present
when the flag bit is set, absent otherwise).

The trace token is **pass-through only**: the codec
preserves what arrived (decode) and emits what the caller
supplied (encode). The dist layer does not interpret the
token's contents. A caller wiring distributed tracing on
top of erly-erldist (or erly-node-blocking) extracts the token
from the `DistMessage` variant and routes it however the
caller's tracing model requires; the typed
`erly-seqtrace` shape that decodes the canonical token
tuple `{Flags, Label, Serial, From, LastCnt}` per
`seq_trace.erl` is a future crate, not v0.1 scope here.

  **`SpawnReply` flags wire encoding** (verified at
  `dist.h:185-186`): `ERTS_DIST_SPAWN_FLAG_LINK` is bit 0
  (mask `0x1`), `ERTS_DIST_SPAWN_FLAG_MONITOR` is bit 1
  (mask `0x2`). `SpawnReplyFlags` carries these two bits as
  named fields; remaining bits in the flag word are reserved
  and round-trip as a `u64` to preserve forward-compat.

The following control-message variants are deliberately
**out of scope** for v0.1 (see Out of scope):

- `Unlink` (op 4, obsolete since OTP 26),
- `NodeLink` (op 5, ancient).

The full `_TT` trace-token opcode set (ops 12, 13, 16, 18,
23, 25, 27, 30, 32, 34) is in scope for v0.1, handled as
pass-through `trace_token: Option<Term>` fields on the
matching `DistMessage::*` variants per the trace-token
subsection above. `AltactSigSend` (op 37) is also in scope
and implemented; its trace token is carried as a flag bit on
the opcode rather than a separate `_TT` variant.

Unknown and obsolete opcodes are fatal, matching OTP. An
unrecognised op decodes to `DistError::BadOp { op }`, which the
`feed_bytes` loop surfaces as `DistEvent::BadFrame` and marks the
connection failed -- OTP routes the same ops through `goto
invalid_message` -> `erts_kill_dist_connection`. This covers op 4
(`DOP_UNLINK`, obsolete since OTP 26's mandatory unlink-id
protocol) and op 5 (`NodeLink`, marked "was here, can be reused"
in OTP's `enum dop` at `dist.h`). We do not *emit* unsupported ops.

### Atom cache support (`DFLAG_DIST_HDR_ATOM_CACHE`)

When the flag is negotiated, the `Connection` state machine
maintains two per-peer atom caches: an outbound cache (atoms
we've taught the peer) and an inbound cache (atoms the peer
has taught us). The 2048-slot cache table mirrors
`ERTS_ATOM_CACHE_SIZE` at
`~/github/erlang/otp/erts/emulator/beam/external.h:102`; the
hash modulus used to map an atom to a slot is the prime
`ERTS_USE_ATOM_CACHE_SIZE = 2039` per
`~/github/erlang/otp/erts/emulator/beam/external.c:211`.
Per-message cache-update emission logic lives at
`~/github/erlang/otp/erts/emulator/beam/external.c:389-462`
(see `erts_encode_ext_dist_header_setup`).
References: `DFLAG_DIST_HDR_ATOM_CACHE` at
`~/github/erlang/otp/erts/emulator/beam/dist.h:43` (bit
`0x2000`); on-wire header format at
`~/github/erlang/otp/erts/doc/guides/erl_ext_dist.md:108-189`.

Encoder path: before encoding a message containing atoms,
the state machine scans the message for atoms, populates a
per-message cache map (up to
`ERTS_MAX_INTERNAL_ATOM_CACHE_ENTRIES` = 255 entries per
message, per `external.h:120`), emits the distribution
header carrying the cache-update entries and flag bits per
the half-byte layout, and encodes the message body using
`ATOM_CACHE_REF` (tag 82) for cached atoms and full atom
encoding for newly-introduced ones. Atom collection and
substitution include bare atoms, container members, native
record metadata, and structured atom fields in Pids, Ports,
References, Exports, and NewFuns.

Outbound traversal is stack-safe for arbitrary owned-term nesting:
the native-record capability scan, first-seen atom collection, and
cache-aware body encoder use explicit continuation frames, while the
pass-through path delegates to `erly-etf`'s iterative encoder.
Auxiliary traversal state is proportional to nesting depth, not the
width of flat tuples, lists, or maps; leaf-only compounds use direct
loops. The traversals preserve protocol-visible first-seen order:
tuple members; list members then tail; map key then value in pair
order; native-record module, name, field names, then field values;
identity node atoms; export module then function; and new-fun module,
creator node, then free variables. Cache-aware lists use the same
canonical selection as ordinary ETF (`NIL_EXT` for the empty proper
list, `STRING_EXT` for proper byte lists through 65,535 elements, and
`LIST_EXT` otherwise). An installed `TrafficObserver` does not change
the stack guarantee because the observer-only `DistMessage` copy uses
`Term`'s iterative clone. The observer callback's own implementation
remains the caller's responsibility.

**Header flag-byte layout** (verified at
`external.c:201-208` and the decoder at `external.c:1003-1018`).
The header carries one half-byte (nibble) per atom cache
update, packed two-per-byte. Each nibble's layout:

- **Bit 3 (high bit, mask `0x8`): `NewCacheEntryFlag`.** Set
  if this cache slot is being newly populated by this message;
  cleared if the slot is being referenced as already populated.
- **Bits 0-2 (low three bits, mask `0x7`): `SegmentIndex`.**
  The upper three bits of the 11-bit cache index
  (`cix = (SegmentIndex << 8) | InternalSegmentIndex`).

After all per-atom nibbles, the *last* nibble of the flag
byte sequence carries the `LongAtoms` flag in bit 0 (mask
`0x1`): when set, atom text in this header is prefixed by a
2-byte length; when clear, by a 1-byte length. The flag is
per-message (set when any atom in the message has text
length > 255 bytes). Verified at `external.c:1015-1017`
(decoder) and `external.c:416` (encoder).

Decoder path: parse the distribution header to extract cache
updates (populate the inbound cache), then decode the message
body resolving `ATOM_CACHE_REF` (tag 82) indices to atoms via
the inbound cache.

The state machine exposes cache observability via
`Connection::atom_cache_stats() -> AtomCacheStats` (entries
per direction, hit/miss counts):

```text
pub struct AtomCacheStats {
    pub inbound_entries: u16,                      // 0..=2048
    pub outbound_entries: u16,                     // 0..=2048
    pub inbound_hits: u64,
    pub inbound_misses: u64,
    pub outbound_hits: u64,
    pub outbound_misses: u64,
}

pub enum AtomCacheError {
    Truncated { position: usize, needed: usize }, // short read mid-header
    UnknownCacheSlot { cix: u16 },                 // header references an untaught slot
    DuplicateNewEntry { cix: u16 },                // header marks slot new twice in one message
    OverflowEntries { count: u16 },                // > ERTS_MAX_INTERNAL_ATOM_CACHE_ENTRIES (defense-in-depth)
    InvalidCacheIndex { cix: u16 },                // cix >= CACHE_SIZE (defense-in-depth)
    InvalidAtomText { cix: u16 },                  // new-entry bytes are not valid UTF-8
}
```

`AtomCacheError` surfaces inside `DistError::AtomCache { source }`
on the decoder side; the state transitions to `Failed` and the
adapter closes the socket (an atom-cache desync is a protocol
error the peer cannot reasonably recover from on the same
channel).

Per `DFLAG_DIST_HDR_ATOM_CACHE` (bit `0x2000`): the flag must
be present in both directions for the cache to engage. If
either side clears it, the protocol falls back to the `'p'`
PASS_THROUGH header path that the rest of this scope doc
documents. `DFlags::default()` sets `DFLAG_DIST_HDR_ATOM_CACHE`
in our outgoing flag set; callers can clear it via
`DFlags::default().clear(DFlag::DistHdrAtomCache)` for testing or for
deployments that prefer the simpler pass-through path.

### `DFlag` coverage

Every flag bit in `dist.h` is classified here (verified
against `~/github/erlang/otp/erts/emulator/beam/dist.h:30-70`):

**Mandatory and asserted in our outgoing set** (failure to
see in peer's set fires `MissingMandatoryFlag` /
`FlagNegotiationFailed`):

- `DFLAG_EXTENDED_REFERENCES` (`0x04`), `DFLAG_FUN_TAGS`
  (`0x10`), `DFLAG_EXTENDED_PIDS_PORTS` (`0x100`),
  `DFLAG_EXPORT_PTR_TAG` (`0x200`), `DFLAG_BIT_BINARIES`
  (`0x400`), `DFLAG_NEW_FLOATS` (`0x800`), `DFLAG_UTF8_ATOMS`
  (`0x10000`), `DFLAG_MAP_TAG` (`0x20000`),
  `DFLAG_BIG_CREATION` (`0x40000`), `DFLAG_NEW_FUN_TAGS`
  (`0x80`), `DFLAG_HANDSHAKE_23` (`0x1000000`) -- the
  `DFLAG_DIST_MANDATORY_25` set per `dist.h:80-90`.
- `DFLAG_V4_NC` (`(0x4 << 32)`), `DFLAG_UNLINK_ID`
  (`0x2000000`) -- the `DFLAG_DIST_MANDATORY_26` set per
  `dist.h:93-94`.

**Asserted in our outgoing set and used opportunistically**
(disabled in negotiated set if peer clears, no fault):

- `DFLAG_DIST_HDR_ATOM_CACHE` (`0x2000`) -- in scope; the
  atom-cache path engages when both sides set the flag.
  Rejectable per `dist.h:129-132`.
- `DFLAG_SEND_SENDER` (`0x80000`) -- in scope; routes
  `Send` -> `SendSender` (op 22) when negotiated.
- `DFLAG_EXIT_PAYLOAD` (`0x400000`) -- in scope; routes
  `Exit` -> `PayloadExit` (op 24) and friends when
  negotiated.
- `DFLAG_SPAWN` (`(0x1 << 32)`) -- in scope; gates the
  SPAWN family (ops 29-32). `FeatureNotNegotiated` fires on
  encode if the flag was not agreed.
- `DFLAG_ALIAS` (`(0x8 << 32)`) -- in scope; routes
  `gen_server`-reply traffic to `AliasSend` (op 33) when
  negotiated.
- `DFLAG_SMALL_ATOM_TAGS` (`0x4000`) -- ETF-layer concern;
  `erly-etf` accepts both small and full atom tags
  unconditionally on decode and emits whichever is shorter
  on encode.
- `DFLAG_BIG_SEQTRACE_LABELS` (`0x100000`) -- ETF-layer
  concern (allows arbitrary terms as seqtrace labels);
  `erly-etf` does not constrain the shape.
- `DFLAG_UNICODE_IO` (`0x1000`) -- I/O-translation concern,
  set for parity with OTP defaults; no wire-shape impact at
  the dist layer (callers translating to/from binary IO
  handle it).
- `DFLAG_MANDATORY_25_DIGEST` (`0x4000000`) -- a *signal*
  that the peer asserts the OTP-25 mandatory set; does not
  change the MD5 digest algorithm (see "Notes on design
  choices"). Asserted in our outgoing set.
- `DFLAG_ALTACT_SIG` (`(0x20 << 32)`) -- asserted in our
  outgoing set (part of OTP's `DFLAG_DIST_HOPEFULLY` /
  `DFLAG_DIST_DEFAULT`). Enables `AltactSigSend` (op 37)
  delivery from OTP-28+ peers; every `rpc:call` reply on
  OTP 28+ arrives as op 37 when this flag is negotiated.
- `DFLAG_NATIVE_RECORDS` (`(0x40 << 32)`), asserted in our
  outgoing set. Enables native record payloads encoded as
  `RECORD_EXT` (tag 67), with record metadata atoms participating
  in the distribution atom cache.
- `DFLAG_FRAGMENTS` (`0x800000`) -- asserted in our outgoing
  set. When negotiated, outbound messages exceeding
  `FRAGMENT_SIZE` (64 KiB) are split into `DIST_FRAG_HEADER`
  (`'E'`) + `DIST_FRAG_CONT` (`'F'`) frames; inbound
  reassembler buffers continuations by sequence id and delivers
  when the final fragment arrives.
- `DFLAG_NAME_ME` (`(0x2 << 32)`) -- conditional; set by the
  initiator only when requesting a dynamic name (i.e. when
  `DFlag::NameMe` is present in the local flag set). Not set
  on ordinary outgoing connections.

**Out of domain / internal-only** (never set; never matched):

- `DFLAG_PUBLISHED` (`0x01`) -- legacy node-publication
  marker, ignored in modern dist.
- `DFLAG_ATOM_CACHE` (`0x02`) -- legacy pre-23 atom cache;
  obsoleted by `DFLAG_DIST_HDR_ATOM_CACHE`. OTP also
  repurposes the bit as `DFLAG_DETERMINISTIC` for
  `term_to_binary/2` (per `dist.h:73-77`); no dist-layer
  meaning.
- `DFLAG_DIST_MONITOR` (`0x08`), `DFLAG_DIST_MONITOR_NAME`
  (`0x20`) -- legacy monitor-fanout flags, superseded by
  per-message ops.
- `DFLAG_HIDDEN_ATOM_CACHE` (`0x40`) -- internal-only,
  related to hidden-node atom-cache state.
- `DFLAG_ETS_COMPRESSED` (`0x8000`) -- internal-only
  (`/* internal */` in `dist.h:45`).
- `DFLAG_PENDING_CONNECT` (`0x200000`) -- internal-only
  (`/* internal */` in `dist.h:51`); used by OTP between
  `term_to_binary` and dist-output staging.
- `DFLAG_LOCAL_EXT` (`(0x10 << 32)`) -- internal-only
  (`/* internal */` in `dist.h:68`).
- `DFLAG_RESERVED` (`0xf8000000`) -- reserved mask.

### Per-phase typed handshake errors

`HandshakeEvent` carries refined variants for the failure modes
that the OTP-side `dist_util.erl` distinguishes; v0.1 surfaces
these as the typed events below rather than collapsing them
into a single "handshake failed" shape.

- `EarlyStatus { status: Vec<u8> }` -- the peer's
  `recv_status` response was a status string we do not recognise
  (i.e. not one of `ok`, `ok_simultaneous`, `nok`,
  `not_allowed`, `alive`, the `named:` prefix). The bytes after
  the `'s'` tag are raw ASCII per `dist_util.erl`, not an ETF
  term -- the field is `Vec<u8>` and carries the unrecognised
  payload verbatim for forensics. Paired with the `Closed`
  event and a `DistError::UnknownStatus { bytes }` close-reason;
  the state transitions to `Failed`.
- `ChallengeReplyMismatch { expected: [u8; 16], received: [u8; 16] }`
  -- the MD5 digest we computed locally did not match the
  digest the peer sent in `recv_challenge_reply`. The 16-byte
  arrays let a caller log the mismatch for cookie-debugging
  purposes; the state transitions to `Failed` (refines the
  previously-coarse `AuthFailed { stage }` event by carrying
  the bytes when the stage is `ChallengeReply`).
- `FlagNegotiationFailed { missing: DFlag, peer_offered: DFlags }`
  -- a finer-grained companion to `MissingMandatoryFlag`. The
  `peer_offered` field carries the full negotiated set so
  callers can diagnose what the peer was prepared to do.
  Emitted alongside `MissingMandatoryFlag` for callers that
  want the broader context; the older event stays for
  compatibility with the existing surface.

### `DistEvent`

Events emerging from `Connection::feed_bytes`:

- `Message(DistMessage)` -- a successfully-parsed control
  message. The variant shape carries every typed field per
  the section above.
- `Tick` -- a 4-byte zero-length frame (`dist_util.erl`'s
  tick convention). The adapter resets its inbound-tick
  deadline; the state machine itself owns no clock.
- `BadFrame { source: DistError }` -- a frame that did not
  decode. The state transitions to `Failed`; the adapter
  closes the socket. EOF / socket closure is the adapter's
  concern, not the state machine's; the state machine sees
  only bytes.
- `Closed { reason: NodeDownReason }` -- the dist channel has
  closed. Emitted at most once per connection lifetime, at the
  moment the adapter detects closure. `reason` is the
  OTP-`nodedown_reason`-faithful coarse cause (ADR 0026):
  `NetTickTimeout` (missed-tick death), `SendNetTickFailed`
  (tick write failed), or `ConnectionClosed` (peer EOF, socket
  I/O error, or post-handshake decode failure -- OTP folds these
  into `connection_closed`; the precise typed cause stays on the
  follow-up `Err`). The companion `erly-rpc::Rpc::on_event`
  handles `Closed` by calling `Rpc::on_disconnect()` internally,
  so `drive_pending`-style loops surface it as `Status::Unknown`
  without per-caller bridging.

`NodeDownReason` is a public `Clone` enum mirroring `net_kernel`'s
`nodedown_reason` (post-handshake subset); it is distinct from
the handshake-phase `CloseReason`. `Copy` was dropped when
`SendNetTickFailed` was widened to carry
`source: Arc<dyn Error + Send + Sync + 'static>` at event-
emission time, so callers downcasting the typed transport
error do not need a second poll. Variant-level `PartialEq` / `Eq`
/ `Hash` are derived where the payload allows.

### `Adapter` / `AdapterWaker` / `AsyncAdapter` traits

The contract every transport implementation honours. Lives
here (sans-io tier) so callers like `erly-cluster` and the
8 live-node live wrappers can name it without coupling to any
specific I/O runtime. `erly-erldist-blocking` provides the
canonical `impl Adapter for DistConnection` over
`std::net::TcpStream`; `erly-erldist-tokio` implements
`AsyncAdapter`.

```text
pub trait AdapterWaker: Send + Sync {
    fn wake(&self);
}

pub trait Adapter {
    type Error: std::error::Error + Send + Sync + 'static;
    type Waker: AdapterWaker + Send + Sync + Clone + 'static;
    fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error>;
    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, Self::Error>;
    fn waker(&self) -> Self::Waker;
    fn negotiated_flags(&self) -> DFlags;
}

// AsyncAdapter is the Send-bounded form generated from LocalAsyncAdapter
// via #[trait_variant::make]. Both live here so tokio adapter crates
// can impl against them without pulling in a runtime.
pub trait LocalAsyncAdapter {
    type Error: std::error::Error + Send + Sync + 'static;
    async fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error>;
    fn enqueue(&mut self, msg: DistMessage) -> Result<(), EnqueueError<Self::Error>>;
    fn try_flush(&mut self) -> Result<usize, Self::Error>;
    fn pending_write_bytes(&self) -> usize;
    async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error>;
    fn negotiated_flags(&self) -> DFlags;
}
pub trait AsyncAdapter: LocalAsyncAdapter + Send { /* generated */ }

pub enum EnqueueError<E> {
    BufferFull { msg: Box<DistMessage>, pending_bytes: usize },
    Fatal(E),
}
```

**Accumulating-producer seam.** `send` awaits until every byte
has left; `enqueue` / `try_flush` are the non-parking pair, and
they are deliberately plain `fn`s so a driver multiplexing
command intake with inbound polling on one task is structurally
incapable of stalling its outbound path. A peer that stops
reading otherwise fills both socket buffers and parks the driver
task inside the write: no inbound replies, no ticks, no `Closed`
detection, for every caller sharing the connection.

This is OTP's model, not a relaxation of it. `gen:call/4`
(`do_call/4` in `lib/stdlib/src/gen.erl`) sends with
`erlang:send(Process, Msg, [noconnect])` and only then enters
its `receive ... after Timeout`; for a remote destination that
send runs `erts_dsig_send` (`erts/emulator/beam/dist.c`), which
appends to the distribution buffer and returns without waiting
for the socket. A sender waits only once the queue crosses the
`+zdbbl` busy limit (`erts_dist_buf_busy_limit`).

`EnqueueError` splits the two cases that need opposite handling.
`BufferFull` is backpressure, not a dead connection: it hands
the message back so the caller can hold it and retry, and the
connection keeps running. Handing it back is a requirement, not
a convenience -- an adapter that fed the message to its codec
before deciding the watermark would advance the outbound atom
cache for a frame the peer never sees. `Fatal` carries the
adapter's own error and is fatal on `send`'s terms.

**Closure contract.** When the underlying transport closes
(peer EOF, missed-tick timeout, socket I/O error,
post-handshake decode failure), the adapter MUST emit
`DistEvent::Closed` exactly once before returning errors on
further `send`/`poll` calls. The `Rpc::on_event` handler for
`Closed` drains pending state; callers that drive the wire
without `Rpc` can match on the event themselves. Adapters
that do not honour this contract leak the peer-drop signal
into the generic `Adapter(_)` error variant of their
callers.

### `DistError`

Typed errors covering encode-rejection and decode-failure
modes. Mirrors `EpmdError`'s posture: no `panic!` on input
bytes; no `unwrap` outside tests.

- `Truncated { needed: usize, got: usize }` -- the buffer
  was shorter than the framing required. The state machine
  keeps the partial bytes and waits for more rather than
  failing.
- `BadFraming { reason: &'static str }` -- a frame violated a
  structural framing rule. Covers a 4-byte length prefix that
  declared a body shorter than the minimum (e.g. a control
  tuple needs at least one byte for the distribution-header tag
  plus the ETF version magic), a malformed fragment frame
  (fewer than 16 bytes after the tag, or an empty reassembled
  body missing its `NumberOfAtomCacheRefs` byte), and fragment
  *ordering* violations: a `DIST_FRAG_CONT` whose `frag_id`
  does not match the descending counter the `DIST_FRAG_HEADER`
  established, an orphan `DIST_FRAG_CONT` with no prior header,
  or a duplicate header for an in-flight sequence. The fragment
  cases mirror OTP's `dist.c` `data_error` path
  (`seq->cnt != frag_id`, NULL `dist_seq_rbt_lookup`, non-NULL
  `dist_seq_rbt_lookup_insert`) -> `erts_kill_dist_connection`:
  fatal, never a silent drop. The `reason` string names the
  specific violation.
- `UnknownTag { tag: u8 }` -- the byte after the 4-byte
  length was not one of `'D'` (68, distribution header),
  `'p'` (112, legacy pass-through), or 0 (tick frame).
  `'E'` (69, fragment header) and `'F'` (70, fragment
  continuation) are handled via `DFLAG_FRAGMENTS`; this
  variant fires only for truly unrecognised tag bytes.
- `UnsupportedDistributionHeader { reason: &'static str }`
  -- a `'D'`-tagged header advertised atom-cache entries
  (`N > 0`) but `DFLAG_DIST_HDR_ATOM_CACHE` was not negotiated,
  so no per-connection cache exists to interpret them.
  Cache-decode failures on the negotiated path surface as
  `DistError::AtomCache` instead.
- `AtomCache { source: AtomCacheError }` -- the inbound
  distribution header referenced an atom-cache slot we have
  not been taught, marked a slot new twice within the same
  message, exceeded
  `ERTS_MAX_INTERNAL_ATOM_CACHE_ENTRIES` = 255, or carried a
  segment index that disagreed with the slot. Surfaces the
  cache-specific variant directly so callers can branch on
  the particular desync.
- `FeatureNotNegotiated { flag: DFlag }` -- the caller
  attempted to encode a message whose op requires a flag that
  was not agreed at handshake (e.g. `Connection::send` with a
  `SpawnRequest` value on a connection where `DFLAG_SPAWN` is
  off). A programmer-error guard; the channel stays open.
- `BadOp { op: u8 }` -- the control-tuple's first integer
  was not a known op. Distinct from `UnsupportedOp` (which
  surfaces *known* but out-of-scope ops); this fires for
  values not in `enum dop`.
- `BadControlTupleArity { op: u8, expected: usize, got: usize }`
  -- the control tuple's arity did not match its op (e.g. a
  `SEND` is a 3-tuple, a `LINK` a 3-tuple, a `PayloadExit2`
  a 3-tuple plus a payload).
- `IdentityKindMismatch { expected: IdentityKind }`
  -- a `Pid`, `Port`, or `Reference` field of a control
  tuple was the wrong term type for the expected identity kind
  (e.g. element 1 of a `{19, FromPid, ...}` control tuple was
  an `Atom` rather than a `Pid`).
- `EtfDecode { source: erly_etf::DecodeError }` -- a
  `Term`-shaped field of a control tuple was malformed
  ETF.
- `CookieResolution { source: CookieResolverError }`: the runtime source
  cannot supply an authentication cookie. The copyable source distinguishes
  `InvalidCookie` and `Unavailable` without retaining cookie material.
- `BadCookieDigest` -- the MD5 digest in
  `recv_challenge_reply` or `recv_challenge_ack` did not
  match. Reference: `dist_util.erl`'s `gen_digest` and the
  challenge-reply / challenge-ack receive paths.
- `BadHandshakeMessage { tag: u8, expected: &'static [u8] }`
  -- a handshake-stage byte did not match the tag for the
  expected stage (e.g. expected `'s'` for status, got
  something else).
- `BadHandshakeBodyLength { tag: u8, expected: usize, got: usize }`
  -- a fixed-size challenge reply or acknowledgement did not
  have OTP's exact body length. Short and trailing-byte frames
  both fail closed.
- `NameMismatch { expected: NodeName, got: String }` -- the
  peer's `recv_challenge` named a node different from the
  one we initiated against.
- `MandatoryFlagsMissing { missing: DFlags }` -- the peer's
  flag set lacked one or more flags from the full
  `DFLAG_DIST_MANDATORY` set. Replaces the former single-flag
  `RequiredFlagMissing { flag: DFlag }` variant.
- `FrameTooLarge { len: usize }` -- the encoded message body
  exceeded the 4-byte length-prefix capacity (`u32::MAX` bytes).
  In practice unreachable with well-formed Erlang terms; kept as
  a correctness bound on `Connection::send`.
- `FrameLengthExceedsCap { declared: usize, cap: usize }` -- an
  inbound frame declared a length exceeding the state machine's
  internal cap (`MAX_FRAME_LEN`).  Fires in
  `Connection::feed_bytes` before any allocation; protects
  against runaway buffering on malformed input.
- `UnknownStatus { bytes: Vec<u8> }` -- the peer's
  `recv_status` body was not one of the recognised status
  strings. The bytes are raw ASCII (not ETF), carried verbatim;
  the close pathway pairs this with `EarlyStatus` for forensics.
- `PeerAbortedAlive` -- the initiator replied `"false"` to the
  acceptor's `"alive"` status in the up_pending simultaneous-
  connect path. The initiator explicitly declined to continue;
  the connection aborts cleanly. Reference: `dist_util.erl`
  `do_alive/1` ~388 (`false -> ?shutdown(Node)`).
- `BadAliveReply { got: Vec<u8> }` -- the acceptor received an
  unexpected body in the `recv_status_reply` frame during the
  up_pending exchange. Only `"true"` and `"false"` are valid per
  OTP's `recv_status_reply` (`dist_util.erl` ~1092-1110). `got`
  carries the raw bytes (after the `'s'` tag) for diagnostics.

(There is no `RejectedCapability` variant in v0.1: rejectable
flags per `dist.h`'s `DFLAG_DIST_REJECTABLE` are masked out via
the `peer & local` AND, never surfaced as a fault.)

## Out of scope

### Out of domain

Permanent, principled scope cuts. A future release of this
crate does not pick these up; a different crate does, or no
crate does.

- **TLS dist.** EPMD-based dist is plaintext; OTP supports
  TLS-wrapped dist via `inet_tls_dist` plus `ssl`. That is a
  different protocol family layered on top of TCP, not a
  variant of this one. The blocking adapter
  (`erly-erldist-blocking`) is the layer that pulls in
  `rustls` if a caller needs it.
- **Legacy old-`send_name` (`'n'` packet, dist version 5).**
  Pre-OTP-23, outside the supported toolchain range.
  Targeting OTP 23+ does not require accepting the legacy
  shape: every modern OTP node knows the version-6 `'N'`
  packet and EPMD-based discovery yields the version range
  upfront. Per `dist_util.erl` the OTP-25 acceptor itself
  contemplates dropping legacy support in OTP 27.
- **Reconnection policy.** The state machine produces events;
  the adapter or application decides whether and how to
  reconnect. That decision belongs to the adapter layer, not
  the protocol crate.
- **Node monitoring fanout above the protocol layer.**
  "Subscribe to nodes joining and leaving the cluster" is a
  service `erly-cluster` (phase 5) builds atop the
  per-connection `Connection` events. The protocol crate sees
  one connection at a time; fanout and membership tracking are
  a higher-layer concern.
- **Typed `TraceToken` interpretation.** The dist layer carries
  every `_TT` sequential-trace token as a raw `Term`
  (pass-through: decode preserves what arrived, encode emits
  what the caller supplied), which is complete for the
  dist-transport domain. Interpreting the token's internal
  structure -- the canonical 5-tuple
  `{Flags, Label, Serial, From, LastCnt}` per `seq_trace.erl`
  decoded into a typed newtype with named fields -- belongs to
  seq_trace, which is its own OTP subsystem. The natural home is
  a future focused `erly-seqtrace` crate, not this transport
  crate; this is the toolbox's "point at the future focused
  crate" pattern (cf. node-monitoring fanout above). Callers
  that want the decoded shape today re-decode the `Term`
  themselves.
- **Salsa, async, logging.** Sans-io per ADR 0002; opt-in
  adapter crates per ADR 0003. This crate stays pure data
  plus state machines, `Send + Sync + 'static`. Adapter
  crates (`erly-erldist-blocking`, `erly-erldist-tokio`)
  own those choices; each adapter is a focused crate with
  clear shape and purpose, not a surface this crate grows.
- **DoS hardening.** Per the stewardship trust model, protocol
  crates trust authenticated peers (cookie-based) for the
  protocol's claims about identity and framing. We bound
  frame sizes and surface truncation / oversize as typed
  errors; we do not harden against attacker-tuned dist
  impersonators.

## Definition of done

- The `Handshake` and `Connection` state machines and the
  `HandshakeEvent` / `DistMessage` / `DistEvent` /
  `DistError` enums implemented per the surface above,
  including the `AtomCacheStats` / `AtomCacheError` types
  and the `SpawnOption` / `SpawnOptList` / `SpawnReplyFlags` /
  `SpawnResult` types. No `panic!` on user input; no `unwrap` outside
  tests.
- Wire-format parity with OTP for every byte in scope:
  the `'N'` send-name shape, the `'s'`-status shape, the
  `'N'`-challenge shape, the `'r'`-challenge-reply shape,
  the `'a'`-challenge-ack shape, the 4-byte-prefixed
  dist-message frame, the `'p'` pass-through and `'D'`
  distribution-header shapes (both the zero-entry and the
  populated-cache forms), and the control-tuple shapes for
  every variant in scope (including the SPAWN family).
- Atom cache: encoder maintains the outbound cache per
  `external.c:347-448`, emits cache-update entries in the
  distribution header per `erl_ext_dist.md:108-189`, and
  uses `ATOM_CACHE_REF` (tag 82) for cached atoms in the
  body. Decoder maintains the inbound cache, applies
  cache-update entries from the header, and resolves tag-82
  references during body decode. Round-trip property test:
  encode-decode-encode produces byte-identical output when
  the cache state is reset between encode passes.
  Differential against a real OTP node running with the
  cache engaged (oracle scenarios `atom_cache_cold`,
  `atom_cache_warm`, `atom_cache_full`).
- SPAWN family: encoder + decoder for ops 29-32
  (`SPAWN_REQUEST` / `SPAWN_REQUEST_TT` / `SPAWN_REPLY` /
  `SPAWN_REPLY_TT`). Round-trip for every `SpawnOption`
  variant including `Other(Term)` pass-through, and for an
  improper `Opts` list (elements plus tail, and the bare-tail
  form a zero-element improper list encodes to).
  Differential against an OTP node speaking `erpc:call`
  (oracle scenarios `spawn_request_basic`,
  `spawn_request_with_options`, `spawn_reply_success`,
  `spawn_reply_error`).
- Trace-token (`_TT`) opcode round-trip coverage for every
  `_TT` opcode in `dist.h`: ops 12, 13, 16, 18, 23, 25,
  27, 30, 32, 34. Decode collapses each `_TT` opcode onto
  its non-TT `DistMessage::*` variant with `trace_token:
  Some(_)`; encode picks the `_TT` opcode when
  `trace_token` is `Some`. Encode-decode-encode is
  byte-identical when the input has `Some(token)`. The
  oracle drives a sequentially-traced OTP probe that emits
  each `_TT` opcode (the probe enables `seq_trace` on the
  sending process and walks the dist message surface) and
  pins the captured bytes against the decoded shape. The
  trace token is asserted as the opaque `Term` the probe
  produced; erly-erldist does not interpret its
  contents.
- Concurrent in-flight RPC verification: a multi-call
  interleaving test that encodes call A, encodes call B,
  feeds the reply for B through the decoder, feeds the
  reply for A, and asserts both pending request IDs resolve
  to their correct typed results without cross-talk.
  Exercises the request-id correlation that callers like
  `erly-rpc` rely on.
- Per-phase typed error coverage: one test per refined
  `HandshakeEvent` variant (`EarlyStatus`,
  `ChallengeReplyMismatch`, `FlagNegotiationFailed`) plus
  the new `DistError` variants (`AtomCache`,
  `FeatureNotNegotiated`).
- MD5 cookie digest implemented per `dist_util.erl`'s
  `gen_digest` (the digest is `md5(cookie_atom_as_string ++
  challenge_as_string)`). The crate uses the `md-5` crate
  from RustCrypto, not in-tree code. Note that despite the
  name, **`DFLAG_MANDATORY_25_DIGEST` does not change the
  digest algorithm**: the OTP source still uses MD5
  (`dist_util.erl:546-547` is unchanged from earlier
  OTP). The flag's name reflects that it bundles all
  *previously-mandatory* OTP 25 capability flags into one
  bit; the digest stays MD5. Documented here so a future
  contributor reading "modern, SHA-256" speculation does
  not misalign.
- Captured byte-stream fixtures committed under
  `crates/erly-erldist/tests/fixtures/`: at minimum, one
  successful initiator handshake, one successful acceptor
  handshake, one auth-fail (bad cookie), and one
  post-handshake exchange covering `Send`, `RegSend`,
  `Link`, `UnlinkId` / `UnlinkIdAck`, `MonitorP` /
  `DemonitorP` / `PayloadMonitorPExit`,
  `Exit` / `PayloadExit` / `PayloadExit2`, plus a tick.
  Captured by the oracle xtask (real Erlang node connecting
  to a test harness; bytes recorded via TCP-stream capture
  inside the harness).
- Differential oracle (per ADR 0008) at
  `crates/erly-erldist/tests/fixtures/erldist_oracle.toml`,
  generated by `cargo xtask gen-erldist-oracle` driving
  `oracles/erldist/probe.erl`. The probe runs a real OTP
  node against a hand-coded TCP listener; records the byte
  stream both directions; emits oracle entries pinning
  `(input shape -> wire bytes -> decoded events)` for each
  curated transaction. Test asserts: replay the captured
  input bytes through our state machine, and the emitted
  events match the oracle's decoded shape; encode the
  decoded shape back, and the bytes match the captured
  output (modulo non-deterministic fields like challenge
  values, which the test asserts structurally rather than
  byte-equal).
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`
  (depends on `erly-symbols`, `erly-etf`). All five gates
  green: `cargo build --workspace`, `cargo clippy
  --workspace --all-targets -- -D warnings`, `cargo test
  --workspace`, `cargo fmt --check --all`, `cargo xtask
  check-layers`.
- Public API has no `unsafe`, no panics on user input, no
  `unwrap` in non-test code.
- Scope-doc Status set to `ready`, Release set to `v0.1`,
  and the Per-crate at-a-glance row in `02-roadmap.md`
  updated.

## Performance budget

- **Workload split.** Two distinct paths.
  - Cold path: handshake. One per node connection;
    sub-millisecond budget end-to-end. The MD5 digest
    dominates and is bounded by the (small) cookie + 32-bit
    challenge. Cold-path metric: each `Handshake::feed_bytes`
    plus state-transition under 100 microseconds on any
    platform.
  - Warm path: post-handshake message decode. A `erly-rpc`
    caller or a long-running `erly-cluster` monitor will
    pump thousands of dist messages per second through the
    state machine. Warm-path metric: decode plus dispatch of
    a `Send` carrying a 100-byte ETF payload under 5
    microseconds per message on the validation host
    (commodity x86_64 Linux).
- **Allocation posture.** `Handshake::feed_bytes` and
  `Connection::feed_bytes` each reuse a single internal buffer.
  Complete frame bodies borrow from that buffer, and a batch of
  frames advances a cursor before compacting any unread suffix once,
  rather than allocating and shifting the accumulator per frame.
  `Connection::send` appends the length
  prefix, distribution header, control term, and payload directly
  into the returned wire buffer; fragmented messages use one
  concatenated output buffer rather than a temporary vector per
  fragment. Encoder traversal and atom-cache tables remain bounded
  scratch allocations. Per-message decode allocation is bounded by
  the `Term` allocations `erly-etf` does. We
  do *not* allocate a `Vec<DistEvent>` per call when only a
  single event surfaces -- the return shape is `Vec<DistEvent>`
  for ergonomic parity with `erly-epmd`'s decoder, and an
  iterator-based variant lands if profiling shows the
  call-site allocation cost matters (see Open questions,
  item 4).
- **Benchmarks.** Deferred for v0.1. The oracle pins correctness;
  benchmarks are deferred per ADR 0015 until a caller surfaces a
  workload the budget needs to defend against. A Criterion target at
  `crates/erly-erldist/benches/dist_throughput.rs` lands
  then with three input sizes: a single small `Send`, a
  thousand small `Send`s in a tight loop (warm-path
  steady state), and one large-`Term` `Send` (allocation
  pressure on the ETF side).

## Test strategy

- **Unit tests.** `tests/handshake_unit.rs` and
  `tests/connection_unit.rs`. Per-stage
  handshake transitions: each `HandshakeState` wired with
  hand-constructed canonical bytes per the wire-format
  references; assert the emitted `HandshakeEvent` list and
  next-state. Per-control-tuple decode-success: hand-built
  canonical bytes for each `DistMessage` variant; assert
  the parsed value. Per-control-tuple encode-success: a
  hand-built `DistMessage` value; assert the emitted bytes
  match the canonical shape.
- **Per-error unit tests.** One test per `DistError`
  variant asserting the typed error is produced for a
  hand-constructed malformed input: handshake truncation,
  status with bad tag, challenge mid-frame truncation, bad
  cookie digest, control tuple with wrong arity, control
  tuple with unknown op, control-tuple identity field with
  reserved creation, fragment-tagged frame on a connection
  that did not negotiate `DFLAG_FRAGMENTS`, control tuple
  with malformed ETF payload, atom-cache header referencing
  an untaught slot (`AtomCacheError::UnknownCacheSlot`),
  atom-cache header marking a slot new twice
  (`AtomCacheError::DuplicateNewEntry`), atom-cache header
  truncated mid-decode (`AtomCacheError::Truncated`),
  a `Connection::send(SpawnRequest { .. })` call against a
  connection where `DFLAG_SPAWN` is off
  (`DistError::FeatureNotNegotiated`).
- **Captured-bytes real fixtures.** Folded into the
  differential oracle below. Each oracle entry pins both
  directions of a captured exchange.
- **Differential oracle (ADR 0008).** `tests/erldist_oracle.rs`
  loads `crates/erly-erldist/tests/fixtures/erldist_oracle.toml`,
  generated by `cargo xtask gen-erldist-oracle` driving
  `oracles/erldist/probe.erl`. The probe spins up a real
  OTP node via `mise.toml`-pinned OTP, runs a curated set
  of distribution scenarios against a hand-coded TCP
  listener, records the byte exchange in both directions,
  and emits one oracle entry per scenario carrying:
  - `inputs`: structural description of the scenario
    (initiator vs acceptor, peer name, cookie, intended
    control-message sequence);
  - `wire_to_peer` and `wire_from_peer`: byte buffers;
  - `expected_events`: structural decoding our state
    machine should produce on the inbound bytes;
  - `expected_outbound`: bytes our encoder should produce
    given the structural shape.

  Curated scenarios:
  - Initiator handshake, OTP-25 default flags, valid cookie
    -> success.
  - Initiator handshake, valid cookie, peer rejects with
    `not_allowed` -> typed event + close.
  - Initiator handshake, *bad* cookie -> auth fail at
    `recv_challenge_ack` -> `DistError::BadCookieDigest`
    plus the refined `HandshakeEvent::ChallengeReplyMismatch
    { expected, received }` event.
  - Initiator handshake, peer emits an unrecognised status
    atom -> `HandshakeEvent::EarlyStatus { status }`.
  - Acceptor handshake, OTP-25 peer with default flags ->
    success.
  - Peer handshake where the peer clears
    `DFLAG_DIST_HDR_ATOM_CACHE` -> negotiated set masks the
    flag off (peer & local AND); handshake completes
    without fault and the connection falls back to the
    `'p'` PASS_THROUGH path.
  - Post-handshake `Send` with a small `Term`,
    `DFLAG_DIST_HDR_ATOM_CACHE` engaged (atom-cache cold:
    every atom new, header populated with entries).
  - Post-handshake `Send` sequence that walks the cache from
    cold to warm (`atom_cache_warm`): three sends that
    populate, then references the same atoms.
  - Post-handshake `Send` exercising the 255-entry cache cap
    (`atom_cache_full`): a single message whose atom set hits
    `ERTS_MAX_INTERNAL_ATOM_CACHE_ENTRIES`.
  - Post-handshake `RegSend` to a registered name.
  - Post-handshake `Link` then `UnlinkId` / `UnlinkIdAck`
    pair.
  - Post-handshake `MonitorP` then `PayloadMonitorPExit`.
  - Post-handshake `Exit` then `PayloadExit` and
    `PayloadExit2`.
  - `SpawnRequest` -> `SpawnReply` round-trip with
    `SpawnResult::Spawned(_)` (`spawn_request_basic`,
    `spawn_reply_success`).
  - `SpawnRequest` carrying `SpawnOption::Link`,
    `SpawnOption::Monitor`, and `SpawnOption::Priority(_)`
    -> `SpawnReply` with
    `flags.link_setup` and `flags.monitor_setup` set
    (`spawn_request_with_options`).
  - `SpawnRequest` for a module that does not exist ->
    `SpawnReply { result: SpawnResult::Error(atom!("badarg"))
    , .. }` (`spawn_reply_error`).
  - Concurrent in-flight RPCs: two `SpawnRequest` frames
    encoded back-to-back, replies arriving in reverse order;
    each `request_id` resolves to the right reply.
  - Trace-token (`_TT`) round-trip per opcode
    (`trace_token_send_tt`, `trace_token_exit_tt`,
    `trace_token_reg_send_tt`, `trace_token_exit2_tt`,
    `trace_token_send_sender_tt`,
    `trace_token_payload_exit_tt`,
    `trace_token_payload_exit2_tt`,
    `trace_token_spawn_request_tt`,
    `trace_token_spawn_reply_tt`,
    `trace_token_alias_send_tt`). The probe enables
    `seq_trace` on the sending process and drives each
    control-message shape so the OTP side emits the `_TT`
    opcode. Decode produces the matching `DistMessage::*`
    variant with `trace_token: Some(_)` carrying the
    captured token term; encode of the decoded shape
    reproduces the captured bytes. Pinned alongside the
    non-TT scenarios above so both opcode forms share
    coverage for each variant.
  - A keepalive tick frame.
  - A peer-emitted obsolete op (a hand-crafted `DOP_UNLINK`
    op 4, obsolete since OTP 26's mandatory unlink-id) ->
    fatal `BadFrame { BadOp(4) }` event, connection fails.
    OTP routes op 4 through `goto invalid_message` ->
    `erts_kill_dist_connection`, so erly tears the connection
    down rather than keeping the channel open.
  - A peer-emitted fragmented header on a
    `DFLAG_FRAGMENTS`-negotiated connection -> reassembly
    path; final fragment delivers a `Message` event.
  - A peer-emitted fragmented header on a non-fragments
    connection -> `FragmentFrame` skip event (non-fatal;
    channel stays open).

  These scenarios require new entries in the
  `cargo xtask gen-erldist-oracle` driver: the atom-cache
  scenarios need the probe to force-enable the cache on the
  OTP side (which OTP does by default in `send_name`, so
  the lift is the harness side accepting cache entries
  rather than rejecting them); the SPAWN scenarios need the
  probe to issue `erpc:call` against a worker module that
  produces the curated success and failure shapes.
- **Round-trip property tests.** Shipped.
  `crates/erly-erldist/tests/proptest_round_trip.rs` covers
  all 19 `DistMessage` variants with 256 proptest cases each
  (19 proptest tests total). Uses the `'p'` PASS_THROUGH path
  (DFLAG_DIST_HDR_ATOM_CACHE cleared); generators produce
  arbitrary `Pid`, `Ref`, `Atom`, and depth-bounded `Term`
  payloads. Precedent: `erly-etf/tests/roundtrip.rs`.
- **Fuzz target.** Deferred. Same posture as `erly-etf`,
  `erly-beam-format`, and `erly-epmd`: oracle plus
  per-error unit tests cover the wire-shape branches;
  fuzzing lands when a regression motivates it.

## Runtime stance

Sans-io per ADR 0002. Pure data + state machines.
`Send + Sync + 'static` value types. Std-only at the
public surface plus `erly-symbols`, `erly-etf`, the
`md-5` crate (cookie digest; see "Notes on design choices"
for why a pure-Rust MD5 is acceptable here despite MD5's
status as broken-for-adversarial-use), and the `rand`
crate (`gen_challenge` produces a `u32` challenge value
once per handshake; OTP itself uses `phash2` over local
PIDs to derive its challenge, but the security
requirement is unpredictability rather than
cryptographic randomness, so any reasonable PRNG suffices
-- `rand` is the cleanest choice in the Rust ecosystem).
No async, no salsa, no logging. The
blocking adapter (`erly-erldist-blocking`, phase 4) is
the only crate that reaches for sockets; it owns the
socket lifecycle, the keepalive (tick) timer wheel, the
4-byte framing buffer, write coalescing, and the EPMD
lookup that precedes outbound handshakes (via
`erly-epmd-blocking`).

## Open questions

These are deferred design decisions, each with a concrete
trigger for revisiting. Resolved questions are removed
rather than kept for history.

1. **Initiator-side `peer_creation`** (resolved as redundant;
   removal scheduled for a follow-on release). The wire bytes
   the initiator
   sends in `send_name` do not include the peer's creation;
   we accepted it on `Handshake::initiate` only because some
   pre-OTP-26 dist-driver shapes used it for bookkeeping. The
   `erly-erldist-blocking` adapter now passes `0` literally
   (`PORT2_RESP` has no creation field; there is nowhere for
   the adapter to source a real value), confirming the
   argument carries no information. Removal is a follow-on
   surface change because the parameter is `pub` and dropping
   it is a breaking change. (Pre-1.0; the parameter is
   removed in the next surface-shaping pass and the change
   does not need to wait on an external trigger.)
2. **Streaming `into_connection` shape** -- *Resolved.*
   `Handshake::into_connection_with_remainder(self) ->
   Result<(Connection, Vec<u8>), Box<Handshake>>` shipped
   (see Entry points). The adapter can choose between the
   discarding `into_connection` path and the remainder-
   preserving `into_connection_with_remainder` path depending
   on whether its read buffer can straddle the handshake
   boundary.
3. **`DistMessage` vs raw control tuple** (speculative
   ergonomics). v0.1 surfaces a typed enum; callers cannot
   send arbitrary control-tuple shapes through the connection.
   A `Connection::send_raw(tuple: Term, payload: Option<Term>)`
   escape hatch is sugar for power users who need to speak
   unsupported ops without waiting for a `DistMessage` variant.
   The typed surface is complete for every op in `enum dop`
   that v0.1 supports; the escape hatch is costume until a
   caller shows a concrete need to emit an op outside that set.
4. **`Vec<DistEvent>` vs iterator return** (speculative
   ergonomics; profile-driven). The current surface is
   `Vec<DistEvent>` per `feed_bytes` call, matching `erly-epmd`'s
   `Vec`-returning ergonomics. For the warm post-handshake
   path, an `Iterator<Item = DistEvent>` shape avoids
   per-call allocation. The `erly-erldist-blocking` adapter
   keeps the `Vec` shape for v0.1 (its `DistConnection::poll`
   returns `Vec<DistEvent>`); resolved at the adapter layer
   for now. Revisit if the warm-path Criterion benchmark
   shows the allocation cost matters on a real workload.
5. **Oracle scope: cross-version peers** (deferred; probe
   extension and CI bandwidth). The probe runs one OTP
   version (whatever `mise.toml` pins). Running against the
   exact supported peer rows from `otp-matrix.toml` catches
   version-specific regressions. Trigger: CI bandwidth and
   the xtask multi-version probe work.
6. **`Connection` keep-alive semantics on the state-machine
   side** (speculative ergonomics; timer-wheel design). The
   current release owns no clock; the adapter's timer wheel
   emits `send_tick()` and watches its own deadlines. A future
   refinement could surface `DistEvent::TickDeadline` driven
   by the state machine's own logical-time input, similar to
   how `quinn` handles timers. This is sugar on the sans-io
   posture (ADR 0002); the adapter-owned timer wheel is the
   right layer unless an adapter author finds the current
   split forces duplication that a state-machine timer
   signal would eliminate.
7. **Atom cache + fragments interaction** (resolved). The
   fragment reassembler parses the atom-cache header from the
   `'E'` frame as soon as that frame arrives, then buffers only
   the control and payload bytes plus the per-message
   translation table. This makes cache updates visible to later
   independent frames before the fragmented message completes,
   while `decode_reassembled` still resolves the completed
   control and payload terms against the original translation
   table. This matches OTP's `'E'`-header-carries-cache-updates
   semantics (`erts/emulator/beam/external.c:465-479`).
8. **Oracle residual variance in 4 scenarios.** Probe-level
   determinism + canon-level field substitution land 6/10
   scenarios byte-stable; `atom_cache_cold` / `_warm` / `_full`
   and `post_tick` still diff per regeneration because OTP's
   startup-message ordering (`features_request` to `rex`,
   `init_connect` to `global_name_server`) is timing-dependent
   and atom-cache header content reflects that order. Two paths:
   probe-level filter dropping OTP-startup REG_SENDs before
   recording, or canon-level re-encoding with deterministic
   atom-cache assignment. Both are substantial. Detail in
   `crates/xtask/src/oracle/erldist_canon.rs` module header.

9. **Oracle scenarios for EXIT_TT / EXIT2_TT** (deferred;
   probe-fabrication cost vs upstream emission frequency).
   The Wave-1 `_TT` chunk shipped without oracle scenarios
   for the eight `_TT` opcodes on the reasoning that the
   shapes were "structural" -- a reasoning shortcut that
   missed the EXIT_TT (op 13) / EXIT2_TT (op 18) wire-order
   asymmetry (TraceToken precedes Reason, not appended; see
   `erl_dist_protocol.md:941,949`). The discipline correction
   is in `docs/stewardship/test-discipline.md`. The remaining
   question is whether to land oracle scenarios for these
   two specifically. OTP 24+ supersedes EXIT_TT / EXIT2_TT
   with PAYLOAD_EXIT / PAYLOAD_EXIT2 at the emitter, so a
   real capture requires fabricating frames in the probe
   (the SPAWN_REPLY scenarios are deferred for the same
   reason). The audit-checklist entry in
   `docs/upstream-footguns.md` plus the inline comments in
   `connection.rs` are the current mitigation. Revisit when a
   caller needs reply-direction `_TT` decode against
   bytes-from-OTP; lands alongside the SPAWN reply-side
   probe fabrication when that work happens.

10. **Encode-direction oracle: `'p'` pass-through path resolved;
    `'D'` atom-cache path deferred.** The original gap: the
    differential oracle drove OTP's captured bytes through our
    *decoder* and asserted the decoded shape, but never compared
    our *encoder*'s output to OTP's bytes. A decode-only oracle
    under-delivers for a codec (ADR 0008); it let two encoder
    divergences survive round-trip + the oracle -- SEND/REG_SEND
    encoding `Term::Nil` instead of `am_Empty`, and atom-cache
    eviction-on-collision producing dist headers OTP never emits.
    **Resolved for the pass-through path:**
    `erldist_encoder_matches_otp_wire_bytes`
    (`tests/erldist_oracle.rs`) decodes each post-handshake `'p'`
    frame OTP emitted, re-encodes the `DistMessage` via
    `Connection::send`, and byte-compares against OTP's original
    frame. This catches what round-trip cannot: the control-message
    structural fields our encoder synthesises (the REG_SEND `Unused`
    cookie slot, fixed atoms) never appear in the decoded message,
    so round-trip can't see them; byte-comparison against OTP's real
    frame does. The pass-through encoder is confirmed byte-faithful
    across RegSend (features_request / init_connect / hello),
    MonitorP, and SpawnRequest control + ETF payload (8 messages
    over 4 scenarios; the no-atom-cache acceptor forces the `'p'`
    path, matching the probe's `PROBE_FLAGS`). No re-encode
    divergence was found -- the re-encoded bytes are byte-identical
    to OTP's because identities are preserved from the decode, so no
    canonicalisation is needed on this path.
    **For the `'D'` atom-cache path, byte-exact comparison is the
    wrong tool -- validated functionally instead.** The atom-cache
    slot assignment is *encoder-private*: the decoder learns each
    atom's slot from the wire, so any encoder may place an atom at
    any vacant slot (`atom_cache.rs` "a different encoder will place
    the same atom at different slots, and that is fine"). `erly`
    chooses slots by its own prime-modulus hash; OTP chooses by
    ERTS's hash. A byte-compare of our `'D'` header against OTP's
    would therefore fail on the slot indices *not because of a bug*
    but because matching OTP's slots is a non-goal -- chasing it
    would couple `erly` to ERTS's internal atom hash (a
    "erly-flavoured" anti-pattern). (The eviction-on-collision bug
    the original gap cited is also already fixed: the current policy
    is no-evict, encode-in-full on collision, `atom_cache.rs`.) The
    *correct* differential for the `'D'` encoder is functional --
    "does live OTP decode our `'D'` frames?" -- which
    `erly-erldist-blocking`'s realotp `connect_and_rpc_call_returns_node_name`
    now asserts explicitly: erly negotiates `DFLAG_DIST_HDR_ATOM_CACHE`
    by default, so its `$gen_call` goes out as a `'D'` frame
    (`stats.outbound_entries > 0` -- 7 atoms taught), and the
    `erlang:node/0` reply arriving proves the live OTP node decoded
    that `'D'` header. Combined with the round-trip property tests and
    the decode-direction oracle over OTP's own `'D'` frames, the
    atom-cache encoder is covered. This is a terminal answer, not a
    deferral pending effort.

11. **`AltactSigSend` (op 37) committed-fixture oracle scenario:
    deferred with engineering reason.** Op-37 is validated in
    *both* directions already: encode by six round-trip unit tests
    in `connection_unit.rs` (every target variant -- Pid, Alias,
    Name, Exit, Prio, plus the both-alias-and-name BadFrame guard)
    *plus* live acceptance (a `erly`-emitted op-37 reply is
    accepted by a live OTP peer in `erly-node-blocking`'s realotp suite);
    decode by the same round-trips *plus* a live differential --
    `erly-node-blocking`'s `start_rpc_drives_node_hosted_call` drives a real
    `erlang:node/0` RPC against an OTP-28 peer whose reply arrives
    as op 37, which `erly` decodes and split-routes. What is *not*
    present is a committed `erldist_oracle.toml` capture of OTP
    emitting op 37 (reproducible without a live node). Adding it
    requires the hand-coded acceptor probe to induce OTP to *emit*
    op 37 by sending OTP a `$gen_call` whose `From` is an alias on
    the fake node -- which means hand-ETF-encoding a fake-node pid
    and alias reference plus the REG_SEND envelope in the escript
    (the probe has no term-level fake-node identity to hand to
    `term_to_binary`). That is substantial, error-prone escript
    work for a wire shape already validated both directions against
    live OTP. **Deferred**, not skipped: trigger is a need for
    reproducible op-37 capture without a live node (e.g. a
    CI lane without the OTP toolchain) or a new op-37 sub-shape the
    live path does not exercise. The `'p'`-path encode oracle (Q10)
    does not depend on this.

## Notes on design choices

Four design decisions, surfaced because the
alternatives are tempting:

- **State-machine struct, not free-function pairs.** v0.1
  exposes `Handshake` and `Connection` as stateful
  structs because the handshake exchange has genuine
  intermediate state across multiple wire messages
  (mirrors the `gen_statem` shape in `dist_util.erl`).
  `erly-epmd`'s pair-of-free-functions worked because
  every EPMD transaction is one-shot at the protocol
  level; that does not generalise here. The streaming
  `feed_bytes(&[u8]) -> Vec<Event>` shape is the same
  pattern `quinn`, `h2`, and `rustls` use.
- **Atom cache and fragments both in scope.** The two
  rejectable flags per `dist.h`'s `DFLAG_DIST_REJECTABLE`
  are independent and both shipped: the encoder declares
  `DFLAG_DIST_HDR_ATOM_CACHE` and the state machine
  maintains the bidirectional cache; the encoder splits
  messages exceeding `FRAGMENT_SIZE` (64 KiB) into
  `'E'`/`'F'` fragment frames and the reassembler
  reconstructs them. Cache updates on fragmented messages
  are applied when the last fragment arrives (the `'E'`
  header carries the cache header; `'F'` continuations
  carry payload bytes only), matching OTP's
  `erts_encode_ext_dist_header_fragment` semantics.
- **MD5 not SHA-256 for cookie digest.** The OTP source
  uses MD5 in OTP 23 through 28: `dist_util.erl:546-547`
  defines `gen_digest(Challenge, Cookie) ->
  erlang:md5([atom_to_list(Cookie)|integer_to_list(Challenge)])`
  and is unchanged across the versions we target. The
  `DFLAG_MANDATORY_25_DIGEST` flag's name is misleading
  -- it bundles the *capability flags* that became
  mandatory in OTP 25, not the digest. We use MD5; we
  document this here precisely so a future reader
  encountering the flag does not assume otherwise.
- **`HandshakeIdentity` and `PeerInfo` as distinct types.**
  Both carry `(NodeName, u32)` plus role-specific fields;
  collapsing them into one would save a type but lose the
  invariant that the local identity is asserted (we know
  our creation; the peer's `name` is parsed and validated
  via `NodeName::parse`, and `creation` is read verbatim
  from the wire). The distinction is essential for the
  peer-identity-source contract.

## Notes on shape

The public API is designed against
`erts/doc/guides/erl_dist_protocol.md` as the canonical
spec, with `lib/kernel/src/dist_util.erl` as the
reference handshake driver, `erts/emulator/beam/dist.h`
for the canonical `DFLAG_*` and `enum dop` values, and
`erts/emulator/beam/external.h` for the
distribution-related ETF tag bytes (`DIST_HEADER` =
`'D'` = 68; `ATOM_CACHE_REF` = `'R'` = 82). The typed
`Handshake` / `Connection` / `DistMessage` /
`DistEvent` / `DistError` enums and the state-machine
split are this crate's choices; the wire-format claims
are verbatim from the OTP source.
