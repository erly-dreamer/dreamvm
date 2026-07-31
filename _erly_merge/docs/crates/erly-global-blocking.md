# erly-global-blocking

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-global`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-erldist`, `erly-erldist-blocking`)
Peer-OTP: 26.0+ (inherits from `erly-global`)

## What this crate is

The blocking client half of ADR 0017's sans-io / -blocking pair for the
OTP `global` name-registration module. Pairs with `erly-global`
(the sans-io codec, layer 4); this crate owns the
connection-driving wrapper:

- `GlobalClient<A: Adapter>` -- a connection-owning client generic
  over the `erly-erldist::Adapter` trait (re-exported via `erly-erldist-blocking`).
- `GlobalClient::connect(local, peer, cookie, options)` --
  performs the EPMD lookup + dist handshake + local-caller
  synthesis, returning a ready-to-use client. The **standalone**
  constructor per ADR 0022; fabricates a `self_pid`.
- **Node-bound construction** lives on the host crate as
  [`Node::start_global_blocking`](erly-node-blocking.md), per ADR 0025.
  The Node-bound entry point cannot live on `GlobalClient`
  itself without violating the layer rule (`erly-node-blocking` is
  layer 7, this crate is layer 5); `Node::start_global_blocking`
  borrows a real local pid from the Node's `ProcessRegistry`,
  wires this client to the Node-owned adapter, and returns
  `(GlobalClient, Pid)` so the caller can `recv` on the
  mailbox. See *Identity sources* below.
- Typed methods for the codec's full RPC-capable surface (`registered_names`,
  `whereis_name`, `register_name`, `unregister_name`,
  `re_register_name`, `set_lock`, `set_lock_nodes`,
  `set_lock_retries`, `del_lock`, `del_lock_nodes`, `sync`,
  `sync_nodes`, `disconnect`, `info`),
  each of which encodes its arguments via the
  sans-io sibling's encoder, drives the RPC round trip, and
  decodes the reply via the sibling's decoder.
- `GlobalClientError` -- the live error type
  covering both codec-side failures (re-surfaced via
  `From<GlobalError>`) and live-only failures (`Connect`,
  `Adapter`, `RpcTimeout`, `NodeDown`, `ZeroCreation`). Includes
  `BadRpc` lifted from the codec so remote crash envelopes are
  visible at the top level. No new variants were needed for the
  existing name and lock mutations. Synchronization additionally
  lifts `SyncFailed` so OTP's `{error, Reason}` remains distinct
  from malformed replies.

Per ADR 0017, the sans-io codec is `erly-global`. Tool builders
that want only the encoders / decoders without the I/O stack
compose against that crate directly.

Reference: `lib/kernel/src/global.erl`.

## Identity sources

Per ADR 0022, every client-style crate that synthesises caller
identity exposes two constructors -- one for the **standalone**
shape (no `erly-node-blocking` present; identity is fabricated) and one
for the **Node-bound** shape (a hosting `erly-node-blocking`'s
`ProcessRegistry` is the source of truth for the local pid).

- **Standalone** (`GlobalClient::connect`). The constructor above
  synthesises a fabricated `self_pid` against the supplied
  `LocalCaller`. The pid is never registered with any peer,
  serves only as the originator-slot value the wire format
  demands, and inherits the   `block_call` Gleader divergence
  (see `docs/by-design.md`). Mode-A initiator-only callers
  with no `erly-node-blocking` use this path.

- **Node-bound** (`Node::start_global_blocking`, **shipped**;
  hosted on `erly-node-blocking` per ADR 0025). When
  a caller is running a `erly_node_blocking::Node`, the Node-bound
  constructor borrows a real local pid from the Node's
  `ProcessRegistry`, binds this client to it, and returns the
  pid to the caller so they can `recv` on the mailbox.
  Reply routing lands in a real mailbox; `group_leader:
  self_pid` becomes meaningful (IO arrives as messages, not
  silent drops); peer-side `process_info(Pid, ...)` sees a
  real live pid.

The two constructors share the rest of the public surface; the
typed BIF methods and the error type are identical on either
path. State-machine logic does not branch on which constructor
was used.

## Scope

This crate adds nothing to the BIF family that `erly-global`
does not already cover -- it is the I/O adapter for the codec,
no more. The full BIF coverage, behavioural guarantees, type
rationale, performance budget, test strategy, and design notes
live in `docs/crates/erly-global.md`. The shared content is
deliberately not duplicated here: the codec doc is the
authority.

What this crate adds on top of the codec:

- The `GlobalClient` type and its `connect` constructor.
- `with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self` --
  non-connecting constructor; used by tests with `MockAdapter` and by
  callers that bring their own pre-established adapter (TLS, bespoke
  transport).
- Per-client RPC timeout accessors: `rpc_timeout() -> Duration`
  and `set_rpc_timeout(Duration)` (default 5 s; applies to every
  blocking method).
- The blocking methods that drive each BIF round trip through
  an `Adapter`: `registered_names`, `whereis_name`,
  `register_name`, `unregister_name`, `re_register_name`,
  `set_lock`, `set_lock_nodes`, `set_lock_retries`, `del_lock`,
  `del_lock_nodes`, `sync`, `sync_nodes`, `disconnect`, `info`.
- Five blocking-only `GlobalClientError` variants (`Connect`,
  `Adapter`, `RpcTimeout`, `NodeDown`, `ZeroCreation`) plus
  `BadRpc`, `SyncFailed`, and `UnexpectedReply` lifted from the
  codec for top-level visibility.
- `From<GlobalError> for GlobalClientError` so codec errors
  flatten naturally into the blocking error during `?`
  propagation.
- Re-exports the codec's `LockId` type (the `{ResourceId,
  LockRequesterId}` lock identity used by `set_lock` /
  `del_lock`) and `LockRetries` type so callers do not need a direct
  `erly-global` dep.

The blocking methods take their name arguments through the codec's
wire shape: names are arbitrary `Term` per the OTP type
definition. `set_lock` and `del_lock` block the calling thread
until the RPC round trip completes; per the codec's caveat,
`set_lock` / `set_lock_nodes` can block indefinitely against a
contested lock since both arities default `Retries` to `infinity`
and can hit `set_rpc_timeout`. `set_lock_retries` accepts
`LockRetries::Finite(0)` for one immediate attempt, a positive
finite retry bound, or `LockRetries::Infinity`.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `ConnectOptions`, `DistBlockingError`, `DistConnection` (from
  `erly-erldist-blocking`) -- `DistBlockingError` is the `Connect` error
  payload; `DistConnection` is what the client's own generic parameter
  defaults to; the rest is the connection vocabulary `connect` takes.
- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `Rpc`, `ZeroCreation` (from `erly-rpc`) -- `Rpc` is the `with_adapter`
  argument; `ZeroCreation` is an error-variant payload.
- `NodeName`, `Pid` (from `erly-symbols`) -- the identity types this
  crate's public signatures take and return.

## Out of scope

### Out of domain

- **Sans-io codec.** Encoders, decoders, typed shapes, and the
  codec error type all live in `erly-global`. Adding any of
  those here would re-introduce the conflation ADR 0017 split
  apart.
- **Wire-format hardening / DoS resistance.** Per the trust
  model: this crate trusts its peer is cookie-authenticated.
  Adversarial-input handling is not a goal.
- **Async drive loop.** The tokio sibling (`erly-global-tokio`)
  owns the async shape; this crate is the blocking half per
  ADR 0017's sans-io / -blocking / -tokio three-crate split.

### Speculative ergonomics (ship when a caller anchors the shape)

These are sugar layered on an already-complete per-call surface,
not domain-completeness gaps. Per `scope-and-completeness.md`,
"no caller yet" is a valid reason to wait for speculative
ergonomics: the functional surface is complete without them.

- **Batched `whereis_many`.** A helper that overlaps multiple
  `whereis_name` calls through a single adapter would amortise
  RPC round-trip cost for tools that look up dozens of names.
  OTP exposes no batched `global` BIF, so the composition is
  client-side convenience layered on the complete per-call
  surface. Its exact shape (how to order results against the
  input list, how to surface partial failures when one name's
  reply times out or nodedowns) is unanchored until a caller
  surfaces a concrete lookup-heavy workload.

## Definition of done for v0.1

- All methods (`registered_names`, `whereis_name`,
  `register_name`, `unregister_name`, `re_register_name`,
  `set_lock`, `set_lock_nodes`, `set_lock_retries`, `del_lock`,
  `del_lock_nodes`, `sync`, `sync_nodes`, `info`) work end-to-end against a real OTP
  node. `disconnect` is exercised through the mock adapter because
  its documented purpose is to tear down the live topology.
- Mock-adapter lifecycle tests confirm: reentrant in sequence,
  no extra envelopes on drop, connection remains usable after
  a decoder error.
- Reply-unwrapping tests cover the happy and malformed paths
  for each BIF (including the `undefined`-atom `whereis_name`
  case, synchronization errors, disconnect node validation,
  opaque info terms, and the always-single-atom mutation replies).
- `From<GlobalError>` flattens each codec variant into the
  matching blocking variant.
- All five workspace gates green.
- Scope-doc Status = `ready`, table row + ADR 0017 reference
  in `02-roadmap.md`.

## Trust model

Inherits from `erly-erldist-blocking`'s peer model: the peer
has presented a valid cookie at handshake time. Same posture
as the rest of the live-node blocking family.

## Performance budget

Per-call overhead dominated by the underlying RPC round trip
(sub-millisecond on loopback, tens of milliseconds on a typical
LAN). Crate-local work -- envelope construction (sans-io
sibling) + decode (sans-io sibling) + drive loop (this crate)
-- is microseconds. Benchmarks not earned (deferred-with-
trigger per ADR 0015).

## Test strategy

- **Mock-adapter unit / lifecycle tests**
  (`tests/lifecycle.rs`, `tests/reply_unwrapping.rs`): drive each
  blocking method through `erly_otp_harness::mock::MockAdapter`
  with canned replies; assert lifecycle invariants and reply-shape
  envelopes for both the query and mutation methods. Pure decoder
  edge-cases live next to the codec in `erly-global::tests::
  decoding`; this crate covers the blocking-driven surface.
- **Real-OTP integration test** (`tests/realotp.rs`,
  self-skips via `OtpFixture::start` when `epmd`/`erl` are
  absent): runs the non-disruptive methods end-to-end against an ephemeral
  `erl` node from `erly-otp-harness::OtpFixture`. The realotp
  test boots the peer with an `-eval` expression that spawns a
  long-lived process and globally-registers it under a known
  name, then queries `whereis_name(known_name)` (expects
  `Some(pid)`), `registered_names()` (expects the known name to
  appear), and `whereis_name(no_such_name)` (expects `None`).
  It then drives the mutation round trip on the same
  boot-registered pid: `unregister_name` frees the pid's only
  existing name (`register_name` rejects a fresh name for a pid
  that already holds a different one, per `check_dupname`),
  `register_name` under a new name returns `true`, a second
  `register_name` on the now-taken name returns `false`,
  `re_register_name` re-affirms the mapping, `unregister_name`
  removes it again, and an uncontested `set_lock`/`del_lock`
  pair rounds out the lock BIFs. It also checks `sync/0`, empty-node
  `sync/1`, and the opaque `info/0` state. `disconnect/0` remains
  mock-driven because it intentionally disconnects the peer from
  its known nodes. Per ADR 0016, no separate
  oracle file.
- **Inline error tests** (`src/error.rs`): per-variant
  `Display` and `From` impl coverage for `GlobalClientError`,
  including `from_global_error_lifts_bad_rpc`,
  `from_global_error_lifts_sync_failed`,
  `from_global_error_flattens_unexpected_reply`, and
  `connect_error_displays_source_message`.

## Runtime stance

`Send + Sync` (all fields are `Send + Sync`; no interior
mutability). All BIF methods take `&mut self`, so shared access
across threads requires wrapping in `Arc<Mutex<GlobalClient>>` -- but
moving a `GlobalClient` to another thread is safe. Matches the rest
of the live-node blocking family.

## Open questions

1. **Connection re-use across multiple `XClient` families.** A
   tool builder driving cluster-style queries across multiple
   BIF families currently builds one `XClient` per family. A
   shared-connection abstraction earns its place when a
   caller surfaces multi-wrapper composition; not earned at
   v0.1.

## Notes on design choices

- **Connection-owning, not borrowing.** Same call as the rest
  of the live-node blocking family. v0.1 keeps the connection-
  owning shape for symmetry.
- **Error wrapping over flattening.** `GlobalClientError` mirrors
  the codec's `GlobalError` variants (`BadRpc`, `UnexpectedReply`)
  directly rather than carrying a `Codec(GlobalError)` wrapper.
  `From<GlobalError>` flattens at the boundary so call sites use
  `?` naturally.

## Cross-references

Foundation primitives this blocking crate composes with:

- **Adapter trait.** Canonical at `erly-erldist` (sans-io tier,
  next to `DistMessage` / `DistEvent`); concrete impls in
  `erly-erldist-blocking::DistConnection` (plaintext) and
  `erly-erldist-tls-blocking::TlsDistConnection` (TLS).
  `GlobalClient` is generic over the trait, so either transport
  works without code change at the call site.
- **Multi-peer.** Drive multiple `GlobalClient` instances from a
  `erly-dist-pool-blocking::Pool` for cluster-wide name lookups (a
  cluster-explorer answering "where is `gen_event_X` running?"
  is the natural shape). Each peer gets its own blocking wrapper
  sharing the pool's connection lifecycle.
- **Discovery + fan-out.** `erly-cluster-strategy` for peer
  discovery; `erly-cluster-fanout` for the fan-out pattern when
  a tool wants "ask every peer at once" rather than sequential
  per-peer driving.
- **Connection health.** `DistConnection::health_check` and
  `DistConnection::stats` (`DistConnectionStats`) for
  observability around long-running monitoring sessions;
  `lifecycle_events()` returns a `DistConnectionEvent` stream
  for reacting to disconnect / reconnect in supervisor-style
  callers.
- **Backpressure.** `DistConnection::send_blocking` for
  OTP-faithful sender suspension when the dist port is busy.
  The non-blocking `send` returning `WriteBufferFull` is the
  right call for event-loop callers that prefer to surface
  backpressure to the application.

This crate installs no peer-side state (name registrations are
owned by the remote `global` process), so the `erly-anchor`
cleanup-on-disconnect pattern is not relevant for `GlobalClient`
itself.
