# rizer-instrument-live

Status: ready
Release: v0.1
Layer: 5 (depends on `rizer-symbols`, `rizer-etf`,
`rizer-instrument`, `rizer-rpc`, `rizer-erldist-blocking`)
Peer-OTP: 21.0+ (per `instrument:allocations/0,1` and
`instrument:carriers/0,1` `since` doc; default range per
`docs/stewardship/peer-otp-range.md`)

## What this crate is

A typed live wrapper over the OTP allocator-instrumentation
BIFs. A tool builder calls `InstrumentLive::allocations(&opts)`
or `InstrumentLive::carriers(&opts)` and gets back an
[`Allocations`] or [`Carriers`] value -- the same typed shapes
`rizer-instrument` produces from a saved-to-disk ETF file --
without hand-assembling RPC envelopes or feeding raw bytes
through the static parser themselves.

The component pieces already exist in the toolbox:

- `rizer-rpc` builds `rpc:call` envelopes targeting
  `instrument:allocations/1` and `instrument:carriers/1`.
- `rizer-erldist-blocking` carries those envelopes over
  distribution.
- `rizer-instrument` decodes the reply ETF term into typed
  [`Allocations`] / [`Carriers`] values and surfaces the
  `{error, not_enabled}` operational signal via
  [`InstrumentError::NotEnabled`].

What this crate adds is the glue: the typed options structs
that map onto the BIFs' Erlang-map argument shape, the
encoded RPC envelope, the reply-shape unwrapping
(`{ok, Term}` vs `{error, not_enabled}` vs malformed),
and a connection type that owns the dist control plane
across many sequential snapshots.

This is the simplest of the phase-9.5 trigger-and-collect
adapters and serves as the template the others follow:
profiler-output static parsers (`rizer-{c,e,f}prof`,
`rizer-msacc`) all get live counterparts that look like this
crate, and the runtime-only queries (`rizer-process-info`,
`rizer-system-info`, `rizer-pg`, `rizer-global`,
`rizer-net-kernel`, `rizer-supervisor`,
`rizer-app-runtime`, `rizer-persistent-term`) follow the
same shape but without the static-parser hop.

Tool builders reach for this crate when they need:

- A live observability dashboard that snapshots allocator
  histograms on an interval (per-block-type heap pressure,
  per-NIF / per-driver attribution, carrier fragmentation).
- A diagnostic harness that captures one or more snapshots
  during a misbehaving workload's run and feeds them through
  the same `Allocations` / `Carriers` shapes as a saved-to-
  disk capture.
- A building block under the cluster explorer or a similar
  multi-purpose tool that walks each node and pulls
  allocator state.

References:

- `~/github/erlang/otp/lib/runtime_tools/src/instrument.erl`:
  - `allocations/0,1` (lines 89-190): options, the
    `{HistStart, Unscanned, #{Origin => #{Type => Hist}}}`
    `{ok, _}` shape, and the `{error, not_enabled}` signal
    when no allocator instances reported histograms.
  - `carriers/0,1` (lines 285-371): options (no `flags`),
    the `{HistStart, [{AllocatorType, InPool, TotalSize,
    UnscannedSize, Allocations, FreeBlocks}]}` shape, and the
    same `not_enabled` signal.
- `+M<S>atags` documentation (`erts/emulator/beman/erts_alloc.md`):
  per-allocator tagging configuration that controls which
  block types report histograms.
- `rizer-trace-live` is the prior phase-9.5 crate; we adopt
  its `Adapter` trait pattern for testability and the same
  `connect()` / `peer()` / `close()` surface for the
  connection type.

## Scope

A single connection type with two BIF wrappers, two options
structs, and a typed error.

### Crate-wide shape

```text
pub struct InstrumentLive<A: Adapter = DistConnection> { /* private */ }

impl InstrumentLive<DistConnection> {
    /// Connect to a remote BEAM node and prepare for snapshots.
    /// Standalone constructor per ADR 0022 (fabricated self_pid).
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, InstrumentLiveError>;

    /// Node-bound construction lives on the host crate per ADR 0025:
    /// see `Node::start_instrument_live` in `rizer-node`. It borrows
    /// a real local pid from the Node's ProcessRegistry, wires this
    /// client to the Node-owned adapter, and returns
    /// `(InstrumentLive, Pid)`. The entry point cannot live on
    /// `InstrumentLive` itself without violating the layer rule
    /// (rizer-node is layer 7, this crate is layer 5).
}

impl<A: Adapter> InstrumentLive<A> {
    /// Snapshot `instrument:allocations/0,1` per `opts`.
    /// Returns the same typed shape `rizer_instrument::parse_allocations_term`
    /// produces from a saved ETF blob; surfaces the `{error, not_enabled}`
    /// signal as [`InstrumentLiveError::NotEnabled`].
    pub fn allocations(
        &mut self,
        opts: &AllocationsOptions,
    ) -> Result<Allocations, InstrumentLiveError>;

    /// Snapshot `instrument:carriers/0,1` per `opts`.
    pub fn carriers(
        &mut self,
        opts: &CarriersOptions,
    ) -> Result<Carriers, InstrumentLiveError>;

    /// Peer info / negotiated dist flags, mirrored from the underlying
    /// `DistConnection` for diagnostic output.
    pub fn peer(&self) -> &PeerInfo;

    /// Explicit close. Equivalent to letting `InstrumentLive` drop;
    /// a call-site marker only. Unlike `DistConnection::close`, this
    /// does not return adapter-level teardown errors (the wrapper
    /// holds no resources of its own).
    pub fn close(self);
}
```

### Options shapes

```text
#[derive(Debug, Clone, Default)]
pub struct AllocationsOptions {
    /// Subset of scheduler ids to query. `None` lets the BIF default
    /// (every scheduler plus the global instance).
    pub scheduler_ids: Option<Vec<u32>>,
    /// Subset of allocator types (`eheap_alloc`, `binary_alloc`, ...).
    /// `None` lets the BIF default to every `alloc_util` allocator.
    pub allocator_types: Option<Vec<Atom>>,
    /// Upper bound of the first histogram bucket. `None` keeps the BIF
    /// default (128 for `allocations`).
    pub histogram_start: Option<u32>,
    /// Number of histogram buckets. `None` keeps the BIF default
    /// (18 for `allocations`).
    pub histogram_width: Option<u32>,
    /// Per-process / per-port / per-mfa attribution flags. Default is
    /// "no flags" -- atom-keyed origins only.
    pub flags: AllocationFlags,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AllocationFlags {
    pub per_process: bool,
    pub per_port: bool,
    pub per_mfa: bool,
}

#[derive(Debug, Clone, Default)]
pub struct CarriersOptions {
    pub scheduler_ids: Option<Vec<u32>>,
    pub allocator_types: Option<Vec<Atom>>,
    /// `None` keeps the BIF default (512 for `carriers`).
    pub histogram_start: Option<u32>,
    /// `None` keeps the BIF default (14 for `carriers`).
    pub histogram_width: Option<u32>,
}
```

`AllocationFlags` is a struct rather than a Vec<enum> because
the BIF accepts a list of `[per_process | per_port | per_mfa]`
where each entry is independent and there are exactly three
possible values; the struct shape is more ergonomic and rejects
duplicates by construction.

### Identity sources

Per ADR 0022, every client-style crate that synthesises caller
identity exposes two constructors -- one for the **standalone**
shape (no `rizer-node` present; identity is fabricated) and one
for the **Node-bound** shape (a hosting `rizer-node`'s
`ProcessRegistry` is the source of truth for the local pid).

- **Standalone** (`InstrumentLive::connect`). Synthesises a
  fabricated `self_pid` against the supplied `HandshakeIdentity`.
  The pid is never registered with any peer, serves only as the
  originator-slot value the wire format demands, and inherits
  the `block_call` Gleader divergence (see `docs/by-design.md`).
  Mode-A initiator-only consumers with no `rizer-node` use this
  path. This is the only constructor shipping today.

- **Node-bound** (`Node::start_instrument_live`, anticipated;
  hosted on `rizer-node` per ADR 0025).
  When a consumer is running a `rizer_node::Node`, the
  Node-bound constructor borrows a real local pid from the
  Node's `ProcessRegistry`, binds this client to it, and
  returns the pid to the consumer so they can `recv` on the
  mailbox. Reply routing lands in a real mailbox;
  `group_leader: self_pid` becomes meaningful (IO arrives as
  messages, not silent drops); peer-side
  `process_info(Pid, ...)` sees a real live pid. Lands when
  the first Node-hosted consumer materialises (likely Wave-4
  alongside `rizer-node`'s buildout).

Both constructors share the rest of the public surface
(allocations, carriers, peer, close); state-machine logic does
not branch on which constructor was used.

### Error type

```text
#[derive(Debug, thiserror::Error)]
pub enum InstrumentLiveError {
    /// Connect / dist-handshake failure during `connect`.
    Connect(DistBlockingError),
    /// Mid-call control-plane error from the underlying adapter.
    Adapter(Box<dyn StdError + Send + Sync>),
    /// RPC reply was an unexpected shape (not `{ok, _}` or
    /// `{error, not_enabled}`).
    UnexpectedReply { call: &'static str, term: Box<Term> },
    /// Remote BIF returned `{error, not_enabled}` -- no allocator
    /// instances responded with histograms for the requested types.
    /// Operationally expected; the caller toggles `+M<S>atags` (or
    /// equivalent) and retries.
    NotEnabled { call: &'static str },
    /// `{ok, Term}` reply could not be decoded by `rizer-instrument`.
    /// Wraps the upstream error so the consumer can match on the
    /// underlying decode failure.
    Decode {
        call: &'static str,
        source: InstrumentError,
    },
    /// The underlying connection did not negotiate `DFLAG_SPAWN`
    /// (erpc methods require it).
    SpawnNotNegotiated(SpawnNotNegotiated),
    /// Round-trip exceeded the per-call timeout.
    RpcTimeout { call: &'static str },
    /// Dist channel closed before the reply arrived.
    NodeDown { call: &'static str },
}
```

### Behavioural guarantees

1. **Stateless on the remote.** Neither BIF mutates remote
   state. There is no cleanup RPC; dropping `InstrumentLive`
   only closes the dist socket. A panicking consumer leaves
   no residue.
2. **Reentrant in sequence.** Multiple sequential
   `allocations()` / `carriers()` calls on the same
   `InstrumentLive` are supported. There is no
   one-call-per-instance compile-time constraint (unlike
   `rizer-trace-live`), because there is no in-flight remote
   state to multiplex.
3. **`NotEnabled` is operational, not fatal.** A consumer
   that retries after toggling `+M<S>atags` is the documented
   recovery path. We surface it as a typed variant rather
   than `UnexpectedReply` so consumers can match on it
   without inspecting the term.
4. **`NotEnabled` semantics match upstream.** Both BIFs
   return `{error, not_enabled}` when zero allocator
   instances reported histograms (`alloc_hist_receive(_, 0,
   _, _)` and `carrier_info_receive(_, 0, _)`). Per-allocator
   tagging is configured via `+M<S>atags`; default OTP 28
   tags binaries plus NIF / driver allocations. We surface
   the BIF's signal verbatim without trying to predict
   "would this configuration return data?"
5. **Decode errors do not invalidate the connection.** A
   `Decode` error -- ETF that decoded but did not match the
   `rizer-instrument` shape -- ends the call but leaves
   `InstrumentLive` usable. The next call starts cleanly.
   Errors at the dist layer (`Adapter`, `Connect`,
   `NodeDown`) *do* invalidate the connection; the consumer
   must reconnect.
6. **No silent option fix-up.** `histogram_start` and
   `histogram_width` are forwarded verbatim. The BIF's own
   guard (`HistStart >= 1, HistStart =< (1 bsl 28)`,
   `HistWidth >= 1, HistWidth =< 32`) rejects out-of-range
   values with `badarg`; we surface that as
   `UnexpectedReply { call: "instrument:allocations", .. }`
   carrying the `EXIT` shape verbatim. v0.1 does not
   pre-validate -- the BIF is the source of truth.

## Out of scope

### Out of domain

- **In-place histogram reshaping.** Resampling a returned
  histogram into different bucket boundaries is consumer
  logic; the typed shape from `rizer-instrument` is the
  raw output.
- **Aggregation across nodes.** "Snapshot allocations on
  every node in the cluster" composes `rizer-cluster` for
  membership with one `InstrumentLive` per node. This crate
  stays single-node.
- **Tagging configuration changes.** Toggling `+M<S>atags`
  requires a node restart -- not something a live wrapper
  can do. A consumer that detects `NotEnabled` reports it;
  this crate does not.
- **Salsa, async.** ADR 0002 / 0003. Layer 5 (I/O-allowed,
  sync). An async wrapper lands as a sibling adapter when a
  consumer demands.
- **Logging.** Foundation rule: return data, don't log.
  Diagnostic info is in `InstrumentLiveError`.

### Deferred (with engineering reason)

- **Streaming / paginated snapshots.** Both BIFs return
  monolithic terms; the OTP API does not expose a streamed
  shape, and synthesising one in Rust would require us to
  call the BIF many times with different `scheduler_ids`
  partitions and merge results. *Engineering reason:* the
  natural large-N case is many allocator types, not many
  schedulers; the consumer can already partition by
  `allocator_types` if a single call's reply size pressures
  memory. Lands when a consumer surfaces a workload where
  per-call reply size is the bottleneck.
- **`rizer-instrument-live-async`.** Async sibling adapter.
  ADR 0002 deferral; lands when an async consumer demands.
- **Criterion benchmarks.** Per ADR 0015. The hot path is
  per-call ETF decode owned by `rizer-etf` and
  `rizer-instrument`; the wrapper layer's overhead is one
  RPC envelope per call. Trigger: a consumer with a
  high-frequency snapshot workload that pressures wrapper
  overhead.
- **Per-call read-timeout knob.** v0.1 uses a fixed
  `DEFAULT_RPC_TIMEOUT` (5 seconds) matching trace-live.
  *Engineering reason:* the same tuning case applies (slow
  nodes, large allocator-type sets); lands when a consumer
  surfaces a workload that needs to deviate.
- **Validating options before sending.** OTP's BIF guards
  reject out-of-range histogram parameters; we forward and
  let the BIF say `badarg`. *Engineering reason:* duplicating
  the guards client-side risks drift across OTP versions;
  the BIF reply *is* the validation oracle. Lands as a
  cheap struct-method `validate(&self) -> Result<(), _>`
  if a consumer benefits from the round-trip-free check.

## Definition of done for v0.1

- `InstrumentLive::connect`, `InstrumentLive::allocations`,
  `InstrumentLive::carriers`, `InstrumentLive::peer`,
  `InstrumentLive::close` implemented as documented.
- `Adapter` trait abstracting the dist control plane (mirrors
  `rizer-trace-live::Adapter`); `DistConnection` impl ships;
  test-only mock recorded in `tests/`.
- `AllocationsOptions`, `CarriersOptions`, `AllocationFlags`,
  `InstrumentLiveError` defined.
- Layer 5 entry in `crates/xtask/src/main.rs::layer_map` with
  explicit edges to `rizer-rpc` (4),
  `rizer-erldist-blocking` (5, same-layer per ADR 0009),
  `rizer-instrument` (3), `rizer-symbols` (1), `rizer-etf` (2).
  No direct dep on `rizer-cookie` -- consumers wire it
  themselves (matching trace-live).
- Unit tests:
  - Options -> `instrument:allocations(Opts)` /
    `instrument:carriers(Opts)` argument encoding (golden ETF
    blobs covering each defaulted-vs-set combination, each
    `AllocationFlags` permutation, `scheduler_ids`,
    `allocator_types`).
  - Reply unwrapping: `{ok, Term}` -> decoded value,
    `{error, not_enabled}` -> `NotEnabled`, malformed shape
    -> `UnexpectedReply`, decoded but mismatched ETF ->
    `Decode { source: InstrumentError::_ }`.
  - Per-error-variant unit tests (`UnexpectedReply`,
    `NotEnabled`, `Decode`, `SpawnNotNegotiated`, `RpcTimeout`,
    `NodeDown`, `Adapter`).
  - Mock-adapter test: a sequence of `allocations` ->
    `carriers` -> `allocations` against a recorded mock
    confirms RPC envelopes are sent in order and the same
    `InstrumentLive` is reusable (Behavioural guarantee 2).
- Integration test against the mise-pinned OTP 28 toolchain:
  spawn an Erlang escript that boots a small named node,
  connect, call `allocations(default)`, assert at least one
  origin is returned with non-empty histograms (binaries
  are tagged by default in OTP 28 so the call should
  succeed); call `carriers(default)`, assert at least one
  carrier is returned. Second scenario (optional, only if
  cheap to set up): call `allocations` with
  `flags.per_process = true` and assert at least one `Pid`-
  origin entry appears.
- No separate oracle file. Per ADR 0016 (adapter-crate
  oracle carve-out), the wire-format oracle is owned by
  `rizer-instrument` and `rizer-etf`. This crate's added
  value over those is RPC encoding (covered by golden-ETF
  unit tests) and lifecycle wrapping (covered by the
  integration test). Format-decoder bias risk is upstream.
- All five gates green (build, test, clippy, fmt,
  check-layers).
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated from
  `candidate` to `v0.1 ready`.

## Trust model

The remote node is a BEAM the user has chosen to connect to,
authenticated via cookie at the dist layer. Same-access
caveat applies. Both BIFs are read-only; there is no remote
state to leak. RPC replies are typed-error-mapped (no panics
on malformed remote responses).

## Performance budget

- Workload: a snapshot every N seconds (typical: 1-60s
  interval). Per-call cost is dominated by:
  1. The BIF's gather phase on the remote (per-scheduler
     histogram aggregation).
  2. ETF decode of the reply, owned by `rizer-etf` and
     `rizer-instrument`.
- Budget: per-call overhead from this crate (RPC encode +
  reply unwrap) under 100 microseconds at typical reply
  sizes; the dominant cost is the ETF decode. Snapshot
  interval is workload-driven, not crate-driven.
- Memory: O(reply size). The decoder allocates the full
  `Allocations` / `Carriers` value; v0.1 does not stream.
- "Don't be embarrassing": a 1-Hz snapshot loop on a
  modestly-sized BEAM (8 schedulers, 30 allocator types)
  delivers without the wrapper becoming the bottleneck.
- Benchmarks: deferred per ADR 0015. Trigger: a consumer
  with a sustained-snapshot workload that pressures
  wrapper overhead.

## Test strategy

- **Unit tests** for options encoding (golden ETF blobs),
  reply unwrapping (each of `{ok, _}` / `{error,
  not_enabled}` / malformed / decode-mismatch), and
  per-error-variant coverage.
- **Mock-adapter test** confirms call sequencing and
  per-call independence (no leaked state between
  `allocations` and `carriers` on the same connection).
- **Real-fixture integration test** against the
  mise-pinned OTP 28: connect, call `allocations` and
  `carriers` with default options, assert non-empty
  results matching the upstream `instrument` shapes. Per
  ADR 0016, no separate oracle file; the format-decoder
  bias risk is owned by `rizer-instrument`.
- **No fuzz target.** Wire-format fuzzing is owned by
  `rizer-trace-events` (n/a here -- different format),
  `rizer-etf`, and `rizer-instrument`; this crate adds
  RPC envelope encoding (covered by golden-ETF unit tests)
  and reply unwrapping (covered by unit tests).
- **No proptest at v0.1.** Options combinatorics are small
  enough to enumerate; the hot path's per-byte property
  tests live in the upstream parsers.

## Runtime stance

I/O-allowed (Layer 5): owns a `DistConnection` (blocking I/O).
Std-only plus `rizer-symbols`, `rizer-etf`,
`rizer-instrument`, `rizer-rpc`, `rizer-erldist-blocking`,
and `thiserror`. No tokio, no async-std, no salsa, no
logging. `Send` (the underlying adapters are `Send`); not
`Sync` (one consumer per connection, by design).

## Open questions

1. **Carrier-options `flags` field.** The BIF signature for
   `carriers/1` accepts no `flags` map key (line 334 of
   `instrument.erl`), but the implementation merges in
   `flags => []` as part of `Defaults` and `carriers_flags/1`
   ignores it. v0.1 omits `flags` from `CarriersOptions`
   matching the spec. Revisit if a future OTP release
   surfaces meaningful carrier-flags semantics.
2. **Atom-keyed `allocator_types` vs typed enum.** OTP's
   set of `alloc_util` allocators is open (new ones land
   per minor release: `binary_alloc`, `eheap_alloc`,
   `ets_alloc`, `fix_alloc`, `ll_alloc`, `sl_alloc`, ...).
   v0.1 keeps `Vec<Atom>` to match `rizer-instrument`'s
   open-set treatment (`AllocationOrigin::Named(Atom)`).
   Revisit if a closed-enum view earns its place under a
   future analyzer crate that classifies allocator types.
3. **`+Mim true` emu flag required for OTP 28 `allocations/1`.**
   `instrument:allocations/1` crashes with `badarg` on OTP 28 unless
   the node is started with `+Mim true` (instrument-aware
   allocators). `OtpNodeSpec` has no `emu_flags` field today; adding
   one unblocks the instrument realotp tests and is generally useful
   for any future test needing custom emu flags. Trigger: the
   `emu_flags` field is added to `OtpNodeSpec` in `rizer-otp-harness`.

4. **Auto-include the `EXIT` shape in `UnexpectedReply`.**
   When `dispatch_gather` rejects bad histogram-knob
   values via `error(badarg)`, the wire reply lands as an
   `{badrpc, {EXIT, _}}` term. v0.1 carries that verbatim
   in `UnexpectedReply`. A future helper could parse the
   shape into a `BadArg { call }` variant; not earned at
   v0.1 because the verbatim term is informative enough
   for diagnostic logging.

## Notes on design choices

- **No session type, no `Drop` cleanup RPC.** Unlike
  trace-live, both BIFs are read-only and stateless on the
  remote. Methods are `&mut self`, return owned values, and
  Drop just closes the dist socket. The borrow on a
  separate session struct exists in trace-live to enforce
  one-tracer-at-a-time at compile time; no analogous
  invariant exists here.
- **Connection-owning, not borrowing.** An alternative API
  would be free functions that take `&mut DistConnection`,
  letting consumers share one connection across multiple
  wrapper crates. v0.1 keeps the connection-owning shape
  for symmetry with trace-live (the recurring phase-9.5
  pattern) and to keep the ergonomics simple. A
  shared-connection abstraction earns its place when a
  consumer surfaces the multi-wrapper composition need
  (likely under `rizer-cluster` or a similar multi-tool
  caller).
- **Defaulting via `Option`, not via a `Default` BIF call.**
  The `None` branches in our options structs forward as
  "key absent in the Erlang map," letting the BIF use its
  own defaults. This avoids hard-coding OTP-version-
  specific defaults in our types -- a future minor release
  that changes `histogram_start` defaults from 128 to 256
  is reflected automatically.
- **`AllocationFlags` as a struct, not `Vec<Flag>`.** The
  BIF accepts `[per_process | per_port | per_mfa]` -- three
  independent boolean flags. A struct rejects duplicate
  entries by construction, makes the absent-default case
  the natural starting point (`Default`), and matches how
  other rizer crates (e.g. `rizer-erldist::DFlags`) shape
  flag-bag arguments.
- **`InstrumentLiveError::Decode` wraps `InstrumentError`.**
  The static parser already has a typed-error vocabulary
  (`InvalidShape`, `InvalidCount`, `Etf`, `NotEnabled`,
  ...). Rather than re-type those locally, we propagate the
  upstream variant in `Decode { source }` so consumers can
  match on the same set of errors regardless of whether
  the source was a saved file or a live snapshot.
- **Two-step envelope handling.** `rizer-instrument`'s
  `parse_allocations_term` / `parse_carriers_term` already
  strip the `{ok, Inner}` envelope and map `{error,
  not_enabled}` to `InstrumentError::NotEnabled`. The
  wrapper would double-strip if it tried to unwrap the
  envelope first. Instead the wrapper does a *pre-check*
  on the reply:
  - `{error, not_enabled}` -> short-circuit to
    `InstrumentLiveError::NotEnabled` (the operationally-
    expected signal -- consumers want a typed variant
    independent of the static parser's shape decisions).
  - Anything that is not a 2-tuple starting with `ok` or
    `error` -> `UnexpectedReply` (catches `{badrpc, _}`
    and similar shapes upstream of any decode attempt).
  - Otherwise, hand the *full* `{ok, Inner}` 2-tuple to
    the static parser, which strips the envelope and
    decodes `Inner`. Decode failures map to
    `Decode { call, source }` -- a parser-side
    `InstrumentError::NotEnabled` cannot reach this branch
    because the `{error, not_enabled}` shape is intercepted
    upstream.
  This shape recurs when adapting this crate's pattern to
  another phase-9.5 live crate whose static parser also
  unwraps `{ok, _}` (the rule of thumb: pre-check for
  operationally-typed error shapes, otherwise pass through
  to the static parser unchanged).
- **Layer 5 vs layer 6.** Same reasoning as trace-live:
  this crate owns a `DistConnection` directly and is
  adapter-flavoured. Layer 6 (`rizer-cluster`) is the
  analysis-and-toolkit tier that *consumes* adapters;
  bumping `rizer-instrument-live` there would require a
  trait abstraction over blocking and a future async dist
  adapter without gaining layering hygiene.

## Cross-references

Foundation primitives this live crate composes with:

- **Adapter trait.** Canonical at `rizer-erldist` (sans-io
  tier, next to `DistMessage` / `DistEvent`); concrete impls
  in `rizer-erldist-blocking::DistConnection` (plaintext) and
  `rizer-erldist-tls-blocking::TlsDistConnection` (TLS). The
  `A: Adapter` generic on `InstrumentLive` accepts either
  transport without code change at the call site. (Earlier
  framing in this doc that referenced "mirrors
  `rizer-trace-live::Adapter`" pre-dates the trait moving to
  `rizer-erldist`; the canonical type lives upstream now --
  production wrappers re-export it via
  `pub use rizer_erldist::Adapter;`.)
- **Cleanup on disconnect (relevant).** `instrument`'s
  read-only BIFs (`allocations`, `carriers`) install no
  peer-side state by themselves -- the histograms they read
  come from the `+M<S>atags` config baked into the remote
  emulator. The relevant cleanup story is upstream of this
  crate (the operator who set `+Muatags` chose to leave it
  on). `rizer-anchor` is *not* needed for `InstrumentLive`
  as currently scoped; mentioned here only to spare future
  readers the search.
- **Multi-peer.** Drive multiple `InstrumentLive` instances
  from a `rizer-dist-pool::Pool` for cluster-wide
  allocator-state snapshots ("how is binary fragmentation
  trending across the cluster?").
- **Discovery + fan-out.** `rizer-cluster-strategy` for peer
  discovery; `rizer-cluster-fanout` for "snapshot allocator
  histograms on every cluster member at once."
- **Connection health.** `DistConnection::health_check` /
  `stats` / `lifecycle_events()` for observability around
  long-running monitoring sessions; particularly useful
  for sustained-snapshot workloads (the trigger condition
  named in the performance budget).
- **Backpressure.** `DistConnection::send_blocking` for
  OTP-faithful sender suspension when the dist port is busy.
  Reply sizes can be large with `per_process` / `per_port`
  / `per_mfa` flags set, which is the natural pressure
  point.
