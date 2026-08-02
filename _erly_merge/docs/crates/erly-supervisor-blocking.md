# erly-supervisor-blocking

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-supervisor`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-erldist`, `erly-erldist-blocking`)
Peer-OTP: 26.0+ (inherits from `erly-supervisor`)
`stop/1,3` requires OTP 29+; older peers surface `BadRpc`.

## What this crate is

The blocking client half of ADR 0017's sans-io / -blocking pair for the OTP
`supervisor` module. Pairs with `erly-supervisor` (the sans-io codec,
layer 4); this crate owns the connection-driving wrapper:

- `SupervisorClient<A: Adapter>`: a connection-owning client generic
  over the `erly-erldist::Adapter` trait (re-exported via
  `erly-erldist-blocking`).
- `SupervisorClient::connect(local, peer, cookie, options)`: performs
  the EPMD lookup + dist handshake + local-caller synthesis, returning
  a ready-to-use client. The **standalone** constructor per ADR 0022;
  fabricates a `self_pid`.
- **Node-bound construction** lives on the host crate as
  [`Node::start_supervisor_blocking`](erly-node-blocking.md), per ADR 0025.
  The Node-bound entry point cannot live on `SupervisorClient`
  itself without violating the layer rule (`erly-node-blocking` is layer 7,
  this crate is layer 5); `Node::start_supervisor_blocking` borrows a
  real local pid from the Node's `ProcessRegistry`, wires this
  client to the Node-owned adapter, and returns
  `(SupervisorClient, Pid)` so the caller can `recv` on the
  mailbox. See *Identity sources* below.
- One typed method per BIF: the read-only queries `which_children`,
  `which_child`, `count_children`, `get_childspec`, and
  `get_callback_module` (the last
  takes a `pid()`, not a `sup_ref`), plus the destructive verbs
  `restart_child`, `terminate_child`, `delete_child`, `start_child`,
  `stop`, and `stop_with_reason`.
  Each encodes its arguments via the sans-io sibling's encoder, drives the
  RPC round trip, and decodes the reply via the sibling's decoder.
- `SupervisorClientError`: the blocking error type, with eleven variants
  covering both codec-side failures (re-surfaced via
  `From<SupervisorError>`: `BadRpc`, `UnexpectedReply`, `DecodeChild`,
  `MissingCountKey`, `MalformedCountValue`, `ChildMutationFailed`) and
  blocking-only failures (`Connect`, `Adapter`, `RpcTimeout`, `NodeDown`,
  `ZeroCreation`).
- **Async sibling.** Out of scope here; a `erly-supervisor-tokio` crate
  will provide the async surface when a long-running server caller needs
  non-blocking I/O (per ADR 0028).

Per ADR 0017, the sans-io codec is `erly-supervisor`. Tool builders
that want only the encoders / decoders without the I/O stack compose
against that crate directly.

Reference: `lib/stdlib/src/supervisor.erl`.

## Identity sources

Per ADR 0022, every client-style crate that synthesises caller
identity exposes two constructors: one for the **standalone**
shape (no `erly-node-blocking` present; identity is fabricated) and one
for the **Node-bound** shape (a hosting `erly-node-blocking`'s
`ProcessRegistry` is the source of truth for the local pid).

- **Standalone** (`SupervisorClient::connect`). The constructor
  above synthesises a fabricated `self_pid` against the
  supplied `LocalCaller`. The pid is never registered with any
  peer, serves only as the originator-slot value the wire
  format demands, and inherits the `block_call` Gleader
  divergence (see `docs/by-design.md`). Mode-A initiator-only
  callers with no `erly-node-blocking` use this path. This is the
  only constructor shipping today.

- **Node-bound** (`Node::start_supervisor_blocking`, **shipped**;
  hosted on `erly-node-blocking` per ADR 0025).
  When a caller is running a `erly_node_blocking::Node`, the
  Node-bound constructor borrows a real local pid from the
  Node's `ProcessRegistry`, binds this client to it, and
  returns the pid to the caller so they can `recv` on the
  mailbox. Reply routing lands in a real mailbox;
  `group_leader: self_pid` becomes meaningful (IO arrives as
  messages, not silent drops); peer-side
  `process_info(Pid, ...)` sees a real live pid.

The two constructors share the rest of the public surface; the
typed BIF methods and the error type are identical on either
path. State-machine logic does not branch on which constructor
was used.

## Scope

This crate adds nothing to the BIF family that `erly-supervisor` does
not already cover: it is the I/O adapter for the codec, no more. The
full BIF coverage, behavioural guarantees, type rationale, performance
budget, test strategy, and design notes live in
`docs/crates/erly-supervisor.md`. The shared content is deliberately
not duplicated here: the codec doc is the authority.

What this crate adds on top of the codec:

- The `SupervisorClient` type and its `connect` constructor.
- The blocking methods that drive each BIF round trip through an
  `Adapter`.
- The five blocking-only `SupervisorClientError` variants (`Connect`,
  `Adapter`, `RpcTimeout`, `NodeDown`, `ZeroCreation`).
- `From<SupervisorError>` so codec errors flatten naturally into the
  blocking error during `?` propagation.

The blocking methods take their `sup_ref` and `id` arguments through the
codec's wire shape: both are arbitrary `Term` per the OTP type
definition.

### `SupervisorClient` public surface

```text
impl<A: Adapter> SupervisorClient<A> {
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, SupervisorClientError>;

    // ADR-0024 constructor for sharing an existing adapter across
    // multiple BIF families or wiring a non-default transport (TLS,
    // bespoke). Bypasses connect; useful for multi-family wrappers.
    // Also the entry point tests use with MockAdapter.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self;

    // Per-client RPC timeout (default 5 s). Applies to every BIF method.
    pub fn rpc_timeout(&self) -> Duration;
    pub fn set_rpc_timeout(&mut self, timeout: Duration);

    // Read-only queries.
    pub fn which_children(&mut self, sup_ref: Term) -> Result<Vec<ChildInfo>, SupervisorClientError>;
    pub fn which_child(&mut self, sup_ref: Term, id: Term) -> Result<Option<ChildInfo>, SupervisorClientError>;
    pub fn check_childspecs(&mut self, child_specs: Term) -> Result<ChildSpecValidation, SupervisorClientError>;
    pub fn check_childspecs_with_auto_shutdown(&mut self, child_specs: Term, auto_shutdown: AutoShutdown) -> Result<ChildSpecValidation, SupervisorClientError>;
    pub fn count_children(&mut self, sup_ref: Term) -> Result<ChildCounts, SupervisorClientError>;
    pub fn get_childspec(&mut self, sup_ref: Term, id: Term) -> Result<Option<Term>, SupervisorClientError>;
    pub fn get_callback_module(&mut self, pid: Pid) -> Result<Atom, SupervisorClientError>;

    // Destructive verbs.
    pub fn restart_child(&mut self, sup_ref: Term, id: Term) -> Result<RestartChildOk, SupervisorClientError>;
    pub fn terminate_child(&mut self, sup_ref: Term, id: Term) -> Result<(), SupervisorClientError>;
    pub fn delete_child(&mut self, sup_ref: Term, id: Term) -> Result<(), SupervisorClientError>;
    pub fn stop(&mut self, sup_ref: Term) -> Result<(), SupervisorClientError>;
    pub fn stop_with_reason(&mut self, sup_ref: Term, reason: Term, timeout: SupervisorTimeout) -> Result<(), SupervisorClientError>;
    pub fn start_child(&mut self, sup_ref: Term, child_spec_or_args: Term) -> Result<StartChildResult, SupervisorClientError>;
    /// Typed variant of `start_child`: constructs the wire envelope from a
    /// typed `ChildSpec` via `encode_start_child_call_typed`.
    /// Returns the same `StartChildResult` as the raw-term path.
    pub fn start_child_typed(&mut self, sup_ref: Term, spec: &ChildSpec) -> Result<StartChildResult, SupervisorClientError>;
}
```

### Re-exports

Everything the client's own surface hands a caller is nameable from this
crate's root, so no caller needs a second dependency to spell a type it
was given -- including the types reachable one step further in, as a
public field or variant payload of a type the client itself hands over:

- The `erly-supervisor` codec's typed shapes (including
  `TermDescription`) per ADR 0017's API-stability commitment. The
  codec's `encode_*` / `parse_*` functions, the `sup_local` / `sup_pid`
  term builders and the `RpcEnvelope` those encoders return are not
  forwarded: a caller driving the codec by hand takes the
  `erly-supervisor` dependency deliberately. Neither is
  `SupervisorError` -- `SupervisorClientError` flattens it through a
  `From` impl and no signature here hands one back.
- `ChildStart` specifically, because `ChildSpec::new(id, start)` is
  `ChildSpec`'s only constructor: without it `start_child_typed` cannot
  be called at all by a caller holding this crate alone. Exercised by
  `tests/lifecycle.rs::start_child_typed_is_callable_through_this_crate_alone`.
- `Adapter`, `ConnectOptions`, `DistBlockingError`, `DistConnection`
  (from `erly-erldist-blocking`) and `DFlags`, `HandshakeIdentity`,
  `HandshakeRole`, `PeerInfo` (from `erly-erldist`) -- the connection
  vocabulary `connect` takes and `SupervisorClient`'s generic parameter
  defaults to.
- `Rpc` and `ZeroCreation` (from `erly-rpc`) -- the `with_adapter`
  argument and the `ZeroCreation` error payload.
- `Term` (from `erly-etf`), `Atom`, `NodeName`, `Pid` (from
  `erly-symbols`) -- the query surface's own argument and return types.

## Out of scope

### Out of domain

- **Sans-io codec.** Encoders, decoders, typed shapes, and the codec
  error type all live in `erly-supervisor`. Adding any of those here
  would re-introduce the conflation ADR 0017 split apart.
- **Wire-format hardening / DoS resistance.** Per the trust model: this
  crate trusts its peer is cookie-authenticated. Adversarial-input
  handling is not a goal.
- **Async surface.** Lives in the future `erly-supervisor-tokio`
  crate (ADR 0028); out of domain for this blocking crate.
- **`which_children` streaming / lazy decode.** OTP's `which_children/1`
  is a single-reply RPC: OTP delivers the complete `[{Id, Child, Type,
  Modules}]` list as one message. There is no OTP-level streaming
  protocol to wrap. Lazy decode over the result is the natural Rust
  iterator API (`parse_which_children_reply` already returns
  `Vec<ChildInfo>`; callers use `.iter()` / `.into_iter()`). Out of
  domain: no wire-level feature to add.
- **Concurrent multi-supervisor fan-out.** Issuing `which_children`
  against N supervisors concurrently is a composition concern above this
  crate's single-connection scope. Belongs in a `erly-cluster-fanout`
  style utility that drives multiple `SupervisorClient` instances. Out
  of domain for a single-connection blocking client.

## Definition of done for v0.1

- The read-only query methods (`which_children`, `count_children`,
  `get_childspec`, `get_callback_module`) and the destructive verbs
  (`restart_child`, `terminate_child`, `delete_child`, `start_child`)
  work end-to-end against a real OTP node (realotp integration tests).
  `get_callback_module(whereis(kernel_sup))` returns `kernel`.
  `start_child` against an empty one_for_one supervisor returns
  `Started { child: Some(pid) }` for a new child spec and
  `AlreadyStarted` on a duplicate call.
- Mock-adapter lifecycle tests confirm: reentrant in sequence, no extra
  envelopes on drop, connection remains usable after a decoder error,
  `MockAdapter::dropping_after_send` surfaces as `NodeDown` (the
  `Status::Unknown -> NodeDown` routing path is exercised).
- Reply-unwrapping tests cover the happy and malformed paths for each
  BIF (including `{error, not_found}` -> `None` for `get_childspec`).
- `From<SupervisorError>` flattens each codec variant into the matching
  blocking variant.
- All five workspace gates green.
- Scope-doc Status = `ready`, table row + ADR 0017 reference in
  `02-roadmap.md`.

## Trust model

Inherits from `erly-erldist-blocking`'s peer model: the peer has
presented a valid cookie at handshake time. Same posture as the rest
of the live-node blocking family.

## Performance budget

Per-call overhead dominated by the underlying RPC round trip
(sub-millisecond on loopback, tens of milliseconds on a typical LAN).
Crate-local work (envelope construction via the sans-io sibling,
decode via the sans-io sibling, drive loop in this crate) is
microseconds.
Benchmarks not shipped at v0.1 (per ADR 0015, a measurement gate
waits for a caller that surfaces a perf-sensitive workload).

## Test strategy

- **Mock-adapter unit / lifecycle tests** (`tests/lifecycle.rs`,
  `tests/reply_unwrapping.rs`): drive each blocking method through
  `erly_otp_harness::mock::MockAdapter` with canned replies; assert
  lifecycle invariants and reply-shape envelopes. Pure decoder
  edge-cases live next to the codec in
  `erly-supervisor::tests::decoding`; this crate covers the
  blocking-driven surface.
- **Real-OTP integration test** (`tests/realotp.rs`, self-skips when
  `epmd`/`erl` are absent): runs the BIFs end-to-end against an
  ephemeral `erl` node from `erly-otp-harness::OtpFixture`. The query
  test targets `kernel_sup`, which is always present on every OTP node
  (started by the kernel application). It asserts: `which_children`
  returns a non-empty list with non-undefined ids; `count_children`
  returns specs >= 1; `get_childspec(first_child_id)` returns
  `Some(spec)`; `get_childspec(unknown_id)` returns `None`. A separate
  test resolves `kernel_sup`'s pid via `erlang:whereis/1` and asserts
  `get_callback_module(pid)` returns `kernel`. The destructive verbs
  are exercised against a compiled-and-loaded one_for_one supervisor.
  Per ADR 0016 (adapter-crate oracle carve-out), no separate
  oracle file.

## Runtime stance

`Send + Sync` (all fields are `Send + Sync`; no interior
mutability). All BIF methods take `&mut self`, so shared access
across threads requires wrapping in `Arc<Mutex<SupervisorClient>>` --
but moving a `SupervisorClient` to another thread is safe. Matches
the rest of the live-node blocking family.

## Open questions

1. **Connection re-use across multiple `-blocking` families.** A tool
   builder driving cluster-style queries across multiple BIF families
   currently builds one client per family. A shared-connection
   abstraction is speculative ergonomics: no caller has surfaced
   multi-wrapper composition. Waits for a caller per
   `simplicity.md`.
2. **Supervision tree walk at the live tier.** Recursive traversal
   (call `which_children`, extract child supervisor pids, recurse)
   is a live-tier composition that tool builders would use. A typed
   `tree_walk(sup_ref)` iterator would compose the three query BIFs
   across a tree. Out-of-domain for a single-connection client; the
   right home is a `erly-cluster-fanout` style utility that can fan
   out across the pool. Note that both concurrent fan-out and tree
   walk are now classified out-of-domain in the scope doc.

## Notes on design choices

- **Connection-owning, not borrowing.** Same call as the rest of the
  live-node blocking family. v0.1 keeps the connection-owning shape for
  symmetry.
- **Error wrapping over flattening.** `SupervisorClientError` has its own
  variants (`BadRpc`, `UnexpectedReply`, `DecodeChild`, `MissingCountKey`,
  `MalformedCountValue`, `ChildMutationFailed`) that mirror the codec's
  `SupervisorError` rather than carrying a `Codec(SupervisorError)`
  wrapper. `From<SupervisorError>` flattens at the boundary so call sites
  use `?` naturally.
- **realotp test uses `kernel_sup`, not a custom supervisor.** Starting
  a custom supervisor would require either a callback module file or a
  complex inline eval expression. `kernel_sup` is always present and
  always has children, which is exactly the properties the test needs.
  The tradeoff is that we cannot assert specific child ids; we assert
  structural properties instead.

## Cross-references

Foundation primitives this live crate composes with:

- **Adapter trait.** Canonical at `erly-erldist` (sans-io tier, next to
  `DistMessage` / `DistEvent`); concrete impls in
  `erly-erldist-blocking::DistConnection` (plaintext) and
  `erly-erldist-tls-blocking::TlsDistConnection` (TLS).
  `SupervisorClient` is generic over the trait, so either transport works
  without code change at the call site.
- **Multi-peer.** Drive multiple `SupervisorClient` instances from a
  `erly-dist-pool-blocking::Pool` for cluster-wide supervision-tree walks. Each
  peer gets its own blocking wrapper sharing the pool's connection
  lifecycle.
- **Discovery + fan-out.** `erly-cluster-strategy` for peer discovery;
  `erly-cluster-fanout` for "snapshot every cluster member's
  `kernel_sup` children at once."
- **Connection health.** `DistConnection::health_check` and
  `DistConnection::stats` (`DistConnectionStats`) for observability
  around long-running supervision-tree monitoring; `lifecycle_events()`
  returns a `DistConnectionEvent` stream for reacting to disconnect /
  reconnect in supervisor-style callers.
- **Backpressure.** `DistConnection::send_blocking` for OTP-faithful
  sender suspension when the dist port is busy. The non-blocking `send`
  returning `WriteBufferFull` is the right call for event-loop callers.

This crate installs no peer-side state, so the `erly-anchor`
cleanup-on-disconnect pattern is not relevant here.
