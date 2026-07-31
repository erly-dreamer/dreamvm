# erly-eprof-blocking

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-symbols`, `erly-etf`,
`erly-eprof`, `erly-file`, `erly-rpc`, `erly-rpc-blocking`,
`erly-erldist`, `erly-erldist-blocking`)
Peer-OTP: R14B+ (eprof gen_server redesign landed in R14B; the
`start_profiling/1,2,3` + `stop_profiling/0` + `analyze/2` surface
wrapped here has been stable since that release; `since` annotation
on `start_profiling/3` is OTP R16B01)

## What this crate is

A typed blocking wrapper over OTP's call-time profiling API. A tool
builder calls `EprofClient::sample(scope, duration)` to run a
controlled measurement window -- start the eprof gen_server, log to
a temp file, start_profiling, sleep remotely, stop_profiling, analyze,
retrieve the file, parse -- and get back an `EprofAnalysis` value.
Alternatively the fine-grained controls (`start`, `log`,
`start_profiling`, `stop_profiling`, `analyze`, `stop`) are available
for longer profiling passes.

The component pieces already exist in the toolbox:

- `erly-rpc` builds `rpc:call` envelopes targeting
  `eprof:start/0`, `eprof:log/1`, `eprof:start_profiling/2`,
  `eprof:stop_profiling/0`, `eprof:analyze/2`, `eprof:stop/0`,
  `file:read_file/1`, `file:delete/1`, `timer:sleep/1`, and
  `erlang:processes/0`.
- `erly-erldist-blocking` carries those envelopes over
  distribution.
- `erly-eprof` parses the analysis text written by `eprof:analyze/2`
  into typed `EprofAnalysis` values.

What this crate adds is the glue: an `EprofScope` enum that maps Rust
variants to rootset lists, an `EprofPattern` type for the trace-pattern
argument, the `sample(scope, pattern, duration)` sugar that drives the
full gen_server-start / log / profiling / analyze /
file-retrieve / parse sequence with window-aware timeouts and a
connection type that carries the dist control plane.

eprof differs from cprof in a fundamental way: `eprof:analyze/*`
does not return a term -- it writes to stdout and to the file set by
`eprof:log/1` and returns `ok` or `nothing_to_analyze`. To obtain
typed output, this crate redirects output to a known temp file
(`/tmp/erly_eprof_blocking_<peer>.log`), calls `analyze(total, [])` or
`analyze(procs, [])`, retrieves the file via `file:read_file/1`, and
parses locally with `erly_eprof::parse`. The temp file is deleted
after a successful parse (best-effort).

This is a lifecycle-flavoured live-node wrapper per ADR 0017's
lifecycle carve-out: the value-add is lifecycle ownership
(gen_server start / profiling start / stop / analyze / gen_server stop
orchestration), not a protocol codec split. The crate stays single-crate;
there is no separate sans-io sibling because `erly-eprof` already owns
the codec.

This crate is the blocking client half of the `erly-eprof` capability
triplet (ADR 0029). The sans-io codec is `erly-eprof`; the tokio sibling
is `erly-eprof-tokio` (Wave 4 work). All three share the same wire shape
and method names.

See `docs/stewardship/capability-family-shape.md` for the cross-crate shape
conventions (entry points, BadRpc lifting, group-leader handling, test strategy).

References:

- `~/github/erlang/otp/lib/tools/src/eprof.erl`:
  - `start/0` (line 92): starts the eprof gen_server.
  - `stop/0` (line 97): stops the gen_server; returns `stopped`.
  - `log/1` (line 323): redirect output to file.
  - `start_profiling/1` (line 335): rootset-only variant; not
    wrapped (crate always passes a pattern).
  - `start_profiling/2` (line 345): rootset + pattern; the variant
    wrapped by this crate. Returns `profiling` or `{error, Reason}`.
  - `stop_profiling/0` (line 379): returns `profiling_stopped` or
    `profiling_already_stopped`.
  - `analyze/2` (line 145): `analyze(Type, [])` where `Type` is
    `total` (single aggregate block) or `procs` (one block per traced
    pid); returns `ok` or `nothing_to_analyze`.

Tool builders reach for this crate when they need:

- A live call-time profiling primitive that measures what a remote
  BEAM actually spent time on during a window ("which functions in
  my_app took the most microseconds during this request burst?").
- A diagnostic harness that runs start_profiling / analyze / stop
  against a production-like node without shelling out to `erl` or
  writing custom RPC glue.
- A building block for multi-node profiling tools that compose
  one `EprofClient` per node (via `erly-cluster` for membership).

## Scope

A single connection type with nine BIF wrappers (`start/0`,
`log/1`, `start_profiling/2` via `EprofScope` + `EprofPattern`,
`stop_profiling/0`, `analyze/2` in both total and procs modes
(`analyze` and `analyze_procs`), `stop/0`, plus internal
`file:read_file/1` and `file:delete/1`), an `EprofScope` enum,
an `EprofPattern` type, one `sample` sugar method, and a typed error.

### Crate-wide shape

```text
pub enum EprofScope {
    Empty,
    Named(Vec<Atom>),
    Pids(Vec<Pid>),
    AllProcesses,
}

pub struct EprofPattern {
    pub module:   PatternPart,
    pub function: PatternPart,
    pub arity:    PatternArity,
}

pub enum PatternPart { Any, Atom(Atom) }
pub enum PatternArity { Any, Exact(u8) }

impl EprofPattern {
    pub const ANY: Self;
    pub fn module(name: Atom) -> Self;
    pub fn module_function(module: Atom, function: Atom) -> Self;
    pub fn mfa(module: Atom, function: Atom, arity: u8) -> Self;
}

pub struct EprofClient<A: Adapter = DistConnection> { /* private */ }

impl EprofClient<DistConnection> {
    // Standalone constructor per ADR 0022 (fabricated self_pid).
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, EprofClientError>;

    // Node-bound construction lives on the host crate per ADR 0025:
    // see `Node::start_eprof_blocking` in `erly-node-blocking`. It borrows a
    // real local pid from the Node's ProcessRegistry, wires this
    // client to the Node-owned adapter, and returns
    // `(EprofClient, Pid)`. The entry point cannot live on
    // `EprofClient` itself without violating the layer rule
    // (erly-node-blocking is layer 7, this crate is layer 5).
}

impl<A: Adapter> EprofClient<A> {
    // ADR-0024 constructor for sharing an existing adapter across
    // multiple BIF families or wiring a non-default transport (TLS,
    // bespoke). Bypasses connect; useful for multi-family wrappers.
    // Also the entry point tests use with MockAdapter.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self;

    // Sugar: start gen_server, log, start_profiling, sleep,
    // stop_profiling, analyze, read_file, parse, stop gen_server.
    pub fn sample(
        &mut self,
        scope: &EprofScope,
        pattern: &EprofPattern,
        duration: Duration,
    ) -> Result<EprofAnalysis, EprofClientError>;

    // Fine-grained controls.
    pub fn start(&mut self) -> Result<(), EprofClientError>;
    pub fn log(&mut self) -> Result<(), EprofClientError>;
    pub fn start_profiling(
        &mut self,
        scope: &EprofScope,
        pattern: &EprofPattern,
    ) -> Result<(), EprofClientError>;
    pub fn stop_profiling(&mut self) -> Result<(), EprofClientError>;
    pub fn analyze(&mut self) -> Result<EprofAnalysis, EprofClientError>;
    pub fn analyze_procs(&mut self) -> Result<EprofAnalysis, EprofClientError>;
    pub fn stop(&mut self) -> Result<(), EprofClientError>;

    // Per-call timeout overrides for the analyze-heavy methods.
    // Use these on nodes with thousands of loaded modules where the 30s
    // ANALYZE_RPC_TIMEOUT safe-default is insufficient.
    pub fn stop_profiling_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<(), EprofClientError>;
    pub fn analyze_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<EprofAnalysis, EprofClientError>;
    pub fn analyze_procs_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<EprofAnalysis, EprofClientError>;

    // Per-client RPC timeout (default 5 s). Applies to every BIF method
    // except stop_profiling, analyze, and analyze_procs which use
    // ANALYZE_RPC_TIMEOUT. Use the _with_timeout variants above to
    // control those calls individually.
    pub fn rpc_timeout(&self) -> Duration;
    pub fn set_rpc_timeout(&mut self, timeout: Duration);

    // Connectivity probe: sends erlang:node/0 and returns the peer's
    // node atom on success. Used internally at connect time to bootstrap
    // the default group-leader (erlang:whereis(user)); also useful to
    // callers as a lightweight connectivity check before starting a
    // profiling session.
    pub fn probe(&mut self) -> Result<Atom, EprofClientError>;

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

- **Standalone** (`EprofClient::connect`). Synthesises a
  fabricated `self_pid` against the supplied `HandshakeIdentity`.
  The pid is never registered with any peer, serves only as the
  originator-slot value the wire format demands, and inherits
  the `block_call` Gleader divergence (see `docs/by-design.md`).
  Mode-A initiator-only callers with no `erly-node-blocking` use this
  path. This is the only constructor shipping today.

- **Node-bound** (`Node::start_eprof_blocking`, **shipped**; hosted
  on `erly-node-blocking` per ADR 0025). When a
  caller is running a `erly_node_blocking::Node`, the Node-bound
  constructor borrows a real local pid from the Node's
  `ProcessRegistry`, binds this client to it, and returns the
  pid to the caller so they can `recv` on the mailbox.
  Reply routing lands in a real mailbox; `group_leader:
  self_pid` becomes meaningful (IO arrives as messages, not
  silent drops); peer-side `process_info(Pid, ...)` sees a
  real live pid.

Both constructors share the rest of the public surface (sample,
start / log / start_profiling / stop_profiling / analyze /
stop, peer, close); state-machine logic does not branch on
which constructor was used.

### Error type

```text
#[derive(Debug, thiserror::Error)]
pub enum EprofClientError {
    Connect(DistBlockingError),
    Adapter(Box<dyn StdError + Send + Sync>),
    BadRpc { call: &'static str, reason: Box<Term> },
    UnexpectedReply { call: &'static str, term: Box<Term> },
    Decode { call: &'static str, source: EprofError },
    FileRead(#[source] FileError),
    FileReadUtf8,   // file:read_file returned ok but binary is not valid UTF-8
    NothingToAnalyze,
    AlreadyProfiling,
    SetProcessTraceFailed { failed_pid: Pid },
    InvalidWindow(&'static str),
    SpawnNotNegotiated(SpawnNotNegotiated),
    RpcTimeout { call: &'static str },
    NodeDown { call: &'static str },
    ZeroCreation(erly_rpc::ZeroCreation), // HandshakeIdentity had creation == 0 (ADR 0012)
}
```

`From<EprofError>` implemented (maps to `Decode { call: "eprof:analyze/2", source }`).
`From<FileError>` implemented (maps to `FileRead`).
`From<SpawnNotNegotiated>` implemented.
`From<ZeroCreation>` implemented (maps to `ZeroCreation`).

### Behavioural guarantees

1. **`sample` drives a complete lifecycle sequence.** `stop_profiling`
   is attempted if `start_profiling` succeeded. `eprof:stop/0` is
   always attempted after any post-step-1 failure so the gen_server
   does not leak (`client.rs`: "always attempted"). If
   `start_profiling` itself fails (including mid-way through the
   `AllProcesses` pid-expansion step), no tracing was installed and
   `stop_profiling` is not called, but `eprof:stop/0` is. The
   `already_started` is treated as Ok for subsequent sessions.
   The first failure is returned; cleanup errors are dropped. See
   `docs/by-design.md` ->
   "Why do `-live` `sample()` wrappers silently discard cleanup
   errors?" for the family-wide rationale.
2. **`start_profiling` / `stop_profiling` return unit.** eprof's
   start/stop returns atoms, not counts. The profiling API is
   process-scoped, not function-scoped; there is no function count
   to surface.
3. **`eprof:start/0` `already_started` is treated as success.**
   eprof is a singleton gen_server; `already_started` means it is
   available for profiling.
4. **`stop_profiling`'s `profiling_already_stopped` is treated as
   success.** The server is not profiling; the caller's intent
   is satisfied.
5. **`analyze` passes the retrieved text verbatim to
   `erly_eprof::parse`.** No defensive coercion. `NothingToAnalyze`
   fires when eprof reports no data. `FileRead` fires when the
   `file:read_file/1` RPC fails. `Decode` fires when the text
   does not match the eprof analysis format.
6. **Sleep timeout is window-aware.** The `timer:sleep/1` RPC
   deadline is `DEFAULT_RPC_TIMEOUT + duration`.
7. **Decode errors do not invalidate the connection.** A `Decode`
   or `UnexpectedReply` error ends the call but leaves `EprofClient`
   usable for subsequent calls. Errors at the dist layer (`Adapter`,
   `NodeDown`) do invalidate the connection.
8. **No Drop cleanup RPC.** `eprof:stop/0` is only called explicitly
   (by the caller or by `sample`'s cleanup step). Drop closes the
   dist socket.
9. **`eprof:stop/0` uses `DEFAULT_RPC_TIMEOUT` (5s); `stop_profiling` and
   `analyze` use `ANALYZE_RPC_TIMEOUT` (30s) as a safe default.**
   `stop_profiling` triggers `eprof`'s `collect_bpd` pass: for every module
   returned by `code:all_loaded()` it calls `erlang:trace_info` per MFA.
   `analyze` walks the same per-MFA table to write the report. Wall time
   scales with module count. `ANALYZE_RPC_TIMEOUT` (30s) is sized for
   small-to-medium nodes (up to ~hundreds of loaded modules). On nodes
   with thousands of loaded modules and a wildcard `EprofPattern::ANY`
   pattern, 30s can be insufficient. In those cases use the explicit-
   timeout variants: `stop_profiling_with_timeout`, `analyze_with_timeout`,
   `analyze_procs_with_timeout`. Set the deadline generously: these are
   one-time per-profile bookend steps.
10. **Temp file path is per-peer / derived from the peer node name.**
   `/tmp/erly_eprof_blocking_<peer>.log` (the `<peer>` segment is the
   connection's peer node name, sanitised) is used for `eprof:log/1` and
   `file:read_file/1`. The path is not caller-configurable. Tool builders
   run one profiling pass at a time per peer; concurrent sessions against
   the same peer are not supported.

## Out of scope

### Out of domain

- **`eprof:profile/1..6`.** The `profile/*` family spawns a process
  and runs a fun/MFA while profiling it. This is a synchronous
  "profile this specific call" primitive, distinct from the
  start_profiling / stop_profiling session model. Not wrapped:
  the session model (start_profiling + stop_profiling) is the
  preferred tool-builder pattern and profile/* interacts with
  the same gen_server state. Tool builders that need the profile/*
  shape use the raw RPC layer.
- **`eprof:dump/0` / `eprof:dump_data/0`.** Internal data-extraction
  BIFs for the raw `#bpd{}` record. Not part of the public eprof
  API contract; format is undocumented and subject to change.
- **File-based analysis with custom paths.** The temp file path is
  fixed. Custom paths are out-of-domain for the single-session model.
- **Multi-node fan-out.** Composes `erly-cluster` for membership
  with one `EprofClient` per node. This crate stays single-node.
- **Salsa, async.** ADR 0002 / 0003. Layer 5 (I/O-allowed, sync).
- **Logging.** Foundation rule: return data, don't log.

### Deferred (with engineering reason)

- **Configurable temp file path.** Fixed path simplifies the API;
  a configurable path requires coordination between the caller
  and the remote node. Speculative ergonomics: eprof is a
  singleton gen_server, so concurrent sessions on the same peer
  are not possible; a configurable path only matters for the
  multi-host-to-same-peer scenario, which is not in the current
  domain.
- **Criterion benchmarks.** Per ADR 0015. Trigger: a caller with
  a sustained high-frequency profiling workload.
- **Tokio runtime -- handled by the sibling crate `erly-eprof-tokio` per
  ADR 0028. This crate is blocking-only.**

## Definition of done for v0.1

- Re-exports: `Term` (from `erly-etf`); `SpawnNotNegotiated`,
  `ZeroCreation` (from `erly-rpc`); `Atom`, `Mfa`, `Pid` (from
  `erly-symbols`).
  `Rpc` (from `erly-rpc`); `NodeName` (from `erly-symbols`);
  `DistBlockingError`, `DistConnection` (from `erly-erldist-blocking`,
  the default adapter and the error `Connect` carries).
  `FileError` (from `erly-file`, carried by `FileRead`).
- `EprofClient::connect`, `EprofClient::start`, `EprofClient::log`,
  `EprofClient::start_profiling`, `EprofClient::stop_profiling`,
  `EprofClient::analyze` (total mode), `EprofClient::analyze_procs`
  (procs mode -- per-process attribution via `EprofMode::Procs`),
  `EprofClient::stop`, `EprofClient::sample`, `EprofClient::peer`,
  `EprofClient::close` implemented as documented.
- `EprofScope` enum with `Empty`, `Named`, `Pids`, and `AllProcesses` variants.
- `EprofPattern` struct with `PatternPart` and `PatternArity` enums;
  `ANY`, `module`, `module_function`, and `mfa` constructors.
- `EprofClientError` defined with all listed variants including
  `AlreadyProfiling` and `SetProcessTraceFailed`.
- `From<EprofError>`, `From<FileError>`, and `From<SpawnNotNegotiated>`
  implemented.
- Layer 5 entry in `crates/xtask/src/main.rs::layer_map`.
- Workspace `Cargo.toml` member entry.
- Unit tests:
  - `tests/wire_encoding.rs`: argument encoding for all twelve
    envelope encoders (eprof:start, eprof:stop, eprof:log,
    start_profiling Empty/Named-single/Named-multiple/Pids,
    erlang:processes/0 (AllProcesses step 1),
    start_profiling_pids (AllProcesses step 2, non-empty + empty),
    stop_profiling, analyze (total), analyze (procs), file:read_file,
    file:delete, timer:sleep). Small/Integer boundary verified for
    sleep args.
  - `tests/lifecycle.rs`: mock-adapter sequencing -- fine-grained
    sequence records nine envelopes in order (start_profiling includes
    self-heal start); sample records nine; drop sends nothing;
    UnexpectedReply leaves connection usable; zero-duration sample
    short-circuits; channel close -> NodeDown; failing adapter ->
    Adapter; peer() roundtrip; stop_profiling already-stopped is Ok;
    eprof:start already-started is Ok.
  - `tests/reply_unwrapping.rs`: start/stop/log/start_profiling/
    stop_profiling happy + error paths; `AlreadyProfiling` +
    `SetProcessTraceFailed` typed errors; `eprof:log/1` file-open
    errors -> `FileRead`; analyze ok + nothing_to_analyze + unexpected + FileRead
    + Decode; analyze_procs ok (procs-mode text -> `EprofMode::Procs`,
    two process blocks) + nothing_to_analyze; stop happy + error;
    sample happy flow; zero-duration InvalidWindow; error-then-success
    connection reuse.
  - `src/error.rs` inline unit tests: per-variant display, From impls.
- Real-OTP integration tests (`tests/realotp.rs`; self-skip when
  toolchain absent): sample lifecycle; manual fine-grained sequence
  under workload (total mode); analyze_procs under workload
  (`EprofMode::Procs`, non-empty processes); named scope (code_server).
- All five preflight gates green.
- Roadmap row updated to `ready (v0.1)`.

## Trust model

The remote node is a BEAM the user has chosen to connect to,
authenticated via cookie at the dist layer. Same-access caveat
applies. `analyze/*` is read-only in terms of node state.
`start_profiling` / `stop_profiling` set call-time tracing via
`erlang:trace_pattern` and `erlang:trace` -- the same operations
available to any process on the BEAM. No `system_flag` poking
beyond what eprof itself uses.

The temp file at `/tmp/erly_eprof_blocking_<peer>.log` is written and read
on the remote node. The path is predictable; in single-tenant
deployments this is acceptable. Multi-tenant deployments are
out-of-scope per the stewardship trust model.

## Performance budget

- Workload: one profiling pass per diagnostic run or test iteration.
  Not a high-frequency polling crate.
- Budget: per-call wrapper overhead under 200 microseconds at typical
  reply sizes. eprof-blocking issues more RPCs per sample than cprof-blocking
  (nine vs four), so the budget is wider.
- Memory: O(analysis file size). The text is retrieved as a single
  binary and parsed; v0.1 does not stream.
- Benchmarks: deferred per ADR 0015. Trigger: a caller with a
  sustained high-frequency profiling workload.

## Test strategy

- **Unit tests** for argument encoding (golden ETF shapes),
  lifecycle sequencing, reply unwrapping, and per-error-variant
  coverage.
- **Mock-adapter tests** confirm call sequencing and per-call
  independence.
- **Real-fixture integration tests** against the mise-pinned OTP
  toolchain: sample, fine-grained sequence, named scope.
- **No separate oracle file.** Per ADR 0016 (adapter-crate oracle
  carve-out), the wire-format oracle lives in `erly-eprof` and
  `erly-etf`. This crate's added value is RPC encoding (covered by
  golden-ETF unit tests) and lifecycle wrapping (covered by the
  mock-adapter and real-OTP tests).

## Runtime stance

I/O-allowed (Layer 5): owns a `DistConnection` (blocking I/O).
Std-only plus `erly-symbols`, `erly-etf`, `erly-eprof`, `erly-file`,
`erly-rpc`, `erly-rpc-blocking`, `erly-erldist`,
`erly-erldist-blocking`, and `thiserror`. No tokio,
no async-std, no salsa, no logging. `Send`; not `Sync`.

## Open questions

1. ~~**Should `analyze` expose procs mode?**~~ *Resolved.* `analyze_procs()`
   ships as a sibling to `analyze()`. Total mode stays the default for
   `sample()`; procs mode is available via the fine-grained controls.
   `EprofAnalysis::mode()` distinguishes the result.
2. **Should the temp file path be configurable?** Fixed path is the
   simplest design for single-session use. A configurable path
   complicates the API; a UUID suffix would require an additional
   RPC to generate. Surfaces when concurrent sessions are needed.
3. **Should `NothingToAnalyze` be `Ok(None)` instead of `Err`?**
   v0.1 treats it as an error because "no data" often means the
   scope was wrong or the window was too short. An `Ok(None)` shape
   would let callers distinguish "error" from "valid but empty".
   Revisit if callers surface the distinction as actionable.
4. ~~**Pattern restriction (blocks the realotp tests).**~~ *Partially
   resolved.* `EprofPattern` ships with `ANY` / `module` /
   `module_function` / `mfa` constructors and routes through
   `eprof:start_profiling/2`. `EprofScope::All` was renamed to `Empty`
   (matches its literal empty-rootset semantics) and `AllProcesses`
   was added for the peer-side-expanded "every process" case. Two of
   four realotp tests passed under restricted patterns and are
   un-`#[ignore]`'d.
5. **`io:format` dual-write hang on dead-Gleader RPC -- RESOLVED.**
   The originally-suspected `-noshell` angle was wrong; the real
   mechanism is group-leader inheritance from the `rpc:call` worker
   into the eprof gen_server (and into fprof's `#profile{}` /
   `#analyse{}` GL capture). When `Rpc::call` defaults `Gleader`
   to the synthesised `self_pid`, eprof's per-row second
   `io:format/2` (`eprof.erl:791`) resolves Fd via the gen_server's
   inherited dead GL and blocks until the RPC timeout. Mitigation:
   `Rpc::set_default_gleader(Some(peer_user_pid))`, bootstrapped at
   `connect` via `erlang:whereis(user)`. The previously-`#[ignore]`d
   realotp tests now run and pass; see
   `bootstrap_default_gleader` (crate-private free function called by
   `connect`) for the canonical idiom.
   Full mechanism + reproducer notes live in
   `docs/upstream-footguns.md` under
   "eprof:analyze/2 and fprof:profile/1 hang when the rpc:call
   Gleader slot points at a dead process."

## Notes on design choices

- **File-handling asymmetry with fprof-blocking.** eprof retrieves its log
  file inline because eprof's output is bounded text and
  `file:read_file/1` over RPC is reasonable for the sizes involved.
  fprof-blocking leaves its trace file on the remote because fprof traces
  are unbounded binary streams; transferring them inline would couple
  the live wrapper to OS/network assumptions incompatible with the
  single-responsibility principle. The governing rule: when a standard
  OTP BIF closes the loop over RPC with a bounded payload, do it inline;
  otherwise leave retrieval as an operator-tier concern. See
  `docs/crates/erly-fprof-blocking.md` for the fprof-blocking side of this
  contrast.
- **`sample(scope, duration)` calls `timer:sleep/1` remotely.**
  eprof has no built-in windowed start (unlike `msacc:start/1`).
  The cleanest way to hold the remote for a measurement window
  without requiring the caller to orchestrate a second connection
  is a single `timer:sleep/1` RPC between start_profiling and
  stop_profiling. This is the same pattern as cprof-blocking.
- **`analyze()` uses total mode; `analyze_procs()` uses procs mode.**
  Total mode produces a single aggregate block -- the most useful
  default for tool builders that want a single summary per node.
  Procs mode exposes per-process attribution for tool builders that
  need to attribute cost to individual processes. Both are available
  as separate methods; `sample()` uses total mode.
- **File retrieve via `file:read_file/1`.** eprof's analyze writes
  to file (stdout and log file); there is no term-returning analyze
  variant. `file:read_file/1` on the remote is the standard OTP
  idiom for retrieving a remote file's content over distribution.
- **`EprofScope` over raw arities.** `Named(Vec<Atom>)` covers the
  most common non-trivial rootset. `Pids(Vec<Pid>)` supports callers
  that already hold remote pid handles (e.g. from a prior
  `erlang:processes/0` call). `Named` uses registered process names
  which are stable handles; `AllProcesses` expands the live process
  list server-side via `erlang:processes/0` before profiling begins.
- **`start` and `stop` return unit.** eprof does not return function
  counts; the profiling API is process-scoped. There is nothing
  analogous to cprof's breakpoint count to surface.
- **Fixed temp file path.** eprof is a singleton gen_server; two
  concurrent profiling sessions on the same node are not possible.
  The fixed path simplifies construction and eliminates the need for
  an additional RPC to generate a unique path.
- **Layer 5 lifecycle carve-out (ADR 0017).** The codec lives in
  `erly-eprof` (layer 3). The live wrapper is single-crate because
  the value-add is lifecycle orchestration, not a new protocol
  surface. Same reasoning as `erly-cprof-blocking`.

## Cross-references

Foundation primitives this live crate composes with:

- **Adapter trait.** Canonical at `erly-erldist` (sans-io tier, next to
  `DistMessage` / `DistEvent`); concrete impls in
  `erly-erldist-blocking::DistConnection` (plaintext) and
  `erly-erldist-tls-blocking::TlsDistConnection` (TLS). The `A: Adapter`
  generic on `EprofClient` accepts either transport without code change
  at the call site.
- **Cleanup on disconnect (high relevance).** `eprof:start_profiling/*`
  installs `call` / `return_to` trace flags on target processes; those
  flags persist on the remote node until an operator runs
  `eprof:stop_profiling()`. Pair the start with `erly-anchor` so a
  remote anchor process trapping EXIT runs `eprof:stop_profiling()`
  when the dist channel drops. `sample()` already wraps `stop` in its
  drop path for graceful exits; anchor closes the kill-9 gap.
- **Multi-peer.** Drive multiple `EprofClient` instances from a
  `erly-dist-pool-blocking::Pool` for cluster-wide call-time profiling.
- **Discovery + fan-out.** `erly-cluster-strategy` for peer discovery;
  `erly-cluster-fanout` for "sample every cluster member's call-time
  data during this window."
- **Connection health.** `DistConnection::health_check` / `stats` /
  `lifecycle_events()` for observability around long-running profiling
  passes.
- **Backpressure.** `DistConnection::send_blocking` for OTP-faithful
  sender suspension when the dist port is busy.
