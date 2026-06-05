# erly-port-info-blocking

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-port-info`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-erldist`, `erly-erldist-blocking`)
Peer-OTP: 26.0+ (inherits from `erly-port-info`)

## What this crate is

The blocking client half of the ADR-0017 pair for OTP's port inspection
BIFs. Pairs with `erly-port-info` (the sans-io codec, layer 4); this
crate owns the connection-driving wrapper:

- `PortInfoClient<A: Adapter>` -- a connection-owning client generic over
  the `erly-erldist::Adapter` trait (re-exported via
  `erly-erldist-blocking`).
- `PortInfoClient::connect(local, peer, cookie, options)` -- standalone
  Mode-A constructor per ADR 0022; opens its own
  `erly-erldist-blocking` connection and fabricates `LocalCaller`
  identity.
- `PortInfoClient::with_adapter(adapter, rpc, peer_info)` -- caller-built
  adapter, fabricated identity. First-class entry point for TLS dist
  and tests per ADR 0024.
- Three typed methods: `ports`, `info`, `info_item`. Each encodes its
  arguments via the sans-io sibling's encoder, drives the RPC round
  trip, and decodes the reply via the sibling's decoder.
- `PortInfoClientError` -- wraps `PortInfoError` (the sans-io codec
  error) via an explicit `From` impl plus the blocking-only variants:
  `Connect`, `Adapter`, `RpcTimeout`, `NodeDown`, `PortDead`,
  `ZeroCreation`. `BadRpc` is lifted to a top-level variant per the
  canonical `-blocking` family pattern (see
  `docs/stewardship/capability-family-shape.md`); other codec variants flow
  through `Codec(_)`.

Per ADR 0017, the sans-io codec is `erly-port-info`. Tool builders
that want only the encoders / decoders without the I/O stack compose
against that crate directly.

This crate is the blocking client half of the `erly-port-info` capability
triplet (ADR 0029). The sans-io codec is `erly-port-info`; the tokio sibling
`erly-port-info-tokio` is queued (no scope doc yet). The blocking and
sans-io halves share their wire shape and method names with the future
tokio sibling.

See `docs/stewardship/capability-family-shape.md` for the cross-crate shape
conventions (entry points, BadRpc lifting, group-leader handling, test strategy).

Reference: `erts/preloaded/src/erlang.erl:5085-5087, 12248-12322` and
`erts/doc/src/erlang_port_info.md`.

## Entry points

Per ADR 0024, three constructors serve three distinct consumer profiles:

1. **`PortInfoClient::connect(local, peer, cookie, options)`** --
   standalone Mode-A. Opens its own `erly-erldist-blocking`
   connection, fabricates `LocalCaller` identity, owns the adapter.
   Simplest path; the right shape for one-shot tools and CLI
   invocations.

2. **`PortInfoClient::with_adapter(adapter, rpc, peer_info)`** --
   caller-built adapter, fabricated identity. First-class entry point
   for TLS dist (`erly_erldist_tls_blocking::TlsDistConnection`) and
   tests (`MockAdapter`). TLS does not live inside this crate; the
   `Adapter` trait at the sans-io tier is the seam.

3. **Node-bound construction** lives on the host crate as
   [`Node::start_port_info_blocking`](erly-node-blocking.md), per ADR 0025.
   Multiple `-blocking` clients from different BIF families share one
   dist connection through the Node; identity is real. The entry
   point cannot live on `PortInfoClient` itself without violating the
   layer rule (`erly-node-blocking` is layer 7, this crate is layer 5).
   The `NodePeerHandle` adapter-borrow primitive is shipped and driving
   the pilot pair (`Node::start_rpc` /
   `Node::start_process_info_blocking`); the per-family methods land
   via the `Node::start_X_blocking sweep` entry in
   `docs/process/backlog.md`.

## Scope

This crate adds only the I/O drive loop on top of `erly-port-info`.
The BIF coverage, reply shapes, `Item` enum, error type rationale,
performance budget, and design notes live in
`docs/crates/erly-port-info.md`; they are not duplicated here.

What this crate adds:

- `PortInfoClient<A>` and its three constructors.
- Per-client RPC timeout accessors: `rpc_timeout() -> Duration`
  and `set_rpc_timeout(Duration)` (default 5 s; applies to every
  blocking method).
- `ports(&mut self) -> Result<Vec<Port>, PortInfoClientError>`.
- `info(&mut self, port: Port) -> Result<PortInfo, PortInfoClientError>`
  -- returns `PortInfoClientError::PortDead { port }` (a typed variant)
  when OTP returns `undefined`. The named-variant signal is appropriate
  here because the caller asked for a full proplist and a dead port is
  a non-trivial result that should not silently disappear into `None`.
- `info_item(&mut self, port: Port, item: Item) -> Result<Option<PortInfoItem>, PortInfoClientError>`
  -- returns `Ok(None)` when the port is dead. The `None` shape is
  natural here: the caller asked for one key's value, and the answer
  (dead port, no value) is unambiguous from `None`.
- `peer(&self) -> &PeerInfo` -- identity of the remote peer.
- `close(self)` -- explicit drop for symmetry with `DistConnection`.
- `PortInfoClientError` with the full variant set.
- Re-exports of the sans-io sibling's public surface so blocking-client
  consumers do not need a second dep.

**Cleanup story.** Port queries are read-only; no cleanup RPCs are
issued. Drop closes the dist connection via `DistConnection`'s `Drop`.

## Out of scope

### Out of domain

- **Async / tokio.** Out of scope for this crate; the tokio
  sibling `erly-port-info-tokio` is queued (no scope doc yet)
  per ADR 0028 / ADR 0029. The blocking `Adapter` trait covers
  this crate; the `AsyncAdapter` sibling (ADR 0030) backs the
  tokio variant.
- **Salsa.** ADR 0003.
- **Multi-node fan-out.** One `PortInfoClient` per peer. Use
  `erly-cluster` for membership; instantiate one client per node.
- **Embedded TLS.** A `TlsDistConnection` passed to `with_adapter`
  provides TLS dist; TLS machinery does not live inside this crate.
- **Cookie reading from disk.** The `cookie: &str` parameter of
  `connect`; reading from disk is the consumer's job (or
  `erly-cookie`).
- **Reconnection / backoff.** Same posture as
  `erly-erldist-blocking`.

### Deferred (with engineering reason)

- **`Node::start_port_info_blocking` constructor.** Per ADR 0025,
  the Node-bound entry point lives on `erly-node-blocking` rather
  than `PortInfoClient`. The adapter-borrow primitive
  (`NodePeerHandle`, `crates/erly-node-blocking/src/client_host.rs`)
  is shipped and `Node::start_rpc` /
  `Node::start_process_info_blocking` already ride it as the
  pilot pair. Engineering reason: the remaining ~17 families
  land as one coherent sweep, not per-family -- queued as the
  `Node::start_X_blocking sweep (ADR 0025)` entry in
  `docs/process/backlog.md`. **Trigger:** the focused sweep
  pass scheduled on that backlog entry.

## Definition of done for v0.1

- [x] `PortInfoClient::connect` opens a dist connection and returns a
  ready client.
- [x] `PortInfoClient::with_adapter` accepts a caller-supplied adapter
  for tests and non-default transports.
- [x] `ports()` -- encodes, drives RPC, decodes port list.
- [x] `info(port)` -- encodes, drives RPC, decodes proplist; returns
  `PortDead` on `undefined`.
- [x] `info_item(port, item)` -- encodes, drives RPC, decodes single
  item; returns `Ok(None)` on `undefined`.
- [x] `PortInfoClientError` variants cover all blocking-drive-loop failure
  modes and wrap `PortInfoError` via `#[from]`.
- [x] `tests/lifecycle.rs` -- sequential calls, drop-no-envelope,
  decode-error-recovery, send-failure, NodeDown-after-close,
  PortDead / None signals.
- [x] `tests/reply_unwrapping.rs` -- happy paths + malformed reply +
  blocking-only error paths.
- [x] `tests/realotp.rs` -- real-OTP round trip: `ports()` non-empty,
  `info(port)` with matching id, `info_item(port, Id)` matching id.
- [x] Layer 5 entry in `crates/xtask/src/main.rs::layer_map`.
- [x] `just gate` passes.
- [x] `cargo clippy -p erly-port-info-blocking --all-targets -- -D warnings`
  passes.
- [x] This scope doc present, sections complete.

## Trust model

Same-access caveat. The remote node is one the consumer chose to connect
to; authentication is at the dist layer. RPC replies are typed-error-
mapped without panics. No defence against a hostile peer.

## Performance budget

**Workload.** Same as the codec: one `ports()` call plus O(N) `info` or
`info_item` calls. N is typically tens to low hundreds per query cycle.

**Budget.** Each call owns exactly one RPC round trip. The default
timeout is 5s (`DEFAULT_RPC_TIMEOUT`). No per-query connection overhead
after the initial handshake.

**Benchmarks.** Deferred-with-trigger per ADR 0015.

## Test strategy

Per ADR 0017, the blocking crate owns:

- `tests/lifecycle.rs` (8 tests) -- drive-loop invariants:
  reentrant-in-sequence, drop-sends-no-envelope, decode-error-recovery,
  send-failure, channel-close-surfaces-as-NodeDown, PortDead / None
  signals for info and info_item.
- `tests/reply_unwrapping.rs` (14 tests) -- per-BIF happy paths through
  the drive loop; malformed reply surfaces as `Codec(_)`; blocking-only
  variants (`Adapter`, `NodeDown`, `PortDead`).
- `tests/realotp.rs` (1 test) -- real-OTP integration test. Self-skips
  when `erl`/`epmd` absent. Asserts `ports()` non-empty,
  `info(port).id` matches `port.id()`, `info_item(port, Item::Id)`
  matches. No oracle file (per ADR 0016: adapter-crate oracle-
  inheritance criterion).
- `src/error.rs` (8 tests) -- per-variant `Display` and `From` impl
  coverage for `PortInfoClientError`, including
  `from_port_info_error_lifts_bad_rpc`,
  `from_port_info_error_non_badrpc_goes_to_codec`, and
  `connect_error_displays_source_message`.

## Runtime stance

I/O-allowed at this layer; `std::net` only (no tokio, no async-std).
Blocking reads via `erly-erldist-blocking::DistConnection`. The 5s
RPC timeout uses `Instant` + `Duration::saturating_duration_since`; no
thread parking or OS timers.

## Open questions

None at v0.1.

## Notes on design choices

**`PortDead` as a named variant for `info`, `None` for `info_item`.**
The two methods handle the dead-port signal differently by design. For
`info(port)`, the caller asked for a full `PortInfo` and a dead port
cannot be silently folded into a default struct -- the calling code
would likely log, skip, or alert differently on a dead port vs a live
one with empty fields. A named `PortDead { port }` variant makes the
dead-port path unambiguous and the port identity available for
diagnostics. For `info_item(port, item)`, the caller asked for one
key's value and `None` is the natural answer -- "this port has no value
for this key because it is dead" vs "this port has a value" is a clean
binary. The distinction is deliberate; it mirrors the ergonomic
difference between querying a full object (where absence is a
meaningful state) and querying a single attribute (where absence is
a natural `Option`).
