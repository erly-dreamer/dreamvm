# erly-cprof-blocking

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-symbols`, `erly-etf`,
`erly-cprof`, `erly-rpc`, `erly-erldist-blocking`)
Peer-OTP: 19.0+ (cprof is a long-standing OTP tool; the module-
level `since` annotation is absent in cprof.erl but the BIF surface
wrapped here -- `start/*`, `pause/*`, `stop/*`, `restart/*`,
`analyse/*` -- has
been stable since at least OTP 19; default range per
`docs/stewardship/peer-otp-range.md`)

## What this crate is

A typed blocking wrapper over OTP's call-count profiling API. A tool
builder calls `CprofClient::sample(scope, duration)` to run a
controlled measurement window -- start breakpoints, sleep remotely,
analyse, stop -- and get back a `CprofAnalysis` value. Alternatively
the fine-grained controls (`start`, `pause`, `analyse`, `stop`,
`restart`) are available for longer profiling passes.

The component pieces already exist in the toolbox:

- `erly-rpc` builds `rpc:call` envelopes targeting
  `cprof:start/*`, `cprof:pause/*`, `cprof:analyse/*`,
  `cprof:stop/0`, and `cprof:restart/0`.
- `erly-erldist-blocking` carries those envelopes over
  distribution.
- `erly-cprof` decodes the `analyse/*` reply ETF term into
  typed `CprofAnalysis` values.

What this crate adds is the glue: a `CprofScope` enum that maps Rust
variants to the four `start/*` arities, the `sample(scope, duration)`
sugar that drives the full start-sleep-analyse-stop sequence with
window-aware timeouts, reply-shape unwrapping, and a connection type
that carries the dist control plane.

This is a lifecycle-flavoured live-node wrapper per ADR 0017's
lifecycle carve-out: the value-add is lifecycle ownership
(start/analyse/stop/restart orchestration), not a protocol codec
split. The crate stays single-crate; there is no separate sans-io
sibling because `erly-cprof` already owns the codec.

This crate is the blocking client half of the `erly-cprof` capability
triplet (ADR 0029). The sans-io codec is `erly-cprof`; the tokio sibling
is `erly-cprof-tokio` (Wave 4 work). All three share the same wire shape
and method names.

See `docs/stewardship/capability-family-shape.md` for the cross-crate shape
conventions (entry points, BadRpc lifting, group-leader handling, test strategy).

References:

- `~/github/erlang/otp/lib/tools/src/cprof.erl`:
  - `start/0` (line 72): all modules + on_load.
  - `start/1` (line 90): single module atom, MFA tuple, or
    trace-pattern spec.
  - `start/2` (line 102): module + function atoms.
  - `start/3` (line 119): module + function + arity.
  - `stop/0` (line 133): removes all breakpoints.
  - `stop/1` (line 150): single module atom, MFA tuple, or
    trace-pattern spec.
  - `stop/2` (line 162): module + function atoms.
  - `stop/3` (line 180): module + function + arity.
  - `restart/0` (line 187): zeroes counters without removing
    breakpoints.
  - `restart/1` (line 205): single module atom, MFA tuple, or
    trace-pattern spec.
  - `restart/2` (line 217): module + function atoms.
  - `restart/3` (line 236): module + function + arity.
  - `pause/0` (line 249): all modules + on_load; freezes counters.
  - `pause/1` (line 266): single module atom, MFA tuple, or
    trace-pattern spec.
  - `pause/2` (line 278): module + function atoms.
  - `pause/3` (line 296): module + function + arity.
  - `analyse/0` (line 310): delegates to `analyse(1)`.
  - `analyse/1` (line 333): all modules, configurable limit.
  - `analyse/2` (line 373): single module, configurable limit.

Tool builders reach for this crate when they need:

- A live call-count profiling primitive that measures what a remote
  BEAM actually called during a window ("which functions in lists
  got hot during this request burst?").
- A diagnostic harness that runs start/analyse/stop against a
  production-like node without shelling out to `erl` or writing
  custom RPC glue.
- A building block for multi-node profiling tools that compose
  one `CprofClient` per node (via `erly-cluster` for membership).

## Scope

A single connection type with nine BIF wrapper methods covering
nineteen OTP BIF arities (`start`, `pause`, `stop_scoped`, and
`restart_scoped` each collapse the four `start/*` / `pause/*` /
`stop/*` / `restart/*` arities into one method via `CprofScope`;
`analyse`, `analyse_limit`, and `analyse_module` cover the three
`analyse/*` arities; the unscoped `stop` and `restart` map onto
the single-arity BIFs `stop/0` and `restart/0`), a `CprofScope`
enum, one `sample` sugar method, and a typed error.

### Crate-wide shape

```text
pub enum CprofScope {
    All,
    OnLoad,
    Module(Atom),
    Function(Atom, Atom),
    Mfa(Atom, Atom, u32),
}

pub struct CprofClient<A: Adapter = DistConnection> { /* private */ }

impl CprofClient<DistConnection> {
    // Standalone constructor per ADR 0022 (fabricated self_pid).
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, CprofClientError>;

    // Node-bound construction lives on the host crate per ADR 0025:
    // see `Node::start_cprof_blocking` in `erly-node-blocking`. It borrows a
    // real local pid from the Node's ProcessRegistry, wires this
    // client to the Node-owned adapter, and returns
    // `(CprofClient, Pid)`. The entry point cannot live on
    // `CprofClient` itself without violating the layer rule
    // (erly-node-blocking is layer 7, this crate is layer 5).
}

impl<A: Adapter> CprofClient<A> {
    // ADR-0024 constructor for sharing an existing adapter across
    // multiple BIF families or wiring a non-default transport (TLS,
    // bespoke). Bypasses connect; useful for multi-family wrappers.
    // Also the entry point tests use with MockAdapter.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self;

    // Sugar: start -> sleep -> analyse -> stop.
    pub fn sample(
        &mut self,
        scope: &CprofScope,
        duration: Duration,
    ) -> Result<CprofAnalysis, CprofClientError>;

    // Fine-grained controls.
    pub fn start(&mut self, scope: &CprofScope) -> Result<u64, CprofClientError>;
    pub fn pause(&mut self, scope: &CprofScope) -> Result<u64, CprofClientError>;
    pub fn analyse(&mut self) -> Result<CprofAnalysis, CprofClientError>;
    pub fn analyse_limit(&mut self, limit: u32) -> Result<CprofAnalysis, CprofClientError>;
    pub fn analyse_module(
        &mut self,
        module: &Atom,
        limit: u32,
    ) -> Result<CprofAnalysis, CprofClientError>;
    pub fn stop(&mut self) -> Result<u64, CprofClientError>;
    pub fn stop_scoped(&mut self, scope: &CprofScope) -> Result<u64, CprofClientError>;
    pub fn restart(&mut self) -> Result<u64, CprofClientError>;
    pub fn restart_scoped(&mut self, scope: &CprofScope) -> Result<u64, CprofClientError>;

    // Per-client RPC timeout (default 5 s). Applies to every BIF method
    // and the non-sleep legs of sample.
    pub fn rpc_timeout(&self) -> Duration;
    pub fn set_rpc_timeout(&mut self, timeout: Duration);

    pub fn peer(&self) -> &PeerInfo;
    pub fn close(self);
}
```

### Identity sources

Per ADR 0022, every client-style crate that synthesises caller
identity exposes two constructors -- one for the **standalone**
shape (no `erly-node-blocking` present; identity is fabricated) and one
for the **Node-bound** shape (a hosting `erly-node-blocking`'s
`ProcessRegistry` is the source of truth for the local pid).

- **Standalone** (`CprofClient::connect`). Synthesises a
  fabricated `self_pid` against the supplied `HandshakeIdentity`.
  The pid is never registered with any peer, serves only as the
  originator-slot value the wire format demands, and inherits
  the `block_call` Gleader divergence (see `docs/by-design.md`).
  Mode-A initiator-only callers with no `erly-node-blocking` use this
  path. This is the only constructor shipping today.

- **Node-bound** (`Node::start_cprof_blocking`, **shipped**;
  hosted on `erly-node-blocking` per ADR 0025). When a
  caller is running a `erly_node_blocking::Node`, the Node-bound
  constructor borrows a real local pid from the Node's
  `ProcessRegistry`, binds this client to it, and returns the
  pid to the caller so they can `recv` on the mailbox.
  Reply routing lands in a real mailbox; `group_leader:
  self_pid` becomes meaningful (IO arrives as messages, not
  silent drops); peer-side `process_info(Pid, ...)` sees a
  real live pid.

Both constructors share the rest of the public surface (sample,
start, analyse, stop, restart, peer, close); state-machine
logic does not branch on which constructor was used.

### Wire-encode error

```text
/// Encode-side error from the wire layer; re-exported at the crate root.
pub enum WireEncodeError {
    /// `cprof:start/3` arity exceeds the u8 SMALL_INTEGER wire range (0..=255).
    ArityOutOfRange { arity: u32 },
}
```

`WireEncodeError` is returned by `encode_start_call` (via `_internals`) when
the `Mfa` arity in `CprofScope::Mfa` exceeds 255. It is re-exported at the
crate root (`pub use wire::WireEncodeError`) so callers handling the encode
path do not need to reach into the internal module.

### Error type

```text
#[derive(Debug, thiserror::Error)]
pub enum CprofClientError {
    Connect(DistBlockingError),
    Adapter(Box<dyn StdError + Send + Sync>),
    BadRpc { call: &'static str, reason: Box<Term> },
    UnexpectedReply { call: &'static str, term: Box<Term> },
    Decode { call: &'static str, source: CprofError },
    InvalidWindow(&'static str),
    SpawnNotNegotiated(SpawnNotNegotiated),
    WireEncode(WireEncodeError),
    RpcTimeout { call: &'static str },
    NodeDown { call: &'static str },
    ZeroCreation(erly_rpc::ZeroCreation),
}
```

`From<CprofError>` implemented (maps to `Decode { call: "cprof:analyse", source }`).
`From<SpawnNotNegotiated>` implemented.

### Behavioural guarantees

1. **`sample` drives a complete start-sleep-analyse-stop sequence.**
   Once a `start` request reaches the remote (i.e. the send succeeds),
   any subsequent failure attempts a best-effort `stop` to clear the
   breakpoints the remote may have installed. If the shared RPC client
   has already observed `NodeDown`, the cleanup attempt returns the cached
   closed-state error without sending another message. Failures before the
   initial send completes short-circuit without a stop attempt because no
   breakpoints could have been installed. The
   post-start failure branches:
   - *Start request failed before send completed (`Adapter`):* no message
     reached the remote, so no cleanup is needed.
   - *Start request was sent but the reply failed (`NodeDown`,
     `RpcTimeout`, or `Adapter` from polling / response traffic):*
     the start message may have reached the remote and installed
     breakpoints before the failure. A best-effort `stop` is attempted
     before returning the error. If the connection is already closed, the
     attempt is stopped by the shared RPC client's closed-state guard.
   - *Start reply decode fails:* `stop` is still attempted; the
     original error is returned.
   - *Analyse fails:* the analyse error is returned; `stop` is
     still attempted; any `stop` error is silently discarded.
   - *Analyse succeeds but `stop` fails:* the analyse result is
     returned; the `stop` error is silently discarded, leaving
     the caller unaware that breakpoints remain on the remote.
   - *Caller wants to detect `stop` failure:* use the fine-grained
     API (`start` / `analyse` / `stop` called separately) and
     inspect the `stop` result. The trade-off is documented in
     `docs/by-design.md` under "Why do `-live` `sample()` wrappers
     silently discard cleanup errors?".
2. **`start`/`pause`/`stop`/`restart` return counts, not unit.**
   The OTP BIFs return the number of matching instrumented
   functions as a non-negative integer. `pause` returns the same
   count `start` would for the same scope (cprof.erl `pause/3`:
   "the same as `start/*` with the same arguments would have
   returned"). This count is surfaced as `u64` so callers can
   confirm scope (e.g. `start(Module(m)) == 0` means `m` has no
   BEAM functions to instrument).
3. **`analyse/*` passes the reply verbatim to `erly_cprof::parse_term`.**
   No defensive coercion. `UnexpectedReply` fires for non-tuple
   shapes; `Decode` fires for tuple shapes that fail parse.
4. **Sleep timeout is window-aware.** The `timer:sleep/1` RPC deadline
   is `DEFAULT_RPC_TIMEOUT + duration` so a caller-supplied 30-
   second window does not trip the baseline 5-second timeout. This leg
   intentionally does not use the client value from `set_rpc_timeout`;
   that value covers fine-grained BIF methods and the start/analyse/stop
   legs of `sample`.
5. **Decode errors do not invalidate the connection.** A `Decode` or
   `UnexpectedReply` error ends the call but leaves `CprofClient`
   usable for subsequent calls. Errors at the dist layer (`Adapter`,
   `NodeDown`) do invalidate the connection.
6. **No Drop cleanup RPC.** `cprof:stop/0` is only called explicitly
   (by the caller or by `sample`'s cleanup step). Drop closes the
   dist socket. This matches msacc-blocking's and instrument-blocking's
   pattern: lifecycle responsibility stays with the caller for the
   fine-grained API; `sample` handles its own teardown.

## Out of scope

### Out of domain

- **`to_file` / output formatting.** I/O and presentation;
  out-of-domain for a live RPC adapter.
- **Multi-node fan-out.** "Profile every node in the cluster"
  composes `erly-cluster` for membership with one `CprofClient`
  per node. This crate stays single-node.
- **Salsa, async.** ADR 0002 / 0003. Layer 5 (I/O-allowed, sync).
- **Tokio runtime.** Handled by the sibling crate
  `erly-cprof-tokio` per ADR 0028 / ADR 0029. This crate is
  blocking-only by design.
- **Logging.** Foundation rule: return data, don't log.

### Deferred (with engineering reason)

- **Criterion benchmarks.** Per ADR 0015. Trigger: a caller
  with a sustained high-frequency profiling workload.

### Speculative ergonomics (ship when a caller anchors the shape)

- **`sample` with immediate analysis (no sleep).** A variant of
  `sample` that issues start, triggers a single RPC on the remote
  (e.g. a user-supplied function call), then analyses. Sugar over
  the existing fine-grained `start` / `analyse` / `stop` API; the
  shape of the "workload RPC" parameter is unanchored until a
  caller surfaces a concrete workload to drive between start and
  analyse.

## Definition of done for v0.1

- `CprofClient::connect`, `CprofClient::start`, `CprofClient::pause`,
  `CprofClient::analyse`, `CprofClient::analyse_limit`,
  `CprofClient::analyse_module`, `CprofClient::stop`,
  `CprofClient::stop_scoped`, `CprofClient::restart`,
  `CprofClient::restart_scoped`, `CprofClient::sample`,
  `CprofClient::peer`, `CprofClient::close` implemented as documented.
- `CprofScope` enum with `All`, `OnLoad`, `Module`, `Function`, `Mfa` variants.
- `CprofClientError` defined with all listed variants.
- `From<CprofError>` and `From<SpawnNotNegotiated>` implemented.
- Re-exports: `DecodeError`, `Term` (from `erly-etf`);
  `SpawnNotNegotiated`, `ZeroCreation` (from `erly-rpc`); `Atom`, `Mfa`
  (from `erly-symbols`).
  `Rpc` (from `erly-rpc`); `NodeName` (from `erly-symbols`);
  `DistBlockingError`, `DistConnection` (from `erly-erldist-blocking`,
  the default adapter and the error `Connect` carries).
- Layer 5 entry in `crates/xtask/src/main.rs::layer_map`.
- Workspace `Cargo.toml` member entry.
- Unit tests:
  - `tests/wire_encoding.rs`: argument encoding for all envelope
    encoders (start/0 All; start/1 OnLoad singleton-tuple; start/1
    Module; start/2 Function; start/3 Mfa; pause/0,1,2,3 mirroring
    start's arity table including OnLoad singleton-tuple and the
    arity-over-255 typed error; stop; restart; scoped stop/0,1,2,3 and
    restart/0,1,2,3 (All->arity-0, OnLoad singleton-tuple,
    arity-over-255 typed error); analyse/0,1,2; sleep). Small/Integer
    boundary verified for limit and sleep args.
  - `tests/lifecycle.rs`: mock-adapter sequencing: start/analyse/stop
    records three envelopes; sample records four (start, sleep,
    analyse, stop); drop sends nothing; decode error leaves connection
    usable; zero-duration sample short-circuits; channel close ->
    NodeDown; failing adapter -> Adapter; peer() roundtrip; restart
    envelope; RpcTimeout on start step still attempts cleanup stop;
    Adapter after start send attempts cleanup stop; NodeDown on sleep
    does not run analyse.
  - `tests/reply_unwrapping.rs`: start/pause/stop/restart integer/atom
    paths; pause scope-label (pause/0 vs pause/1) and badrpc; scoped
    stop/restart count / scope-label (stop/0 vs stop/1, restart/1,
    restart/3) / badrpc paths; analyse all-form/mod-form; analyse
    non-tuple/malformed-tuple;
    analyse_limit/analyse_module happy paths; sample happy flow;
    zero-duration InvalidWindow; start/sleep badrpc cleanup;
    decode-then-start sequence.
  - `src/error.rs` inline unit tests: per-variant display, From impls.
- Real-OTP integration tests (`tests/realotp.rs`, `OtpFixture`
  self-skip when `epmd` / `erl` are absent):
  sample(All, 50ms) -> non-empty analysis; start/analyse/stop
  sequence; restart zeroes counters; pause returns the same count
  as start and leaves counters readable via analyse.
- All five preflight gates green.
- Roadmap row updated to `ready (v0.1)`.

## Trust model

The remote node is a BEAM the user has chosen to connect to,
authenticated via cookie at the dist layer. Same-access caveat
applies. `analyse/*` is read-only. `start` / `pause` / `restart` /
`stop` set, freeze, or remove system-wide call-count breakpoints --
the same
operations available to any process on the BEAM. No `system_flag`
poking; no clearing of unrelated profilers.

## Performance budget

- Workload: one profiling pass per diagnostic run or test iteration.
  Not a high-frequency polling crate.
- Budget: per-call wrapper overhead under 100 microseconds at typical
  reply sizes.
- Memory: O(reply size). The decoder allocates the full `CprofAnalysis`
  value; v0.1 does not stream.
- Benchmarks: deferred per ADR 0015. Trigger: a caller with a
  sustained high-frequency profiling workload.

## Test strategy

- **Unit tests** for argument encoding (golden ETF shapes),
  lifecycle sequencing, reply unwrapping, and per-error-variant
  coverage.
- **Mock-adapter tests** confirm call sequencing and per-call
  independence.
- **Real-fixture integration tests** against the mise-pinned OTP
  toolchain: sample, start/analyse/stop, restart.
- **No separate oracle file.** Per ADR 0016 (adapter-crate oracle
  carve-out), the wire-format oracle lives in `erly-cprof` and
  `erly-etf`. This crate's added value is RPC encoding (covered by
  golden-ETF unit tests) and lifecycle wrapping (covered by the
  mock-adapter and real-OTP tests).

## Runtime stance

I/O-allowed (Layer 5): owns a `DistConnection` (blocking I/O).
Std-only plus `erly-symbols`, `erly-etf`, `erly-cprof`,
`erly-rpc`, `erly-erldist-blocking`, and `thiserror`. No tokio,
no async-std, no salsa, no logging. `Send`; not `Sync`.

## Open questions

1. **Should `sample` expose a configurable sleep timeout base?** v0.1
   uses `DEFAULT_RPC_TIMEOUT` (5s) plus `duration` for the sleep step.
   `set_rpc_timeout` tunes the fine-grained BIF methods and the
   start/analyse/stop legs of `sample`, but not the sleep leg's
   additional base budget. A caller with very large modules (slow
   `analyse`) or very tight latency budgets may want separate control
   over these values. Speculative ergonomics: no caller has hit the
   default yet. Same posture as msacc-blocking and
   instrument-blocking.

## Notes on design choices

- **`sample(scope, duration)` calls `timer:sleep/1` remotely.**
  Unlike `msacc:start(Tmo)` which blocks on the BEAM side
  internally, cprof has no built-in windowed start. The cleanest
  way to hold the remote for a measurement window without requiring
  the caller to orchestrate a second connection or a process-based
  timer is a single `timer:sleep/1` RPC between start and analyse.
  The remote-sleep approach is standard practice in OTP profiling
  scripts.
- **`CprofScope` over raw arities.** Exposing `start/0,1,2,3`
  as separate methods would work, but a single `start(&scope)`
  entry point is cleaner for callers building configurable
  profiling harnesses. The scope enum also makes the intent clear
  in test code.
- **`analyse`, `analyse_limit`, `analyse_module` as separate methods.**
  Three distinct signatures are cleaner than a single overloaded
  `analyse` that accepts optional parameters. The names directly
  mirror the OTP BIF arities.
- **`start` and `stop` return `u64` counts.** The raw OTP return
  value is the number of functions instrumented. Surfacing it
  lets callers detect scope misses (e.g. `start(Module(m)) == 0`
  means `m` was not loaded or has no instrumentable functions).
  Discarding it would require a separate probe call.
- **No Drop cleanup RPC.** Fine-grained lifecycle is the caller's
  responsibility. `sample` handles its own stop cleanup. This
  mirrors instrument-blocking and msacc-blocking and avoids surprising
  network calls during Drop.
- **Layer 5 lifecycle carve-out (ADR 0017).** The codec lives in
  `erly-cprof` (layer 3). The live wrapper is single-crate because
  the value-add is lifecycle orchestration, not a new protocol
  surface. Same reasoning as `erly-trace-blocking`, `erly-msacc-blocking`.

## Cross-references

Foundation primitives this live crate composes with:

- **Adapter trait.** Canonical at `erly-erldist` (sans-io tier, next to
  `DistMessage` / `DistEvent`); concrete impls in
  `erly-erldist-blocking::DistConnection` (plaintext) and
  `erly-erldist-tls-blocking::TlsDistConnection` (TLS). The `A: Adapter`
  generic on `CprofClient` accepts either transport without code change
  at the call site.
- **Cleanup on disconnect (high relevance).** `cprof:start/*` installs
  call-count breakpoints on the remote node; if the caller hard-exits
  mid-window, those breakpoints persist until an operator runs
  `cprof:stop/0`. Pair the start with `erly-anchor` so a remote anchor
  process trapping EXIT runs `cprof:stop()` when the dist channel drops.
  `sample()` already wraps `stop` in its drop path for graceful exits;
  anchor closes the kill-9 gap.
- **Multi-peer.** Drive multiple `CprofClient` instances from a
  `erly-dist-pool-blocking::Pool` for cluster-wide call-count profiling.
- **Discovery + fan-out.** `erly-cluster-strategy` for peer discovery;
  `erly-cluster-fanout` for "sample every cluster member's call counts
  during this window."
- **Connection health.** `DistConnection::health_check` / `stats` /
  `lifecycle_events()` for observability around long-running profiling
  passes.
- **Backpressure.** `DistConnection::send_blocking` for OTP-faithful
  sender suspension when the dist port is busy.
