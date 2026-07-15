# erly-persistent-term-blocking

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-persistent-term`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-erldist`, `erly-erldist-blocking`)
Peer-OTP: 26.0+ (inherits from `erly-persistent-term`)

## What this crate is

The blocking client half of ADR 0017's sans-io / -blocking pair for the OTP
`persistent_term` module. Pairs with `erly-persistent-term` (the sans-io
codec, layer 4); this crate owns the connection-driving wrapper:

- `PersistentTermClient<A: Adapter>` -- a connection-owning client generic
  over the `erly-erldist::Adapter` trait (re-exported via
  `erly-erldist-blocking`).
- `PersistentTermClient::connect(local, peer, cookie, options)` -- performs
  the EPMD lookup + dist handshake + local-caller synthesis, returning a
  ready-to-use client. The **standalone** constructor per ADR 0022;
  fabricates a `self_pid`.
- `PersistentTermClient::with_adapter(adapter, rpc, peer_info)` --
  ADR-0024 constructor for sharing an existing adapter across
  multiple BIF families or wiring a non-default transport (TLS,
  bespoke). Bypasses `connect` when the consumer already holds
  an authenticated adapter + Rpc; useful for multi-family
  wrappers that chain several client constructors on a single
  connection. Also the entry point tests use to drive the
  lifecycle through a recording `MockAdapter`.
- **Node-bound construction** lives on the host crate as
  [`Node::start_persistent_term_blocking`](erly-node-blocking.md), per ADR 0025.
  The Node-bound entry point cannot live on `PersistentTermClient`
  itself without violating the layer rule (`erly-node-blocking` is layer 7,
  this crate is layer 5);
  `Node::start_persistent_term_blocking` borrows a real local pid from
  the Node's `ProcessRegistry`, wires this client to the Node-owned
  adapter, and returns `(PersistentTermClient, Pid)` so the consumer
  can `recv` on the mailbox. See *Identity sources* below.
- Four typed methods, one per BIF (`get_all`, `get`, `get_with_default`,
  `info`), each of which encodes its arguments via the sans-io sibling's
  encoder, drives the RPC round trip, and decodes the reply via the
  sibling's decoder.
- `PersistentTermClientError` -- the blocking error type, with eight variants
  covering both codec-side failures (re-surfaced via
  `From<PersistentTermError>`) and blocking-only failures (`Connect`, `Adapter`,
  `RpcTimeout`, `NodeDown`). Includes `BadRpc` lifted from the codec for
  top-level visibility.

Per ADR 0017, the sans-io codec is `erly-persistent-term`. Tool builders
that want only the encoders / decoders without the I/O stack compose against
that crate directly.

This crate is the blocking client half of the `erly-persistent-term` capability
triplet (ADR 0029). The sans-io codec is `erly-persistent-term`; the tokio
sibling is `erly-persistent-term-tokio` (Wave 4 work). All three share the same
wire shape and method names.

See `docs/stewardship/capability-family-shape.md` for the cross-crate shape
conventions (entry points, BadRpc lifting, group-leader handling, test strategy).

Reference: `erts/preloaded/src/persistent_term.erl`.

## Identity sources

Per ADR 0022, every client-style crate that synthesises caller
identity exposes two constructors -- one for the **standalone**
shape (no `erly-node-blocking` present; identity is fabricated) and one
for the **Node-bound** shape (a hosting `erly-node-blocking`'s
`ProcessRegistry` is the source of truth for the local pid).

- **Standalone** (`PersistentTermClient::connect`). The
  constructor above synthesises a fabricated `self_pid` against
  the supplied `LocalCaller`. The pid is never registered with
  any peer, serves only as the originator-slot value the wire
  format demands, and inherits the `block_call` Gleader
  divergence (see `docs/by-design.md`). Mode-A initiator-only
  consumers with no `erly-node-blocking` use this path. This is the
  only constructor shipping today.

- **Node-bound** (`Node::start_persistent_term_blocking`, anticipated;
  hosted on `erly-node-blocking` per ADR 0025).
  When a consumer is running a `erly_node_blocking::Node`, the
  Node-bound constructor borrows a real local pid from the
  Node's `ProcessRegistry`, binds this client to it, and
  returns the pid to the consumer so they can `recv` on the
  mailbox. Reply routing lands in a real mailbox;
  `group_leader: self_pid` becomes meaningful (IO arrives as
  messages, not silent drops); peer-side
  `process_info(Pid, ...)` sees a real live pid. Lands when
  the first Node-hosted consumer materialises (likely Wave-4
  alongside `erly-node-blocking`'s buildout).

The two constructors share the rest of the public surface; the
typed BIF methods and the error type are identical on either
path. State-machine logic does not branch on which constructor
was used.

## Scope

This crate adds nothing to the BIF family that `erly-persistent-term` does
not already cover -- it is the I/O adapter for the codec, no more. The full
BIF coverage, behavioural guarantees, type rationale, performance budget, test
strategy, and design notes live in `docs/crates/erly-persistent-term.md`.
The shared content is deliberately not duplicated here: the codec doc is the
authority.

What this crate adds on top of the codec:

- The `PersistentTermClient` type and its `connect` constructor.
- Per-client RPC timeout accessors: `rpc_timeout() -> Duration`
  and `set_rpc_timeout(Duration)` (default 5 s; applies to every
  blocking method).
- The four blocking methods that drive each BIF round trip through an `Adapter`.
- The five blocking-only `PersistentTermClientError` variants (`Connect`, `Adapter`,
  `RpcTimeout`, `NodeDown`, `ZeroCreation`) plus `BadRpc` lifted from the codec
  for top-level visibility.
- `From<PersistentTermError>` so codec errors flatten naturally into the live
  error during `?` propagation.

## Out of scope

### Out of domain

- **Sans-io codec.** Encoders, decoders, typed shapes, and the codec error
  type all live in `erly-persistent-term`. Adding any of those here would
  re-introduce the conflation ADR 0017 split apart.
- **Mutation BIFs.** `put/2`, `erase/1` are not yet implemented
  in the codec (`erly-persistent-term`). See that crate's Known
  gaps section. This wrapper will inherit them when the codec
  adds them.
- **`put_new/2`.** OTP-28.4+ only; the peer-OTP floor is 26+.
  Same OTP-version blocker as `erly-supervisor`'s `which_child/2`.
- **Wire-format hardening / DoS resistance.** Per the trust model: this crate
  trusts its peer is cookie-authenticated. Adversarial-input handling is not
  a goal.
- **Tokio runtime -- handled by the sibling crate `erly-persistent-term-tokio`
  per ADR 0028. This crate is blocking-only.**

### Deferred (with engineering reason)

- **`erly-persistent-term-tokio`.** Async sibling. Planned Wave 4
  work per ADR 0028 / ADR 0029 (the capability triplet); not
  deferred.

## Definition of done for v0.1

- All four methods (`get_all`, `get`, `get_with_default`, `info`) work
  end-to-end against a real OTP node (realotp integration test).
- Mock-adapter lifecycle tests confirm: reentrant in sequence, no extra
  envelopes on drop, connection remains usable after a decoder error,
  `MockAdapter::dropping_after_send` surfaces as `NodeDown`.
- Reply-unwrapping tests cover the happy and malformed paths for each BIF
  (including `get/1` absent -> `None` for the badarg EXIT shape).
- `From<PersistentTermError>` flattens each codec variant into the matching
  live variant.
- All five workspace gates green.
- Scope-doc Status = `ready`, table row + ADR 0017 reference in
  `02-roadmap.md`.

## Trust model

Inherits from `erly-erldist-blocking`'s peer model: the peer has presented a
valid cookie at handshake time. Same posture as the rest of the phase-9.5 live
family.

## Performance budget

Per-call overhead dominated by the underlying RPC round trip (sub-millisecond
on loopback, tens of milliseconds on a typical LAN). Crate-local work --
envelope construction (sans-io sibling) + decode (sans-io sibling) + drive
loop (this crate) -- is microseconds. Benchmarks not earned
(deferred-with-trigger per ADR 0015).

## Test strategy

- **Mock-adapter unit / lifecycle tests** (`tests/lifecycle.rs`,
  `tests/reply_unwrapping.rs`): drive each blocking method through
  `erly_otp_harness::mock::MockAdapter` with canned replies; assert lifecycle
  invariants and reply-shape envelopes. Pure decoder edge-cases live next to
  the codec in `erly-persistent-term::tests::decoding`; this crate covers
  the live-driven surface.
- **Real-OTP integration test** (`tests/realotp.rs`, skips gracefully when
  the OTP toolchain is absent): runs the four BIFs end-to-end against an ephemeral `erl` node from
  `erly-otp-harness::OtpFixture`. The realotp test uses a freshly-started
  peer with no pre-populated persistent terms. Assertions: `info()` returns
  count >= 0 and memory > 0; `get_all()` returns a Vec; `get_with_default`
  for an absent key returns the default; `get/1` for an absent key returns
  `None`. Per ADR 0016 (adapter-crate oracle carve-out), no separate
  oracle file; the wire-format oracle lives in `erly-persistent-term`
  and `erly-etf`.

## Runtime stance

`Send + Sync` (all fields are `Send + Sync`; no interior
mutability). All BIF methods take `&mut self`, so shared access
across threads requires wrapping in `Arc<Mutex<PersistentTermClient>>`
-- but moving a `PersistentTermClient` to another thread is safe.
Matches the rest of the phase-9.5 live family.

## Open questions

1. **Connection re-use across multiple `XLive` families.** A tool builder
   driving cluster-style queries across multiple BIF families currently builds
   one `XLive` per family. A shared-connection abstraction earns its place
   when a consumer surfaces multi-wrapper composition; not earned at v0.1.

## Notes on design choices

- **Connection-owning, not borrowing.** Same call as the rest of the
  phase-9.5 live family. v0.1 keeps the connection-owning shape for symmetry.
- **Error wrapping over flattening.** `PersistentTermClientError` has its own
  variants (`UnexpectedReply`, `MissingInfoKey`, `ZeroCreation`) that mirror the
  codec's `PersistentTermError` rather than carrying a
  `Codec(PersistentTermError)` wrapper. `From<PersistentTermError>` flattens
  at the boundary so call sites use `?` naturally.
- **realotp test asserts absent-key behaviour only.** Setting a persistent
  term for a round-trip present-value test would require calling the mutating
  `put/2` BIF, which is out of domain. The absent-key path (`get/1` -> `None`,
  `get/2` -> default) is the strongest end-to-end assertion available within
  the read-only scope.

## Cross-references

Foundation primitives this live crate composes with:

- **Adapter trait.** Canonical at `erly-erldist` (sans-io tier, next to
  `DistMessage` / `DistEvent`); concrete impls in
  `erly-erldist-blocking::DistConnection` (plaintext) and
  `erly-erldist-tls-blocking::TlsDistConnection` (TLS).
  `PersistentTermClient` is generic over the trait, so either transport
  works without code change at the call site.
- **Multi-peer.** Drive multiple `PersistentTermClient` instances from a
  `erly-dist-pool-blocking::Pool` for cluster-wide config-snapshot scans. Each
  peer gets its own live wrapper sharing the pool's connection lifecycle.
- **Discovery + fan-out.** `erly-cluster-strategy` for peer discovery;
  `erly-cluster-fanout` for "snapshot every cluster member's persistent
  terms at once."
- **Connection health.** `DistConnection::health_check` and
  `DistConnection::stats` for observability around long-running scans;
  `lifecycle_events()` returns a `DistConnectionEvent` stream for
  reacting to disconnect / reconnect.
- **Backpressure.** `DistConnection::send_blocking` for OTP-faithful
  sender suspension when the dist port is busy.
- **Cleanup (note).** The read-only BIFs in this crate install no
  peer-side state, so `erly-anchor` is not needed. If a future
  consumer surfaces a mutating wrapper (`put/2`, `erase/0,1`), pair the
  mutation with `erly-anchor` so the persistent-term store does not
  retain operator-installed entries past consumer disconnect.
