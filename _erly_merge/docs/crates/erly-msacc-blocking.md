# erly-msacc-blocking

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-symbols`, `erly-etf`,
`erly-msacc`, `erly-rpc`, `erly-erldist-blocking`)
Peer-OTP: 19.0+ (per `msacc:available/0` `since` doc; default
range per `docs/stewardship/peer-otp-range.md`)

## What this crate is

A typed blocking wrapper over OTP's microstate-accounting API. A
tool builder calls `MsaccClient::sample(duration)` -- the BIF
runs a measurement window and returns a normalised counter
snapshot -- or `MsaccClient::stats()` for an instantaneous read,
and gets back an [`MsaccData`] value with the same shape
`erly-msacc` produces from a saved-to-disk capture.

The component pieces already exist in the toolbox:

- `erly-rpc` builds `rpc:call` envelopes targeting
  `msacc:available/0`, `msacc:start/1`, and `msacc:stats/0`.
- `erly-erldist-blocking` carries those envelopes over
  distribution.
- `erly-msacc` decodes the reply ETF term into typed
  [`MsaccData`] and surfaces both the `msacc_data` (raw
  microseconds) and `msacc_stats` (percentages) shapes.

What this crate adds is the glue: a typed Duration-shaped
window, the choice between `sample` (windowed) and `stats`
(instantaneous), reply-shape unwrapping, and a connection
type that carries the dist control plane.

A phase-9.5 trigger-and-collect adapter: `Adapter` trait abstraction,
`connect()` / `peer()` / `close()` surface, `Decode` error wrapping the
upstream `MsaccError`. No separate oracle file (ADR 0016 carve-out --
the format-decode oracle lives in `erly-msacc`). `msacc:start/1`'s
remote-window blocking shape forces an adjustable RPC timeout; each
`sample` is self-contained (`msacc:start/1` always ends in `stop()` on
the BEAM side), so no per-call lifecycle to multiplex.

Tool builders reach for this crate when they need:

- A blocking observability widget that snapshots scheduler
  microstate distribution on demand ("are schedulers spending
  time waiting on GC, sleep, or doing real work?").
- A profiling harness that runs a controlled measurement
  window during a workload and feeds the result through the
  same `MsaccData` shape as a saved-to-disk capture.
- A diagnostic primitive under a multi-purpose tool (cluster
  explorer, soak-test harness) that wants per-node msacc
  snapshots without managing the start / sleep / stop /
  collect dance themselves.

References:

- `~/github/erlang/otp/lib/runtime_tools/src/msacc.erl`:
  - `available/0` (line 147): availability probe.
  - `start/1` (lines 188-204): the `stop, reset, start, sleep,
    stop` window. Wraps `erlang:system_flag(microstate_accounting,
    _)` with a timeout. Returns `true`. **Blocks remotely
    for `Tmo` milliseconds.**
  - `stats/0` (line 306): collects the current
    accounting data and tags it `'$type' => msacc_data`.
  - `stats/2` (line 337): pure analysis transformation;
    not wrapped (consumers compose it client-side over the
    parsed `MsaccData`).
- `~/github/erlang/otp/erts/preloaded/src/erlang.erl`:
  - `statistics(microstate_accounting)` (referenced by
    `msacc:stats/0`): the underlying BIF. Not wrapped
    directly because its raw form lacks the `'$type'`
    discriminator that `erly-msacc`'s parser keys on.
- `erly-instrument-blocking` is the prior trigger-and-collect
  adapter; we adopt its shape unchanged and document
  msacc-specific choices in *Notes on design choices*.

This crate is the blocking client half of the `erly-msacc` capability
triplet (ADR 0029). The sans-io codec is `erly-msacc`; the tokio sibling
is `erly-msacc-tokio` (Wave 4 work). All three share the same wire shape
and method names.

See `docs/stewardship/capability-family-shape.md` for the cross-crate shape
conventions (entry points, BadRpc lifting, group-leader handling, test strategy).

## Scope

A single connection type with three BIF wrappers (one
windowed, two read-only), one options struct, and a typed
error.

### Crate-wide shape

```text
pub struct MsaccClient<A: Adapter = DistConnection> { /* private */ }

impl MsaccClient<DistConnection> {
    /// Connect to a remote BEAM node and prepare for snapshots.
    /// Standalone constructor per ADR 0022 (fabricated self_pid).
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, MsaccClientError>;

    /// Node-bound construction lives on the host crate per ADR 0025:
    /// see `Node::start_msacc_blocking` in `erly-node-blocking`. It borrows a
    /// real local pid from the Node's ProcessRegistry, wires this
    /// client to the Node-owned adapter, and returns
    /// `(MsaccClient, Pid)`. The entry point cannot live on
    /// `MsaccClient` itself without violating the layer rule
    /// (erly-node-blocking is layer 7, this crate is layer 5).
}

impl<A: Adapter> MsaccClient<A> {
    /// ADR-0024 constructor for sharing an existing adapter across
    /// multiple BIF families or wiring a non-default transport (TLS,
    /// bespoke). Bypasses `connect`; useful for multi-family wrappers.
    /// Also the entry point tests use with `MockAdapter`.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self;

    /// The per-call RPC timeout. Default: 5s. For `sample(duration)`
    /// the effective deadline is this value plus `duration`.
    pub fn rpc_timeout(&self) -> Duration;

    /// Set the per-call RPC timeout.
    pub fn set_rpc_timeout(&mut self, timeout: Duration);

    /// Probe `msacc:available/0`. Useful before `sample` /
    /// `stats` to avoid a stats call against a node where
    /// microstate accounting was disabled at boot.
    pub fn available(&mut self) -> Result<bool, MsaccClientError>;

    /// Run a controlled measurement window via `msacc:start(Tmo)`
    /// and return the resulting `msacc:stats/0` snapshot.
    /// The remote BEAM blocks for `duration`; the per-call RPC
    /// timeout is the underlying envelope timeout (default
    /// 5s) plus `duration`. Returns `MsaccData` of kind
    /// [`MsaccKind::Data`].
    pub fn sample(&mut self, duration: Duration)
        -> Result<MsaccData, MsaccClientError>;

    /// Read the current accounting data without starting a window
    /// (pure `msacc:stats/0`). Useful when accounting was already
    /// running on the remote and the consumer just wants a
    /// snapshot. Returns `MsaccData` of kind [`MsaccKind::Data`].
    pub fn stats(&mut self) -> Result<MsaccData, MsaccClientError>;

    /// Peer info / negotiated dist flags, mirrored from the
    /// underlying `DistConnection` for diagnostic output.
    pub fn peer(&self) -> &PeerInfo;

    /// Explicit close. Equivalent to letting `MsaccClient` drop;
    /// surfaced for symmetry with `erly-erldist-blocking`.
    pub fn close(self);
}
```

### Identity sources

Per ADR 0022, every client-style crate that synthesises caller
identity exposes two constructors -- one for the **standalone**
shape (no `erly-node-blocking` present; identity is fabricated) and one
for the **Node-bound** shape (a hosting `erly-node-blocking`'s
`ProcessRegistry` is the source of truth for the local pid).

- **Standalone** (`MsaccClient::connect`). Synthesises a
  fabricated `self_pid` against the supplied `HandshakeIdentity`.
  The pid is never registered with any peer, serves only as the
  originator-slot value the wire format demands, and inherits
  the `block_call` Gleader divergence (see `docs/by-design.md`).
  Mode-A initiator-only consumers with no `erly-node-blocking` use this
  path. This is the only constructor shipping today.

- **Node-bound** (`Node::start_msacc_blocking`, **shipped**; hosted
  on `erly-node-blocking` per ADR 0025). When a
  consumer is running a `erly_node_blocking::Node`, the Node-bound
  constructor borrows a real local pid from the Node's
  `ProcessRegistry`, binds this client to it, and returns the
  pid to the consumer so they can `recv` on the mailbox.
  Reply routing lands in a real mailbox; `group_leader:
  self_pid` becomes meaningful (IO arrives as messages, not
  silent drops); peer-side `process_info(Pid, ...)` sees a
  real live pid.

Both constructors share the rest of the public surface
(with_adapter, rpc_timeout, set_rpc_timeout, available, sample,
stats, peer, close); state-machine logic does not branch on which
constructor was used.

### Error type

```text
#[derive(Debug, thiserror::Error)]
pub enum MsaccClientError {
    /// Connect / dist-handshake failure during `connect`.
    Connect(DistBlockingError),
    /// Mid-call control-plane error from the underlying adapter.
    Adapter(Box<dyn StdError + Send + Sync>),
    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    BadRpc { call: &'static str, reason: Box<Term> },
    /// RPC reply was an unexpected shape.
    UnexpectedReply { call: &'static str, term: Box<Term> },
    /// Reply could not be decoded by `erly-msacc`.
    Decode { call: &'static str, source: MsaccError },
    /// Caller passed a `duration` of zero to `sample`; the BIF
    /// would accept it but produce a zero-window snapshot, which
    /// is almost certainly not what the consumer intended.
    /// Validated client-side because the cost of one round-trip
    /// for a useless result is real.
    InvalidWindow(&'static str),
    /// The underlying connection did not negotiate `DFLAG_SPAWN`
    /// (erpc methods require it).
    SpawnNotNegotiated(SpawnNotNegotiated),
    /// Round-trip exceeded the per-call timeout (window-aware).
    RpcTimeout { call: &'static str },
    /// Dist channel closed before the reply arrived.
    NodeDown { call: &'static str },
    /// The caller-supplied `HandshakeIdentity` carried `creation == 0`.
    ZeroCreation(erly_rpc::ZeroCreation),
}
```

### Behavioural guarantees

1. **No remote state leak from `sample`.** `msacc:start(Tmo)`
   internally calls `stop, reset, start, sleep, stop` and
   always finishes with the runtime flag turned back off.
   A `sample` that returns `Ok` *or* `Err` after the call
   reaches the remote leaves microstate accounting in the
   same enabled / disabled state it was in before the call
   (the BIF's design, not ours). Drop on `MsaccClient` only
   closes the dist socket; no cleanup RPC. *(The Err-after-
   the-call-reaches-remote path is predicted from the OTP
   BIF's documented `stop,reset,start,sleep,stop` shape;
   single-node CI exercises the happy path but cannot
   reliably interrupt the BIF mid-window to verify
   self-cleanup on error.)*
2. **`stats()` is non-mutating and works whether or not
   accounting is currently enabled.** The `msacc:stats/0` BIF
   reads `erlang:statistics(microstate_accounting)`, normalises
   counter units, and returns. It does not start, stop, or
   reset accounting. On any standard OTP build (compiled with
   `ERTS_ENABLE_MSACC`, the default since OTP 19), a `GATHER`
   request never returns `undefined`: when a thread's TSD is
   NULL (accounting disabled via `stop/0`), `reply_msacc`
   fetches the thread's frozen `ErtsMsAcc` struct via
   `get_msacc()` and replies with its last counter values
   (`erts/emulator/beam/erl_msacc.c:297-303`). Counters are
   zeroed only by an explicit `RESET`, never by disable or
   gather. So `stats()` after a `sample()` (which ends with
   accounting disabled) returns real measurement data -- the
   integration test exercises exactly this sequence. The
   `undefined` return documented in the type spec
   (`erts/preloaded/src/erlang.erl:9388` --
   `(microstate_accounting) -> [MSAcc_Thread] | undefined`) is
   the *compile-time* `--disable-microstate-accounting` build
   case, not runtime disable-via-`stop/0`. `available()` stays
   useful to detect that compile-time-disabled build, but is
   not required to avoid a crash on a standard node.
3. **Window timeouts scale with `duration`.** The internal
   per-call envelope timeout (5s default) is added to the
   `duration` argument for `sample` calls, so the consumer's
   blocking budget reflects "BEAM-side window + reasonable
   network slack" rather than "5s minus window."
4. **Reentrant in sequence.** Multiple sequential calls on
   the same `MsaccClient` are supported with no shared state.
   No compile-time one-call-per-instance constraint.
5. **Decode errors do not invalidate the connection.** A
   `Decode` error ends the call but leaves `MsaccClient`
   usable. Errors at the dist layer (`Adapter`, `Connect`,
   `NodeDown`) *do* invalidate the connection.
6. **Two-step envelope handling** (matches instrument-blocking):
   the wrapper pre-checks for the operationally-typed
   shapes (`available()` returns a bare `true` / `false`
   atom; `sample` and `stats` return a list directly with
   no `{ok, _}` envelope, since `msacc:stats/0` and
   `msacc:start/1` do not wrap success). Anything else is
   `UnexpectedReply`. The successful list reply is fed
   verbatim to `erly_msacc::parse_term`.

## Out of scope

### Out of domain

- **Standalone `start` / `stop` / `reset` primitives.** These
  flip a system-wide flag (`erlang:system_flag(microstate_accounting,
  _)`) that affects the entire BEAM. Without paired Drop
  cleanup, a Rust process that calls `start` and dies leaves
  the runtime accumulating counters indefinitely; with paired
  cleanup, we are committing to lifecycle ownership of a
  global flag we do not own. Consumers who need the primitives
  use `sample(duration)` (self-contained window) or accept
  responsibility for `start`/`stop` calls themselves via the
  raw RPC layer. Deferred listing below covers the case where
  a consumer surfaces a workload that needs the standalone
  primitives.
- **`stats/2` analysis transformations
  (`system_realtime`, `runtime`, `realtime`, `type`).** These
  are pure data manipulations over an `MsaccData` value and
  fit naturally in a consumer's analysis pipeline. Wrapping
  them as RPC calls would round-trip data we already have
  client-side. `erly-msacc` does not currently surface these
  analyses either; that is the right place for them when a
  consumer surfaces the need.
- **`to_file` / `from_file` / `print*` helpers.** I/O and
  formatting; out-of-domain for a live RPC adapter. Saved
  files are read by `erly-msacc` from disk; pretty-printing
  is consumer-side. **Additional constraint on `print/N`:**
  `msacc.erl:258` calls `io:format(group_leader(), ...)`
  against the worker's group leader. If this crate ever
  exposed `print/N` as RPC, the worker's `group_leader()`
  defaults to erly-rpc's synthesised `self_pid` (a dead
  pid) and the call would hang forever; the crate would
  need to adopt the `bootstrap_default_gleader` pattern
  (see `docs/stewardship/capability-family-shape.md` *Group-leader
  handling at connect time*). Parsing the typed `MsaccData`
  client-side avoids the bug class entirely; that is the
  load-bearing reason to keep `print*` out of this crate's
  surface.
- **Multi-node fan-out.** "Sample msacc on every node in the
  cluster" composes `erly-cluster` for membership with one
  `MsaccClient` per node. This crate stays single-node.
- **Salsa.** ADR 0003. Foundation crates only.
- **Tokio runtime -- handled by the sibling crate `erly-msacc-tokio` per
  ADR 0028. This crate is blocking-only.**
- **Logging.** Foundation rule: return data, don't log.

### Deferred (with engineering reason)

- **Standalone `start` / `stop` / `reset` primitives with
  per-instance lifecycle ownership.** A future API where
  `MsaccClient::start()` returns a `MsaccSession<'a>` whose
  Drop calls `stop()`. *Engineering reason:* the global
  system flag means lifecycle ownership has to handle "two
  consumers connected to the same node, only one of them
  meant to control the flag" -- not solvable by per-instance
  RAII alone. Either we ship without that property (consumers
  trample each other) or we layer in a coordination protocol
  that turns this into a phase-10-flavoured analysis crate.
  Lands when a consumer surfaces a workload that pressures
  the `sample(duration)` model -- e.g. "control accounting
  across a 60-second profiling pass while doing other RPC
  work in between."
- **Differential reset.** "Read counters, reset, return" as
  a single atomic primitive (the `msacc:start(Tmo)` BIF
  resets implicitly inside its window). *Engineering reason:*
  this requires `reset()` exposure that the standalone
  lifecycle deferral covers. Lands with that work.
- **`erly-msacc-tokio`.** Async sibling. Planned Wave 4
  work per ADR 0028 / ADR 0029 (the capability triplet); not
  deferred.
- **Criterion benchmarks.** Per ADR 0015. The hot path is
  per-call ETF decode owned by `erly-etf` and
  `erly-msacc`; the wrapper's overhead is one RPC envelope
  per call. Trigger: a consumer with a high-frequency
  snapshot workload that pressures wrapper overhead.
- **`stats/2`-style analysis on the live path.** The static
  parser does not expose the analysis transformations
  either; the right home is `erly-msacc` or a consumer-side
  helper. Lands when `erly-msacc` adds those.

## Definition of done for v0.1

- `MsaccClient::connect`, `MsaccClient::available`,
  `MsaccClient::sample`, `MsaccClient::stats`, `MsaccClient::peer`,
  `MsaccClient::close` implemented as documented.
- `Adapter` trait copied from instrument-blocking (production
  `DistConnection` impl, test mock recorded under `tests/`).
- `MsaccClientError` defined with all listed variants.
- Layer 5 entry in `crates/xtask/src/main.rs::layer_map`
  with explicit edges to `erly-rpc` (4),
  `erly-erldist-blocking` (5, same-layer per ADR 0009),
  `erly-msacc` (3), `erly-symbols` (1), `erly-etf` (2).
- Unit tests:
  - Argument encoding (golden ETF blobs): `msacc:available()`
    -> empty args; `msacc:start(Tmo)` -> `[Tmo]` with `Tmo`
    encoded as the integer milliseconds; `msacc:stats()` ->
    empty args.
  - Window-timeout arithmetic: `sample(duration)` extends
    the per-call timeout by `duration`. Verified via a mock
    adapter and a probe seam (without making the timeout
    public).
  - Reply unwrapping: `available()` `true` / `false` atom
    handling; `stats()` / `sample()` list-reply pass-through;
    malformed shape -> `UnexpectedReply`; decoded but
    mismatched ETF -> `Decode`.
  - `InvalidWindow` rejection: `sample(Duration::ZERO)`
    short-circuits client-side without sending an RPC.
  - Per-error-variant unit tests (`UnexpectedReply`, `Decode`,
    `InvalidWindow`, `RpcTimeout`, `NodeDown`, `Adapter`,
    `ZeroCreation`, `Connect`) as path tests through the public
    API or, where the variant is not reachable from any public
    method, as a `From`-impl / variant-shape test. The
    `SpawnNotNegotiated` variant is covered by a `From`-impl
    test only: every public query method on `MsaccClient`
    routes through `BlockingClient::run_rpc`, which never
    invokes erpc; the variant is preserved on the error type
    for sibling-crate uniformity and so a future `msacc:*`
    method that needs spawn (none documented today) can be
    added without widening the error surface.
  - Mock-adapter test: `available -> sample -> stats`
    sequence on one `MsaccClient` records four RPC envelopes
    in order (available, start, stats-from-sample, stats);
    Drop sends no extra envelopes.
- Integration test against the mise-pinned OTP toolchain:
  spawn an Erlang escript that boots a small named node
  (microstate accounting available by default in modern
  OTP), connect, call `available()` and assert true; call
  `sample(Duration::from_millis(100))` and assert the
  returned `MsaccData::threads()` is non-empty (every
  modern BEAM has scheduler threads accounted for); call
  `stats()` and assert the same. Real-OTP test mirrors
  trace-blocking / instrument-blocking's structure.
- No separate oracle file. Per ADR 0016 (adapter-crate
  oracle carve-out), the wire-format oracle is owned by
  `erly-msacc` and `erly-etf`. This crate's added value
  over those is RPC encoding (covered by golden-ETF unit
  tests) and lifecycle wrapping / window-timeout arithmetic
  (covered by the integration test pair).
- All five gates green (build, test, clippy, fmt,
  check-layers).
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated from
  `candidate` to `v0.1 ready`.

## Trust model

The remote node is a BEAM the user has chosen to connect to,
authenticated via cookie at the dist layer. Same-access
caveat applies. `available` and `stats` are read-only.
`sample` toggles the system-wide msacc flag during its
window but always restores the prior state via the BIF's
own design; we do not rely on Rust-side cleanup for that
property.

## Performance budget

- Workload: a snapshot every N seconds (typical: 1-60s
  interval) or one ad-hoc `sample(window)` per diagnostic
  pass. Per-call cost is dominated by:
  1. The remote BIF's measurement (constant for `stats`,
     blocking for `sample`'s window).
  2. ETF decode of the reply, owned by `erly-etf` and
     `erly-msacc`.
- Budget: per-call wrapper overhead under 100 microseconds
  at typical reply sizes.
- Memory: O(reply size). The decoder allocates the full
  `MsaccData` value; v0.1 does not stream.
- Benchmarks: deferred per ADR 0015. Trigger: a consumer
  with a sustained snapshot workload that pressures
  wrapper overhead.

## Test strategy

- **Unit tests** for argument encoding (golden ETF blobs),
  reply unwrapping, window-timeout arithmetic, and
  per-error-variant coverage.
- **Mock-adapter test** confirms call sequencing and
  per-call independence.
- **Real-fixture integration test** against the
  mise-pinned OTP toolchain: connect, call `available`, `sample`,
  `stats` and assert non-empty results matching `erly-msacc`'s
  shape expectations.
- **No fuzz target.** Wire-format fuzzing is owned by
  `erly-etf` and `erly-msacc`.
- **No proptest at v0.1.** Encoding combinatorics are tiny.

## Runtime stance

I/O-allowed (Layer 5): owns a `DistConnection` (blocking I/O).
Std-only plus `erly-symbols`, `erly-etf`, `erly-msacc`,
`erly-rpc`, `erly-erldist-blocking`, and `thiserror`. No
tokio, no async-std, no salsa, no logging. `Send`; not
`Sync`.

## Open questions

1. **Should `available() == false` short-circuit `sample` /
   `stats` with a typed `NotAvailable` error?** **Decided:
   no.** No `NotAvailable` variant; the wrapper does not
   pre-check `available()` on behalf of the consumer. Per
   `docs/stewardship/resilience.md`, the blocking wrapper returns
   data and surfaces the dist transport's typed errors --
   baking the policy "treat disabled accounting as
   `NotAvailable`" would commit this crate to a remote
   pre-check on every call and define a synthetic error class
   that does not exist at the BIF layer. Consumers compose
   `available()` then `stats()` / `sample()` themselves; the
   crash path on accounting-disabled remotes (Guarantee 2)
   surfaces as `Decode` / `UnexpectedReply`, which is the
   honest signal that the consumer skipped the composition.
2. **Per-call configurable timeout knob.** Like
   instrument-blocking, v0.1 uses a fixed envelope-timeout
   constant (plus the window adjustment for `sample`). The
   trigger to expose this is the same: a consumer surfaces a
   workload that pressures the default.
3. **Surface `MsaccKind::Stats` results.** The static parser
   accepts both `msacc_data` (raw counters) and `msacc_stats`
   (percentages). The BIFs we wrap (`stats/0`) only produce
   `msacc_data`. To produce `msacc_stats` over the wire, we
   would need to either ship a small remote helper or wrap
   `msacc:stats/2` analyses round-trip-style. Neither earns
   its place at v0.1; the consumer can transform `MsaccData`
   client-side.
4. **Cross-instance `sample` interleaving.** Behavioural
   guarantee 4 covers reentrant-in-sequence on a single
   `MsaccClient`. `sample` issues two RPCs (`msacc:start(Tmo)`
   then `msacc:stats/0`); two callers running `sample`
   concurrently against the same node could see their start
   windows overlap. The BIF's `stop, reset, start, sleep,
   stop` sequence is not atomic across operators -- this is
   a remote-side property, not something we can fix in the
   wrapper. Lands as a documented constraint when an
   observability tool surfaces a workload where two
   independent processes might sample the same node
   simultaneously; the deferred standalone-primitives entry
   covers the same coordination question.

## Notes on design choices

- **`sample(Duration)` over `start()` / `stop()` /
  `reset()` primitives.** The lifecycle primitives flip a
  global system flag with no per-instance ownership.
  `sample(duration)` is self-contained on the BEAM side
  (the BIF always ends in `stop()`), so it has no leak
  shape. Standalone primitives are deferred until a
  consumer surfaces a workload that needs them.
- **No `Drop` cleanup RPC.** Same reasoning as
  instrument-blocking: both `available` and `stats` are
  read-only, and `sample` self-cleans on the BEAM side.
  Drop just closes the dist socket.
- **Connection-owning, not borrowing.** Same as
  instrument-blocking -- consistent phase-9.5 shape; a
  shared-connection abstraction earns its place when a
  consumer surfaces multi-wrapper composition.
- **Window-timeout arithmetic baked into `sample`.** The
  per-call envelope deadline is `DEFAULT_RPC_TIMEOUT +
  duration`. Without that, a consumer asking for a 10-
  second window would always see `RpcTimeout` because the
  default is 5s. Hard-coded baseline plus user-supplied
  window is the simplest correct shape.
- **`InvalidWindow(_)` for zero-duration `sample`.** A zero
  window is a no-op snapshot dressed up as a measurement;
  client-side rejection saves a round-trip and produces a
  clearer error than the "your data is just current
  counters" surprise the BIF would produce.
- **Layer 5 vs layer 6.** Same reasoning as instrument-blocking
  / trace-blocking: this crate owns a `DistConnection` directly
  and is adapter-flavoured.

## Cross-references

Foundation primitives this live crate composes with:

- **Adapter trait.** Canonical at `erly-erldist` (sans-io tier,
  next to `DistMessage` / `DistEvent`); concrete impls in
  `erly-erldist-blocking::DistConnection` (plaintext) and
  `erly-erldist-tls-blocking::TlsDistConnection` (TLS). The
  `A: Adapter` generic on `MsaccClient` accepts either transport
  without code change at the call site. (Earlier framing in this
  doc that referenced "Adapter trait copied from instrument-blocking"
  pre-dates the trait moving to `erly-erldist`; the canonical
  type lives upstream now -- production wrappers re-export it
  via `pub use erly_erldist::Adapter;`.)
- **Cleanup on disconnect (relevant).** `msacc:start/0,1` toggles
  the `microstate_accounting` system flag on the remote node;
  the flag persists until `msacc:stop/0` runs. `sample()` always
  ends in `stop` on the BEAM side, so graceful exits are clean,
  but a hard-killed consumer mid-window leaves accounting
  enabled. Pair the start with `erly-anchor` so a remote
  anchor process trapping EXIT runs `msacc:stop()` when the
  dist channel drops.
- **Multi-peer.** Drive multiple `MsaccClient` instances from a
  `erly-dist-pool-blocking::Pool` for cluster-wide microstate snapshots.
- **Discovery + fan-out.** `erly-cluster-strategy` for peer
  discovery; `erly-cluster-fanout` for "snapshot scheduler
  microstate on every cluster member during this window."
- **Connection health.** `DistConnection::health_check` /
  `stats` / `lifecycle_events()` for observability around
  long-running monitoring sessions.
- **Backpressure.** `DistConnection::send_blocking` for
  OTP-faithful sender suspension when the dist port is busy.
