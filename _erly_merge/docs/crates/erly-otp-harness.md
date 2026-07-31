# erly-otp-harness

Status: ready
Layer: not in the layer map (test-only, like `xtask` and the
planned `erly-fixtures`; excluded via the `cmd_check_layers`
exclusion set)
Publish: yes (consumable test-support library -- publishable, inherits
the workspace default). Layer exclusion is orthogonal to
publishability: this crate is layer-excluded *and* published, the same
way `proptest` is a dev-dep that never appears in the runtime layer
map. Downstream projects (e.g. dreamvm) dev-depend on it.

## What this crate is

A test-only support library for erly's real-OTP integration
and unit tests. It owns the two flavours of boilerplate that
every caller's tests were duplicating:

1. **Live-OTP fixture (default surface).** Locate a pair of free
   TCP ports, spawn an ephemeral `epmd`, spawn an `erl` node
   pinned to that EPMD instance, **poll EPMD until the node has
   registered** (replacing the fixed `thread::sleep(800ms)`
   that five crates copied), and expose typed guards that tear
   the processes down on `Drop`. Plus the
   [`expected_otp_release`] accessor and OTP command helpers so
   realotp assertions and subprocesses can follow either the
   canonical `otp-matrix.toml` pin or an explicit matrix row.

2. **Mock-adapter scaffolding (`mock` feature).** The
   `RecordingAdapter` / `extract_alias` /
   `build_live_with_replies` pattern that the live-node
   live-wrapper crates each duplicated across two-to-three
   unit-test files (~270 LOC per crate). Lifted as
   [`mock::MockAdapter`] (implementing
   `erly_erldist::Adapter`, post-consolidation) plus
   [`mock::extract_alias`], [`mock::mock_rpc`],
   [`mock::mock_peer_info`], and [`mock::mock_local_caller`].
   Opt-in via the `mock` cargo feature, which gates the
   `mock` module's compilation. `erly-etf` and `erly-rpc`
   are unconditional dependencies of this crate (the realotp
   fixtures use them too), so the feature no longer gates
   them out of a caller's dep graph.

Callers are the `tests/` directories of the live-node
adapter and live-wrapper crates that drive `erly-erldist-
blocking` against a real BEAM node:

- `erly-cluster` (live fixture only)
- `erly-process-info`
- `erly-system-info`
- `erly-app-runtime`
- `erly-trace-blocking`
- `erly-instrument-blocking`
- `erly-msacc-blocking`

The crate is consumed exclusively as a `[dev-dependencies]`
entry. It ships no public types intended for production use,
no oracle, and no ADR 0008 differential surface -- the
real-OTP differential surface lives in each caller's own
`tests/realotp.rs`. This crate factors out the *plumbing*,
not the *assertions*.

References:

- `erly-epmd-blocking::port_please` -- the readiness probe.
- The pre-consolidation realotp helpers (see git history of
  `crates/erly-process-info/tests/realotp.rs` and siblings)
  for the duplicated shape this crate replaces.

## Scope

### Re-exports

```text
pub use erly_rpc::{LocalCaller, Rpc};
pub use erly_erldist::{DFlags, HandshakeIdentity};
pub use erly_erldist_blocking::ConnectOptions;
pub use erly_etf::Term;
pub use erly_symbols::{Atom, NodeName};
// feature = "mock"
pub use erly_erldist::{DistEvent, DistMessage, NodeDownReason, PeerInfo};
pub use erly_symbols::{Pid, Ref};
```

The fixture surface hands these back -- `local_identity` a
`HandshakeIdentity`, `connect_options` a `ConnectOptions`,
`peer_node_name` a `NodeName`, the registered-name and mock helpers
`Atom`s and `Term`s -- so a test crate driving a fixture needs no direct
dependency on the crates that define them. Same reasoning as the
`mock`-gated group below it, which was already re-exported for
`MockAdapter`'s constructors.

### Crate-wide shape

```text
/// Returns a free localhost TCP port. Caller binds it to the
/// EPMD daemon or the erl distribution port range.
pub fn free_port() -> Result<u16, FreePortError>;

/// Error returned by [`free_port`] when all bind attempts fail.
/// Fields are private; callers `Display` the error.
pub struct FreePortError { /* private fields */ }

/// Construct a command for an OTP tool. Uses PATH by default, or
/// `mise exec erlang@<ERLY_OTP_VERSION> -- <program>` when the
/// release matrix selects a row.
pub fn otp_command(program: &str) -> Command;

/// Construct a command for an OTP tool with an explicit version
/// override. `None` preserves PATH lookup.
pub fn otp_command_for(otp_version: Option<&str>, program: &str) -> Command;

/// Return the selected OTP version from `ERLY_OTP_VERSION`, if set.
pub fn selected_otp_version() -> Option<String>;

/// Construct a command for an Elixir tool. Uses PATH by default, or
/// `mise exec erlang@<ERLY_OTP_VERSION> elixir@<ERLY_ELIXIR_VERSION>
/// -- <program>` when the release matrix selects an Elixir row.
pub fn elixir_command(program: &str) -> Command;

/// Construct a command for an Elixir tool with explicit Erlang and
/// Elixir version overrides. `None` preserves PATH lookup.
pub fn elixir_command_for(
    otp_version: Option<&str>,
    elixir_version: Option<&str>,
    program: &str,
) -> Command;

/// Return the selected Elixir version from `ERLY_ELIXIR_VERSION`, if set.
pub fn selected_elixir_version() -> Option<String>;

/// Probes whether `epmd` is available. Returns `false` and
/// prints a `mise install` hint when it is not.
pub fn epmd_available() -> bool;

/// Probes whether `erl` is available. Returns `false` and
/// prints a `mise install` hint when it is not.
pub fn erl_available() -> bool;

/// Probes whether `elixirc` is available. Returns `false` and
/// prints a `mise install` hint when it is not.
pub fn elixirc_available() -> bool;

/// Returns the ebin directory path for the active Elixir installation,
/// or `None` when Elixir is not available. Used by tests that need to
/// place the Elixir ebin directory on the peer's code path via `extra_pa`.
pub fn elixir_ebin_path() -> Option<String>;

/// Ephemeral `epmd -daemon -port <port>` child. Spawned with
/// `start(port)`; killed via `epmd -kill` plus `Child::kill`
/// on `Drop`.
pub struct EpmdGuard { /* private */ }

impl EpmdGuard {
    pub fn start(port: u16) -> Option<Self>;
    /// Like `start` but with an explicit OTP version override.
    /// `None` preserves PATH lookup.
    pub fn start_with_version(port: u16, otp_version: Option<&str>) -> Option<Self>;
    pub fn port(&self) -> u16;
}

/// Ephemeral `erl -name <full-name> -setcookie <cookie>` child.
/// Killed via `Child::kill` on `Drop`. Spawning is owned by
/// `OtpFixture::start`; this guard is the cleanup primitive.
pub struct OtpNodeGuard { /* private */ }

/// Specification for the BEAM node `OtpFixture::start` boots.
#[derive(Debug, Clone)]
pub struct OtpNodeSpec {
    /// Short name (without `@host`); the node registers as
    /// `<short_name>@127.0.0.1`.
    pub short_name: String,
    /// Cookie used by both peers. Default: `erly_testcookie`.
    pub cookie: String,
    /// Erlang expression passed via `-eval`. Default:
    /// `"timer:sleep(infinity)."`. Override when a test needs
    /// the spawned node to drive workload (e.g. trace-blocking's
    /// `lists:seq/2` loop).
    pub eval: String,
    /// Maximum wall-clock budget for the post-spawn EPMD
    /// readiness probe. Default: 5 seconds. Polling cadence
    /// (50ms) is fixed; the budget is the user-visible knob.
    pub readiness_timeout: Duration,
    /// `-kernel net_ticktime <secs>` override. `None` leaves
    /// OTP's default (60s). Set to 300 when running alongside
    /// the full workspace to avoid the peer being declared down
    /// due to scheduler starvation rather than real failure.
    pub net_ticktime: Option<u32>,
    /// Extra `-pa <path>` entries appended to the `erl` command line.
    /// Used when a test needs third-party ebin directories on the
    /// peer's code path at boot (e.g. the Elixir ebin directory).
    pub extra_pa: Vec<String>,
    /// Erlang/OTP version used for `epmd`, `erl`, and `erlc`
    /// subprocesses. `Some(v)` invokes the matching toolchain via
    /// `mise exec erlang@<v>`; `None` falls back to PATH. `new()`
    /// seeds this from `ERLY_OTP_VERSION` when the env var is set.
    pub otp_version: Option<String>,
    /// When `true`, `OtpFixture::start` writes the OTP-major-matched
    /// `erly_companion.beam` (from `erly-companion-beams`) into a
    /// per-fixture tempdir and adds it as `-pa <path>` at boot.
    /// Default: `false`. Set via `with_companion_library()`.
    pub with_companion_library: bool,
    /// When `true`, run a `code:coverage_support/0` probe before
    /// starting the fixture. If `code:coverage_support()` returns
    /// `false` (or the function is absent on pre-OTP-27 builds),
    /// `OtpFixture::start` returns `None` (self-skip). Default:
    /// `false`. Set via `with_coverage_support()`.
    pub with_coverage_support: bool,
    /// When `Some`, boots the peer with `inet_tls_dist` enabled.
    /// `OtpFixture::start` renders `ssl_dist.conf` from the config
    /// and threads `-proto_dist inet_tls -ssl_dist_optfile <path>`
    /// into the `erl` boot args. Set via `with_tls`, which also
    /// auto-chains `skip_application_readiness`.
    pub tls: Option<otp_tls::OtpTlsConfig>,
    /// When `true`, the `wait_for_applications` RPC probe inside
    /// `OtpFixture::start` is skipped. EPMD registration is still
    /// confirmed. Use when the peer cannot accept plaintext dist
    /// connections (e.g. `-proto_dist inet_tls`). Auto-set by
    /// `with_tls`. Default: `false`.
    pub skip_application_readiness: bool,
}

impl OtpNodeSpec {
    pub fn new(short_name: impl Into<String>) -> Self;
    pub fn cookie(self, c: impl Into<String>) -> Self;
    pub fn eval(self, e: impl Into<String>) -> Self;
    pub fn readiness_timeout(self, d: Duration) -> Self;
    /// Override the peer's `-kernel net_ticktime`. Currently no
    /// caller adopts this by default; it is the opt-in escape
    /// hatch for stress-sensitive test suites.
    pub fn net_ticktime(self, secs: u32) -> Self;
    pub fn extra_pa(self, path: impl Into<String>) -> Self;
    pub fn otp_version(self, version: impl Into<String>) -> Self;
    /// Set `with_companion_library = true`. `OtpFixture::start` will write
    /// the OTP-major-matched `erly_companion.beam` into a per-fixture
    /// tempdir and add it as `-pa <path>` before the peer's `-eval` runs.
    /// Returns `None` when the OTP major is outside the bundled range.
    pub fn with_companion_library(self) -> Self;
    /// Set `with_coverage_support = true`. `OtpFixture::start` will run a
    /// `code:coverage_support/0` probe; returns `None` (skip) when the
    /// function is absent (pre-OTP-27) or returns `false`.
    pub fn with_coverage_support(self) -> Self;
    /// Boot with `inet_tls_dist` enabled. Renders `ssl_dist.conf`,
    /// wires `-proto_dist inet_tls -ssl_dist_optfile <path>`, and
    /// auto-chains `skip_application_readiness` (TLS-only nodes reject
    /// the plaintext dist probe). `fail_if_no_peer_cert` is gated to
    /// the server section only; the client section omits it so
    /// `ssl:connect` does not reject it as a server-only option.
    pub fn with_tls(self, cfg: otp_tls::OtpTlsConfig) -> Self;
    /// Skip the `wait_for_applications` RPC probe. EPMD registration
    /// is still confirmed. Auto-set by `with_tls`.
    pub fn skip_application_readiness(self) -> Self;
}

/// A booted-and-ready epmd + erl pair.
///
/// Within a single test binary, every `OtpFixture::start` call shares
/// one `epmd` daemon via a per-binary
/// `SHARED_EPMD: OnceLock<SharedEpmd>` (initialised under
/// `FIXTURE_START_LOCK`; subsequent calls reuse it). `SharedEpmd` has two
/// regimes:
///
/// - `External(port)`: under `xtask preflight`, the internal
///   `erly-test-epmd` coordinator has already spawned ONE daemon and
///   written its port to a port file. The first `start` reads that file
///   (via `erly_test_epmd::read_port_file`) and, if a live EPMD answers
///   the `port_please` probe, borrows the port WITHOUT owning the daemon
///   -- `xtask preflight` kills it on exit. This collapses the per-run
///   EPMD-spawn count to O(1).
/// - `Owned(EpmdGuard)`: plain `cargo test`, or any coordinator failure
///   (port file absent, malformed, stale, or unreachable). The harness
///   spawns its own daemon exactly as before -- the bulletproof fallback.
///   The `EpmdGuard`'s `Drop` is dead code for a `static` (Rust does not
///   run `Drop` on statics at exit) and `epmd -daemon` reparents to init,
///   so an owned daemon leaks for the process lifetime. That leak is now
///   BOUNDED: preflight (the high-volume path) takes the `External`
///   branch, and plain `cargo test` leaks at most one daemon per binary.
///
/// Individual fixtures do NOT own an `EpmdGuard`. The cluster path
/// (`OtpFixture::start_cluster`) is excluded: `OtpClusterFixture` owns
/// its own per-cluster `EpmdGuard` -- a genuinely short-lived,
/// stack-scoped guard whose `Drop` DOES fire -- for cluster-scoped
/// isolation.
pub struct OtpFixture { /* private; holds OtpNodeGuard, no EpmdGuard */ }

impl OtpFixture {
    /// Boot erl per `spec`, registering it at the per-binary shared
    /// `epmd` daemon. Returns `None` when the toolchain is not
    /// available (CI without OTP installed) or the readiness probe
    /// times out. Both shapes are pre-existing realotp behaviour: skip
    /// the test instead of failing.
    pub fn start(spec: &OtpNodeSpec) -> Option<Self>;

    pub fn epmd_port(&self) -> u16;
    /// Full node name, e.g. `processinfotest@127.0.0.1`.
    pub fn node_name(&self) -> &str;
    pub fn cookie(&self) -> &str;
    pub fn otp_version(&self) -> Option<&str>;

    /// Whether the peer booted with `-proto_dist inet_tls`.
    /// `true` for a fixture started from a `with_tls` spec, and
    /// reports that boot flag and nothing else.
    ///
    /// `wait_for_applications` and `wait_for_registered_name` --
    /// both of which poll over a plaintext connection -- gate on
    /// the broader "cannot take a plaintext dist connection"
    /// predicate, which `skip_application_readiness` also sets
    /// (`with_tls` auto-chains it, but a caller may set it
    /// alone). Tests that need to poll a TLS peer drive
    /// `erly-erldist-tls-blocking` themselves; the harness
    /// library links only the plaintext client (the TLS client
    /// is a dev-dependency).
    pub fn is_tls(&self) -> bool;

    /// Default `ConnectOptions` pointing at this fixture's
    /// EPMD / dist pair, with 5-second connect / read /
    /// write timeouts.
    pub fn connect_options(&self) -> erly_erldist_blocking::ConnectOptions;

    /// `HandshakeIdentity` for a local-side initiator with
    /// the given short name and creation = 1.
    pub fn local_identity(
        &self,
        local_short_name: &str,
    ) -> erly_erldist::HandshakeIdentity;

    /// Parsed `NodeName` for the spawned peer.
    pub fn peer_node_name(&self) -> erly_symbols::NodeName;

    /// Wait until `name` is registered on the peer node, or
    /// `budget` elapses. Polls `erlang:whereis(Name)` via a
    /// fresh dist connection on each attempt. Returns `true`
    /// once `whereis` returns a Pid; `false` on budget
    /// exhaustion, and immediately (with a diagnostic on
    /// stderr) when the peer cannot take a plaintext dist
    /// connection.
    ///
    /// Companion to `wait_for_applications`: that one waits for
    /// OTP applications; this waits for arbitrary registered
    /// process names. The synchronization point tests need when
    /// their peer-node setup uses `-eval` (e.g.
    /// `dbg:tracer(), register(tracer_ready, self()),
    /// timer:sleep(infinity)`). OTP runs `-eval` AFTER
    /// `net_kernel` accepts dist connections, so a
    /// `connect_live_with_retry` `probe()` sentinel does not
    /// confirm that `-eval` has executed -- this helper closes
    /// that gap. Use a test-controlled sentinel atom (e.g.
    /// `tracer_ready`) rather than polling for an
    /// internal-state atom so the test does not compete with
    /// the peer's own teardown of that atom.
    pub fn wait_for_registered_name(&self, name: &str, budget: Duration) -> bool;

    /// Wait until all `required` OTP application names are running on
    /// the peer (via `application:which_applications/0`), or `budget`
    /// elapses. Returns `true` once all are present; `false` on timeout,
    /// and immediately (with a diagnostic on stderr) when the peer
    /// cannot take a plaintext dist connection.
    pub fn wait_for_applications(&self, required: &[&str], budget: Duration) -> bool;

    /// Compile Erlang `source` via the fixture-selected `erlc`
    /// and load the resulting `.beam` onto the running peer via
    /// `code:load_binary/3`. Returns the loaded module's atom.
    /// Source must begin with `-module(Name).` (bare-atom form
    /// only; the helper parses the name to determine the .beam
    /// filename and return value). Failure modes (no module
    /// attribute, erlc spawn / compile failures, RPC failures,
    /// peer-side load errors) surface as typed `CompileAndLoadError`
    /// variants -- the unexpected-shape variant carries the raw
    /// reply Term for diagnostic.
    ///
    /// Mirrors the offline compilation pattern in
    /// `erly-companion-beams` but runs dynamically at test time.
    /// Intended for tests that need a realistic OTP callback
    /// module (a supervisor behaviour, a gen_server, custom
    /// code-server entries) that stdlib-only `-eval` cannot
    /// express.
    ///
    /// The RPC connect + send + poll cycle retries internally
    /// (overall deadline 20s) using fresh local short names per
    /// attempt -- chained `compile_and_load` calls against the
    /// same fixture do not hit the fresh-connection NodeDown
    /// race documented across the realotp suites.
    pub fn compile_and_load(&self, source: &str) -> Result<Atom, CompileAndLoadError>;

    /// Open a connection, run a sentinel RPC, and retry through transient
    /// NodeDown / RpcTimeout / connect errors until the sentinel returns
    /// [`SentinelStep::Ready`] or `budget` elapses. Returns `None` only
    /// on budget exhaustion. Retires the fresh-connection NodeDown race:
    /// the returned live has already proven itself with one round-trip.
    pub fn connect_live_with_retry<L, C, S>(
        &self,
        client_name: &str,
        budget: Duration,
        connect: C,
        sentinel: S,
    ) -> Option<L>
    where
        C: FnMut(&HandshakeIdentity, &NodeName, &str, &ConnectOptions) -> Option<L>,
        S: FnMut(&mut L) -> SentinelStep;
}

/// Failure modes for [`OtpFixture::compile_and_load`].
pub enum CompileAndLoadError {
    NoModuleAttribute,
    InvalidModuleName(Vec<u8>),
    TempDir(std::io::Error),
    WriteSource(std::io::Error),
    ErlcSpawn(std::io::Error),
    ErlcExit { exit: Option<i32>, stderr: String },
    ErlcNoOutput { expected: PathBuf },
    ReadBeam(std::io::Error),
    Connect,
    Rpc,
    LoadBinaryError(Term),
    UnexpectedReply(Term),
}

/// Classification returned by the `sentinel` closure passed to
/// `OtpFixture::connect_live_with_retry`.
pub enum SentinelStep {
    /// Sentinel RPC succeeded; return the live to the caller.
    Ready,
    /// Known transient (peer still booting, fresh-connection NodeDown,
    /// RpcTimeout). The helper drops the live and reconnects.
    Transient,
    /// Non-recoverable error. The helper panics with the message.
    Fatal(String),
}

/// The OTP major-release prefix the selected or canonical
/// toolchain reports via `erlang:system_info(otp_release)`.
pub fn expected_otp_release() -> String;

pub fn expected_otp_major() -> u32;

/// One step of a [`poll_until`] iteration.
pub enum PollStep<T> {
    Found(T),
    NotYet,
    Fatal(String),
}

/// Poll `probe` at 50ms cadence until it returns
/// `PollStep::Found`, the budget elapses, or it returns
/// `PollStep::Fatal`. Designed for realotp tests that need
/// to wait out a boot race between EPMD port registration
/// and the peer's `-eval` boot expression finishing its
/// setup work. Returns `Ok(t)` on `Found(t)`; `Err(msg)` on
/// `Fatal(msg)` or budget exhaustion.
pub fn poll_until<T>(
    probe: impl FnMut() -> PollStep<T>,
    budget: Duration,
) -> Result<T, String>;

/// Retry `op` up to `attempts` times, sleeping `delay` between each,
/// as long as `classifier(&err)` returns `true` (i.e. the error is
/// retryable). Returns the last `Result` produced -- either the first
/// `Ok`, the first `Err` for which `classifier` returned `false`, or
/// the last `Err` after all attempts are exhausted.
pub fn try_with_retry<T, E, F, C>(
    attempts: u32,
    delay: Duration,
    classifier: C,
    op: F,
) -> Result<T, E>
where
    F: FnMut() -> Result<T, E>,
    C: Fn(&E) -> bool;

/// Retry `op` until `predicate(&result)` is true OR `deadline`
/// is reached. Returns the last result produced by `op` --
/// the caller asserts on its shape.
///
/// Unlike `poll_until` (which returns `Result<T, String>` and
/// loses partial state on timeout), this primitive returns the
/// value type directly so the caller can inspect partial-
/// success state (e.g. how many of N peers responded before
/// the deadline). `sleep_between` is applied before every
/// attempt after the first. At least one attempt always runs.
///
/// Use when:
/// - The operation produces a structured result (e.g.
///   `FleetResult`) whose partial state the test needs on
///   timeout.
/// - The success condition is "good enough" rather than "no
///   error" -- e.g. "at least N peers responded."
///
/// For binary success/failure with a clear `Result` shape,
/// prefer `try_with_retry`.
pub fn retry_until_threshold<R, F, P>(
    deadline: Instant,
    sleep_between: Duration,
    op: F,
    predicate: P,
) -> R
where
    F: FnMut() -> R,
    P: Fn(&R) -> bool;
```

### Cluster API surface

```text
/// Hard upper bound on cluster size.
pub const MAX_CLUSTER_SIZE: usize = 10;

/// Boot specification for a multi-node cluster.
#[derive(Debug, Clone)]
pub struct OtpClusterSpec {
    /// Per-node specs. Length defines the cluster size.
    pub node_specs: Vec<OtpNodeSpec>,
    /// Cluster-wide cookie (uniform clusters). For heterogeneous
    /// clusters via `from_specs`, this defaults to `node_specs[0].cookie`.
    pub cookie: String,
    /// Readiness timeout for cluster-level orchestration steps.
    pub readiness_timeout: Duration,
}

impl OtpClusterSpec {
    /// Uniform N-node cluster with default cookie and name prefix
    /// `cluster_n`. Panics when `n` is 0 or > `MAX_CLUSTER_SIZE`.
    pub fn new(n: usize) -> Self;
    /// Heterogeneous cluster from explicit per-node specs.
    /// Panics on an empty vec or when `specs.len() > MAX_CLUSTER_SIZE`.
    pub fn from_specs(specs: Vec<OtpNodeSpec>) -> Self;
    pub fn size(&self) -> usize;
    /// Override the cookie on all nodes (uniform variant).
    pub fn cookie(self, c: impl Into<String>) -> Self;
    /// Override the cluster readiness timeout and propagate to all nodes.
    pub fn readiness_timeout(self, d: Duration) -> Self;
    /// Set `-kernel net_ticktime <secs>` on every node.
    pub fn net_ticktime(self, secs: u32) -> Self;
    /// Override the OTP version used for all nodes.
    pub fn otp_version(self, version: impl Into<String>) -> Self;
    /// Override the short-name prefix on a uniform cluster (`{prefix}{i}`).
    pub fn short_name_prefix(self, prefix: impl Into<String>) -> Self;
}

/// A fully-booted, pre-connected cluster. All N nodes have been
/// connected via `net_kernel:connect_node/1` RPCs from node 0.
pub struct OtpClusterFixture { /* private */ }

impl OtpClusterFixture {
    /// Ordered slice of booted nodes. Index 0 is the connect driver.
    pub fn nodes(&self) -> &[OtpFixture];
    pub fn size(&self) -> usize;
    /// Port of the shared EPMD instance all nodes registered with.
    pub fn epmd_port(&self) -> u16;
}

impl OtpFixture {
    /// Boot and mesh-connect N nodes per `spec`. Returns `None` when the
    /// toolchain is unavailable or any boot step fails. Delegates to
    /// `OtpClusterFixture`.
    ///
    /// Every node boots from its own `OtpNodeSpec` verbatim -- per-node
    /// `otp_version`, `cookie`, `eval`, `net_ticktime`, `extra_pa`,
    /// `with_companion_library`, `with_coverage_support`, `tls`, and
    /// `skip_application_readiness` all flow through, on the same code
    /// path `start` uses for the single-node case.
    pub fn start_cluster(spec: &OtpClusterSpec) -> Option<OtpClusterFixture>;
}
```

### `mock` module (feature-gated)

Enabled via `features = ["mock"]` on the caller's dev-dep
line. Gates compilation of the `mock` module. `erly-etf` and
`erly-rpc` are unconditional dependencies of this crate, so
the feature no longer toggles them in or out of the dep graph.

```text
pub struct MockAdapter { /* private; internal Mode enum */ }

impl MockAdapter {
    /// Override the handshake capabilities returned by
    /// `Adapter::negotiated_flags`. Defaults to `DFlags::default()`.
    pub fn with_negotiated_flags(self, flags: DFlags) -> Self;

    /// Reply-driven mode: each `poll` pops one reply from the
    /// queue and delivers it as an `AliasSend` carrying the
    /// captured outgoing alias.
    pub fn new(replies: Vec<Term>) -> (Self, Arc<Mutex<Vec<DistMessage>>>);

    /// Send-fail mode: every `send` returns
    /// `Err(MockError("send failure"))`. Use for tests of
    /// `XClientError::Adapter(_)` routing.
    pub fn failing() -> (Self, Arc<Mutex<Vec<DistMessage>>>);

    /// Close-after-send mode: records one outgoing send, then
    /// on the next `poll` emits `DistEvent::Closed` exactly
    /// once. The companion `Rpc::on_event` handles `Closed` by
    /// calling `on_disconnect` internally; subsequent
    /// `Rpc::poll(pending_id)` returns `Status::Unknown` and
    /// `drive_pending` surfaces `NodeDown`. Use for tests of
    /// the `Status::Unknown -> NodeDown` routing path.
    pub fn dropping_after_send() -> (Self, Arc<Mutex<Vec<DistMessage>>>);

    /// Unconditional-close mode: emits `DistEvent::Closed` on
    /// the first `poll` regardless of whether a prior `send`
    /// has occurred. Carries `NodeDownReason::ConnectionClosed`.
    /// Use for pool-style callers that drive `poll` in their
    /// lifecycle loop without sending first.
    pub fn closing() -> (Self, Arc<Mutex<Vec<DistMessage>>>);

    /// Like `closing()` but the emitted `DistEvent::Closed`
    /// carries the supplied `reason`. Lets pool-style callers
    /// assert that specific OTP nodedown reasons (e.g.
    /// `NetTickTimeout`) map onto the right caller-facing
    /// down-reason.
    pub fn closing_with_reason(reason: NodeDownReason) -> (Self, Arc<Mutex<Vec<DistMessage>>>);

    /// Tick mode: every `poll` emits a single `DistEvent::Tick`.
    /// Models a healthy idle peer sending periodic dist ticks
    /// without application traffic. Use to assert that inbound
    /// ticks count as liveness.
    pub fn ticking() -> (Self, Arc<Mutex<Vec<DistMessage>>>);

    /// Reply-then-drop mode: replies normally for the first
    /// `replies.len()` sends, then on the (N+1)th send records
    /// the envelope but does NOT capture an alias; the subsequent
    /// `poll` emits `DistEvent::Closed` exactly once. Use for
    /// testing the orphan-aware error path of multi-RPC install
    /// flows.
    pub fn replies_then_drop(replies: Vec<Term>) -> (Self, Arc<Mutex<Vec<DistMessage>>>);

    /// One-shot inbound `'$gen_call'` delivery. The first `poll`
    /// emits a `DistEvent::Message(RegSend)` carrying a
    /// `{'$gen_call', {From, [alias | Tag]}, payload}` envelope
    /// addressed to `target`. Subsequent polls return `[]`. Returns
    /// a 4-tuple: `(adapter, sent, fabricated_from, fabricated_tag)`.
    /// `send` silently records into `sent` -- use to capture the
    /// caller's reply (via `Node::reply_gen_call`).
    pub fn with_inbound_call(
        target: Atom,
        payload: Term,
    ) -> (Self, Arc<Mutex<Vec<DistMessage>>>, Pid, Term);

    /// One-shot exit-signal delivery. The first `poll` emits a
    /// `DistEvent::Message(Exit { from, to, reason })`. Subsequent
    /// polls return `[]`. Use for `trap_exit` routing tests without
    /// a real OTP peer.
    pub fn with_exit(
        from: Pid,
        to: Pid,
        reason: Term,
    ) -> (Self, Arc<Mutex<Vec<DistMessage>>>);

    /// One-shot multi-pid fanout delivery. The first `poll` emits
    /// all `(to, message)` pairs as `DistEvent::Message(Send { .. })`
    /// events; subsequent polls return `[]`. Use for mailbox-routing
    /// tests that need an inbound batch.
    pub fn with_fanout(pairs: Vec<(Pid, Term)>) -> (Self, Arc<Mutex<Vec<DistMessage>>>);

    /// Slow-drain model. Each `send` increments an internal
    /// `pending_polls` counter by `per_send_polls`; each `poll`
    /// decrements it by 1 (saturating). `poll` never emits events.
    /// Models latency without blocking `send` itself.
    pub fn with_slow_drain(per_send_polls: u32) -> (Self, Arc<Mutex<Vec<DistMessage>>>);
}

impl erly_erldist::Adapter for MockAdapter { /* dispatch on internal Mode */ }

pub struct MockError(pub &'static str);

pub fn extract_alias(msg: &DistMessage) -> Option<(Ref, Pid)>;
pub fn mock_local_caller() -> erly_rpc::LocalCaller;
pub fn mock_rpc() -> erly_rpc::Rpc;
pub fn mock_peer_info() -> erly_erldist::PeerInfo;
pub fn atom(s: &str) -> erly_symbols::Atom;
pub fn atom_term(s: &str) -> erly_etf::Term;
pub fn ok_reply(val: Term) -> Term;
pub fn proper_list(elems: Vec<Term>) -> Term;
pub fn charlist(s: &str) -> Term;
pub fn binary_str(s: &str) -> Term;
```

The constructors back an internal `Mode` enum
(`Replies`, `Failing`, `DroppingAfterSend`, `RepliesThenDrop`,
`Closing`, `Ticking`, `WithExit`, `Fanout`, `SlowDrain`,
`InboundCall`); `closing` and `closing_with_reason` share the
`Closing` variant. Adding a new mode adds an enum arm, not a struct
field with conditional invariants.

Per-caller test wiring shrinks to a thin `build_live`
helper around the harness primitives:

```text
use erly_otp_harness::mock::{MockAdapter, mock_peer_info, mock_rpc};

fn build_live(replies: Vec<Term>) -> (MyLive<MockAdapter>, _) {
    let (adapter, sent) = MockAdapter::new(replies);
    let live = MyLive::with_adapter(adapter, mock_rpc(), mock_peer_info());
    (live, sent)
}
```

The harness deliberately does not construct the `Live` type
itself: that constructor is caller-specific (one per crate)
and the rest of the scaffolding is what every crate was
duplicating.

### `mock_async` module (feature-gated)

Enabled via `features = ["mock-tokio"]` on the caller's dev-dep
line. Async counterpart of the `mock` module; shapes mirror the
sync `MockAdapter` but use `Arc<Mutex<...>>` and `AsyncAdapter`.

```text
pub struct MockAsyncAdapter { /* private; internal Mode enum */ }

impl MockAsyncAdapter {
    pub fn new(replies: Vec<Term>) -> (Self, Arc<Mutex<Vec<DistMessage>>>);
    pub fn failing() -> (Self, Arc<Mutex<Vec<DistMessage>>>);
    pub fn dropping_after_send() -> (Self, Arc<Mutex<Vec<DistMessage>>>);
    pub fn closing() -> (Self, Arc<Mutex<Vec<DistMessage>>>);
    pub fn closing_with_reason(reason: NodeDownReason) -> (Self, Arc<Mutex<Vec<DistMessage>>>);
    pub fn replies_then_drop(replies: Vec<Term>) -> (Self, Arc<Mutex<Vec<DistMessage>>>);
    pub fn panic_after_n_replies(
        n: usize,
        replies: Vec<Term>,
    ) -> (Self, Arc<Mutex<Vec<DistMessage>>>);
    pub fn inject_then_reply(
        injected: Vec<DistEvent>,
        replies: Vec<Term>,
    ) -> (Self, Arc<Mutex<Vec<DistMessage>>>);
    /// Override the negotiated `DFlags` returned by `flags()`.
    pub fn with_negotiated_flags(self, flags: DFlags) -> Self;
}

impl erly_erldist::AsyncAdapter for MockAsyncAdapter { /* dispatch on internal Mode */ }

pub struct MockAsyncError(pub &'static str);

pub fn mock_local_caller() -> erly_rpc::LocalCaller;
pub fn mock_rpc() -> erly_rpc::Rpc;
pub fn mock_peer_info() -> erly_erldist::PeerInfo;
```

### Behavioural guarantees

1. **Readiness probe replaces fixed-sleep.** `OtpFixture::start`
   loops `erly_epmd_blocking::port_please(short_name,
   "127.0.0.1", &opts)` with a 50ms backoff until either
   `Found` is observed or the configured `readiness_timeout`
   elapses. The pre-consolidation behaviour was a fixed
   `thread::sleep(Duration::from_millis(800))` that:
   - Wasted time on a fast machine (typical EPMD-registration
     latency is well under 100ms).
   - Was racy on a slow machine (cluster's variant used
     500ms; CI nodes occasionally needed more).
2. **Process cleanup.** `Drop` order on `OtpFixture` is
   `_node` first (kills `erl`), then `_epmd` (sends
   `epmd -kill`, then `Child::kill`). Field declaration
   order is load-bearing here: Rust drops fields top to
   bottom, and the harness declares `_node` before `_epmd`
   to enforce the order. Killing `epmd` last keeps the
   dist port reachable while the node shuts down.
3. **Toolchain absence is `None`, not a failure.** The pre-
   consolidation helpers all returned silently when `epmd` or
   `erl` were missing; `OtpFixture::start` preserves that
   behaviour so the realotp tests stay opt-in for contributors
   who have not run `mise install`.
4. **Same cookie, configurable on the spec.** Default
   `erly_testcookie` matches every existing realotp.rs.
   Tests that need a cookie variant override via
   `OtpNodeSpec::cookie`.
5. **Sans local state on the host.** Each fixture binds to
   freshly-allocated ports (`free_port`); concurrent test
   processes do not collide. `127.0.0.1` is hardcoded;
   IPv6-only hosts are out of scope (matches existing
   realotp.rs behaviour).

### Pending implementation (foundation buildout)

The foundation buildout (`docs/process/plan.md` *Up next*)
introduces test patterns the current harness cannot express.
Each entry lands when its first caller wave is queued for
implementation; this section is the authoritative checklist
for what the harness owes those callers.

**MockAdapter modes:**

1. **trap_exit scenarios.** ~~Pending: `MockAdapter::with_exit
   (peer_pid, reason)`.~~ Shipped:
   `MockAdapter::with_exit(from: Pid, to: Pid, reason: Term)`
   emits one exit event on first `poll`; subsequent polls return
   `[]`. Lets `erly-node-blocking` / `erly-rpc` subscription tests
   verify the `trap_exit = true` vs `trap_exit = false` branch in
   their caller logic. Three-arg signature (not the two-arg doc
   shape) for OTP-wire fidelity and caller control over the
   `to` slot. `trace_token` always `None` (op 3, not op 13
   `DOP_EXIT_TT`). Matches the partial-strikethrough convention
   used for shipped item 6 (`compile_and_load`).
2. **Inbound `$gen_call` delivery.** ~~A mode that delivers a
   `RegSend` to a named pid carrying a `$gen_call`
   envelope, and records the caller's reply (via
   `Node::reply_gen_call` once that surface exists) for
   shape assertion. Shape: `MockAdapter::with_inbound_call
   (target, payload)`; the recording buffer captures the
   outbound reply and the test asserts against it.~~ Shipped:
   `MockAdapter::with_inbound_call(target: Atom, payload: Term)`
   returns a 4-tuple `(adapter, sent, fabricated_from, fabricated_tag)`
   so the test can pin the fabricated identity without accessor
   methods. The first `poll` emits one
   `DistEvent::Message(Box<DistMessage::RegSend { .. }>)` carrying
   `{'$gen_call', {From, [alias | Tag]}, payload}` (OTP 24+ alias
   path, op 6 `DOP_REG_SEND`); subsequent polls return `[]`.
   `send` silently records into `sent`, capturing the caller's
   `Node::reply_gen_call` dispatch (an `AliasSend` or `Send`)
   for test assertion. Fabricated identity is deterministic:
   `mockpeer@nohost` pid (id=100, creation=1), alias ref
   (node=`mockpeer@nohost`, creation=1, ids=`[1,2,3]`).
3. **Multi-pid mailbox dispatch.** ~~Pending: a mode that
   delivers messages addressed to N distinct local pids in
   one `poll`.~~ Shipped:
   `MockAdapter::with_fanout(pairs: Vec<(Pid, Term)>)`
   emits all N `DistEvent::Message` events on the first
   `poll` in order; subsequent polls return `[]`. Each pair
   maps to `DistMessage::Send { to, message, trace_token:
   None }` (OTP `DOP_SEND`, op 2, wire shape `{2, Unused,
   ToPid}` + payload). `send` silently records into `sent`;
   no alias capture. Lets `erly-node-blocking` mailbox-routing
   tests verify each `Mailbox` observes the right subset
   from a single inbound batch without booting a real OTP
   peer.
4. **Slow-peer / `send_blocking`.** ~~Pending: a mode that
   delays acking outbound writes by N polls, exercising the
   `send_blocking` blocks-until-drain-or-deadline path on
   `erly-erldist-blocking`. Shape:
   `MockAdapter::with_slow_drain(per_send_polls)`.~~ Shipped:
   `MockAdapter::with_slow_drain(per_send_polls: u32)`. Each
   `send` records into `sent` and adds `per_send_polls` to an
   internal `pending_polls` counter; each `poll` saturating-
   decrements the counter by 1 and returns `[]`. No events are
   ever emitted. Models the poll-count latency a `send_blocking`-
   style drain loop must spend before considering the channel
   flushed, without blocking the (synchronous) `send` call itself.
5. **Lifecycle event emission.** A mode that emits
   `DistConnectionEvent` shapes (connection drop, tick
   timeout, backpressure threshold crossed) on a scripted
   schedule, so `erly-erldist-blocking`'s lifecycle stream
   tests can assert ordering and content without booting a
   real peer. Shape: `MockAdapter::with_lifecycle_script
   (Vec<DistConnectionEvent>)`.
6. **Multi-peer fan-out.** ~~A `MultiMockAdapter` (or
   per-peer `MockAdapter` factory) for `erly-dist-pool-blocking`'s
   pool tests: N peers in one test, each scriptable
   independently, sharing a single recording buffer keyed
   by peer. Shape: `MockAdapter::pair(n_peers)` returning
   `Vec<MockAdapter>` plus a shared `Rc<RefCell<HashMap<
   PeerInfo, Vec<DistMessage>>>>`.~~ Shipped:
   `MultiMockAdapter::new(peers: Vec<PeerInfo>)` in
   `erly_otp_harness::multi_mock` (under the `mock` feature).
   Builds one `MockAdapter::new(vec![])` per peer and keeps a
   parallel `HashMap<PeerInfo, Arc<Mutex<Vec<DistMessage>>>>`
   index pointing at the same buffers. `sent_for(&peer)` returns
   the per-peer `Arc` clone for keyed lookup. Each adapter
   defaults to record-only mode; re-wrap any slot via the
   regular `MockAdapter` constructors for scripted shapes.
7. **TLS cert verifier hooks.** Scenarios that drive
   caller-supplied `ServerCertVerifier` /
   `ClientCertVerifier` callbacks for
   `erly-erldist-tls-blocking`. Shape:
   `MockAdapter::with_handshake_cert(cert_chain)` so the
   verifier hook fires with a known input; the recording
   buffer captures the verifier's return value.
8. **Handler panic injection.** A mode that runs the
   caller's event handler under `catch_unwind`, asserts
   the `NodeEvent::HandlerPanicked` event fires, and
   verifies the node continues running. Shape:
   `MockAdapter::with_panicking_handler(panic_at_event_n)`.

**OtpFixture extensions:**

1. **Companion library auto-load.** ~~`OtpFixture::with_companion_library()`
   builder method that adds `erly_companion` to the started node's code
   path.~~ Shipped: `OtpNodeSpec::with_companion_library()` resolves
   the OTP-major-matched blob from `erly-companion-beams`, writes it as
   `erly_companion.beam` into a per-fixture `tempfile::TempDir`, and
   adds the dir via `-pa` so the peer's code path contains the companion
   at boot time. Tempdir lives until the fixture drops (declared last
   in `OtpFixture` for correct Drop order). Unsupported OTP majors
   skip via `fixture_unavailable`. Covered by
   `crates/erly-otp-harness/tests/companion_library.rs`.
2. **TLS dist enablement.** ~~`OtpFixture::with_tls(TlsConfig)`
   builder method that starts the OTP node with `inet_tls_dist`
   enabled via the `-proto_dist inet_tls` /
   `-ssl_dist_optfile <path>` command-line shape. Required for
   `erly-erldist-tls-blocking::tests/realotp.rs`.~~ Shipped:
   `OtpNodeSpec::with_tls(OtpTlsConfig)` (builder on the spec,
   not the fixture). `OtpTlsConfig` carries CA + server + client
   cert/key paths, a `verify_peer` toggle (default `true`), and a
   `tls_versions` list (default `[Tls1_2, Tls1_3]`). At fixture
   start the harness renders `ssl_dist.conf` via
   `otp_tls::render_ssl_dist_conf` into a per-fixture tempdir and
   threads `-proto_dist inet_tls -ssl_dist_optfile <path>` into
   the `erl` boot args. The tempdir is held in a Drop-ordered
   `OtpFixture` field (declared last, outlives `_node`) so the
   conf file stays on disk for the node's lifetime. Two bugs
   fixed post-initial-ship:
   - `render_ssl_dist_conf` now gates `fail_if_no_peer_cert` to
     the server section only; the client section omits it.
     `ssl:connect` rejects `fail_if_no_peer_cert` as a
     server-only option when OTP dials out as a TLS client.
   - `OtpFixture::start` now skips the `wait_for_applications`
     RPC probe when `skip_application_readiness` is set (auto-set
     by `with_tls`); a TLS-only node rejects the plaintext dist
     probe and the fixture was returning `None` silently.
   Migration target: `erly-erldist-tls-blocking::tests/realotp.rs`
   and `erly-node-blocking::tests/realotp_tls_inbound.rs`.
3. ~~**Multi-node fixture.** `OtpFixture::start_cluster(n)`
   returning `Vec<OtpFixture>` with peers pre-connected via
   `net_kernel:connect_node/1`. The single existing deferral
   above (`OtpClusterFixture`) is the same axis; the
   foundation buildout makes this load-bearing for
   `erly-cluster-fanout`, `erly-dist-pool-blocking`, and
   `erly-node-blocking`'s multi-peer tests rather than waiting on
   `erly-net-kernel`.~~ Shipped: `OtpClusterSpec::new(n)` (uniform
   N-node builder, cookie/timeout/net_ticktime/otp_version
   builder methods) and v2 `OtpClusterSpec::from_specs(Vec<OtpNodeSpec>)`
   (heterogeneous clusters with explicit per-node specs --
   distinct cookies, eval scripts, OTP versions, TLS configs,
   etc.) + `OtpFixture::start_cluster(&spec) ->
   Option<OtpClusterFixture>`. Supported size: 1..=`MAX_CLUSTER_SIZE`
   (currently 10). A 1-node cluster is degenerate but valid;
   the upper bound guards against accidental resource exhaustion
   and lifts with CI data. Boot sequence: shared EPMD, N `erl`
   spawns, EPMD + kernel/stdlib readiness per node, hub-and-spoke
   connect from nodes[0] then full-mesh cross-connect for N >= 3,
   mesh verification via `erlang:nodes()` on every node.
   `OtpClusterFixture` owns the shared `EpmdGuard` (drops last) and
   `Vec<OtpFixture>` (each with `_epmd: None`). Self-skips on
   toolchain absence; panics in matrix mode. Covered by
   `crates/erly-otp-harness/tests/start_cluster.rs`.
4. ~~**Coverage mode pre-arming.**
   `OtpFixture::with_coverage_support()` ensuring the
   BEAMASM build is the one started so
   `code:coverage_support/0` returns a non-empty list.
   Required for `erly-cover-blocking`'s native-path realotp
   tests; without this the fixture defaults to whichever
   `erl` `mise` resolves first, which may or may not have
   coverage support compiled in.~~ Shipped:
   `OtpNodeSpec::with_coverage_support()` builder method
   (field `with_coverage_support: bool`, default `false`).
   Before the main fixture starts, `OtpFixture::start`
   spawns a short-lived `erl -noshell` probe (no EPMD, no
   net_kernel) and calls `code:coverage_support/0`, which
   returns a boolean in OTP 27+. `true` => BEAMASM present,
   fixture proceeds. `false` or exception (pre-OTP-27
   builds where the function does not exist) =>
   `OtpFixture::start` returns `None`, the same
   self-skip shape as a missing toolchain. Replaces the
   coarse `selected_otp_major() >= 27` heuristic in
   `erly-cover-blocking::tests/realotp.rs` with an actual
   capability probe against the resolved OTP build.
5. **Eval / load helpers.** ~~`OtpFixture::compile_and_load`~~
   shipped in the tool-builder wishlist sweep. The
   final signature parses the module name from the
   `-module(Name).` attribute rather than taking a separate
   argument: `compile_and_load(&self, source: &str) ->
   Result<Atom, CompileAndLoadError>`. Available to
   `erly-erl-rewrite`'s differential tests and to xtask
   oracle probes that synthesize one-off modules.

### Canonical test patterns

Reference recipes for the patterns the harness supports today
and will support after the Pending list lands. One paragraph
each, with `cite` pointing at the implementation.

- **Lifecycle close.** `MockAdapter::dropping_after_send`
  records one outbound send, then emits
  `DistEvent::Closed` on the next poll. The companion
  `Rpc::on_event` handles `Closed` by calling
  `on_disconnect` internally; the test asserts the
  caller's `NodeDown` (or `XClientError::Adapter`)
  routing. Used across `erly-process-info`,
  `erly-system-info`, `erly-app-runtime`,
  `erly-trace-blocking`, `erly-instrument-blocking`,
  `erly-msacc-blocking`. Cite: `mock::MockAdapter`
  `Mode::DroppingAfterSend` arm.
- **Scripted reply.** `MockAdapter::new(replies)` pops one
  reply per `send` and delivers it as an `AliasSend`
  carrying the captured outgoing alias. The test scripts
  the canned response shape and asserts the caller
  parses it correctly. Cite: `mock::MockAdapter`
  `Mode::Replies` arm + `extract_alias`.
- **Send failure.** `MockAdapter::failing()` returns
  `Err(MockError(...))` from every `send` so the test
  exercises the `XClientError::Adapter(_)` routing path.
  Cite: `mock::MockAdapter` `Mode::Failing` arm.
- **Real-OTP differential.** `OtpFixture::start(spec)`
  boots epmd + erl; the test connects via
  `erly-erldist-blocking`, exercises the verb / feature
  under test against the real peer, and asserts behaviour
  matches the caller crate's model. Cite:
  `OtpFixture::start` + each caller's
  `tests/realotp.rs`.
- **Multi-node cluster.** `OtpFixture::start_cluster(&spec)`
  boots N peers pre-connected into a full mesh; the test
  exercises cluster-wide verbs against the cluster shape.
  `OtpClusterFixture::nodes()` returns the ordered slice;
  each entry is an `OtpFixture` suitable for direct
  `erly-erldist-blocking` connections. Cite:
  `OtpFixture::start_cluster` +
  `crates/erly-otp-harness/tests/start_cluster.rs`.

## Out of scope

### Out of domain

- **Production OTP node lifecycle.** This crate is for test
  scaffolding; a caller that wants to run an embedded BEAM in
  production builds it themselves.
- **Differential test assertions.** Each caller crate owns
  the assertions it makes against the booted node. The
  harness intentionally exposes plumbing only.
- **Fixture-byte regeneration.** `erly-fixtures` (the
  separate, not-yet-extant crate referenced in the roadmap)
  owns the BEAM-byte / ETF-capture / dist-recording
  regeneration tooling. This crate spawns *live* nodes
  callers query directly.
- **Async live-OTP fixture.** The `OtpFixture` path (epmd +
  `erl` spawn, EPMD readiness probe) is blocking-only: it
  composes `erly-epmd-blocking` and the realotp callers are
  blocking by construction. The async *mock* path is in scope
  via the `mock-tokio` feature (`mock_async::MockAsyncAdapter`).

### Deferred (with engineering reason)

- **Workload helpers.** `OtpNodeSpec::workload(Workload::SeqLoop)`
  for canned eval scripts, instead of the free-form `eval`
  string. *Engineering reason:* only `erly-trace-blocking`
  needs a custom workload today; canned helpers earn their
  place at the third caller.
- **Readiness polling over a TLS dist connection.**
  `wait_for_applications`, `wait_for_registered_name`, and the
  cluster mesh-connect / mesh-verify loops all drive
  `erly-erldist-blocking`, so they cannot reach a peer booted
  with `-proto_dist inet_tls`. Each declines fast with a
  diagnostic instead of burning the caller's budget; a test that
  needs to poll a TLS peer drives `erly-erldist-tls-blocking`
  itself. *Engineering reason:* the TLS client pulls rustls and
  its transitive crypto stack, and `erly-otp-harness` is a
  dev-dependency of a large share of the workspace -- promoting
  it from dev-dep to dep would link that stack into every test
  binary that touches the harness, for a code path most of them
  never take. Lifts if the harness gains a TLS-polling caller
  that justifies the link cost, at which point the natural shape
  is a `tls` cargo feature that swaps the client behind the
  existing helper signatures.
- **Cluster size > `MAX_CLUSTER_SIZE` (10).** Upper bound set
  conservatively as a guard against accidental resource
  exhaustion in tests (each node spawns an `erl` child, opens
  a TCP listener, and registers with EPMD; many concurrent
  cluster fixtures, each with many nodes, can exhaust file
  descriptors). Lifts when measurements confirm safety at
  higher N.

## Definition of done

- `OtpFixture::start`, `OtpNodeSpec`, `EpmdGuard`,
  `OtpNodeGuard`, `free_port`, `epmd_available`,
  `erl_available` implemented per the shapes above.
- `expected_otp_release()` and `expected_otp_major()`
  accessors present; they derive the canonical value from
  `otp-matrix.toml` and follow `ERLY_OTP_VERSION` during
  release-matrix runs.
- `otp_command`, `otp_command_for`, `selected_otp_version`, and
  `OtpNodeSpec::otp_version` present so live tests can run
  against an explicit peer OTP version without changing PATH.
- `elixir_command`, `elixir_command_for`, and
  `selected_elixir_version` present so Elixir form-patch tests
  can run against explicit Erlang / Elixir matrix rows.
- `mock` cargo feature gates a `mock` module with
  `MockAdapter` (impl `erly_erldist::Adapter`, behaviour modes
  span standard reply queues, send-failure, close-after-send,
  unconditional close with custom `NodeDownReason`, idle ticking,
  reply-then-drop, slow-drain latency model, one-shot inbound
  `$gen_call`, one-shot exit signal, and multi-pid fanout),
  `MockError`, `extract_alias`,
  `mock_local_caller`, `mock_rpc`, `mock_peer_info`, `atom`,
  `atom_term`. Plus the `poll_until` + `PollStep` polling
  helper at the crate root (not gated; used by realotp tests
  across the live family). The `mock` feature is off by
  default; callers opt in on their dev-dep line.
- Workspace registration:
  - `crates/erly-otp-harness` in root
    `Cargo.toml::workspace.members`.
  - In `excluded` set in
    `crates/xtask/src/main.rs::cmd_check_layers` (test-only
    crate, not in `layer_map`).
- Per-caller adoption:
  - The realotp callers (`erly-cluster`,
    `erly-trace-blocking`, `erly-instrument-blocking`,
    `erly-msacc-blocking`, `erly-process-info`,
    `erly-system-info`, `erly-app-runtime`) depend on this
    crate as a `[dev-dependencies]` entry.
  - The live-node wrapper crates that unit-tested with a
    recording mock (`erly-process-info`, `erly-system-info`,
    `erly-app-runtime`, `erly-trace-blocking`,
    `erly-instrument-blocking`, `erly-msacc-blocking`) depend with
    `features = ["mock"]` and use `mock::MockAdapter` rather
    than inline duplicates.
  - Hard-coded OTP-major assertions in each realotp suite are
    replaced with `expected_otp_release()`.
- All five gates green
  (`cargo build --workspace`, `cargo test --workspace`,
  `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo fmt --check --all`, `cargo xtask check-layers`).
- All caller `tests/realotp.rs` suites pass under
  `cargo test -p <crate> --test realotp -- --ignored` against
  the mise-pinned OTP toolchain.

## Trust model

Test-only. The test process owns the spawned children; same-
access caveat applies (the user attacking themselves is out
of scope). The harness binds to `127.0.0.1` exclusively and
uses a fixed test cookie that is plainly visible in the
source.

## Performance budget

N/A: dev-only; not benchmarked. The qualitative win is the
readiness probe replacing a worst-case fixed `800ms` sleep
on a fast local machine -- typical poll-until-ready
completes within one or two iterations (50-100ms).

## Test strategy

- **Integration tests in `tests/`.** Six self-skipping
  integration tests (via `OtpFixture::start` returning
  `None` when the toolchain is absent) exercise
  harness-specific features that caller tests cannot
  cover in isolation:
  - `tests/with_tls.rs` -- boots an OTP node with
    `inet_tls_dist` via `OtpNodeSpec::with_tls`, connects
    via `erly-erldist-tls-blocking`, verifies one
    `rpc:call` round-trip.
  - `tests/start_cluster.rs` -- exercises
    `OtpFixture::start_cluster`: uniform two-node and three-node
    cluster membership assertions via `OtpClusterSpec::new`,
    plus four v2 scenarios via `OtpClusterSpec::from_specs`
    (heterogeneous three-node, degenerate one-node, seven-node
    above the v1 cap, and a two-node cluster where only one
    node asks for `with_companion_library` -- the per-node
    spec fields reach the `erl` command line or they do not).
  - `tests/with_coverage_support.rs` -- exercises
    `OtpNodeSpec::with_coverage_support`; verifies the
    fixture starts and is `Some` on a standard OTP 29
    build.
  - `tests/concurrent_start.rs` -- exercises concurrent
    fixture startup so isolated EPMD allocation and node-name
    generation remain independent under parallel test load.
  - `tests/companion_library.rs` -- exercises
    `OtpNodeSpec::with_companion_library`; verifies the
    companion `.beam` lands on the peer's code path at
    boot time.
  - `tests/compile_and_load.rs` -- exercises
    `OtpFixture::compile_and_load`; verifies OTP accepts
    the `.beam` via `code:load_binary/3`.
- **Caller tests also cover the harness.** Every
  caller's `tests/realotp.rs` exercises the live fixture
  path; lifecycle / reply-unwrapping suites exercise the
  `mock` feature. A failure in the harness surfaces across
  the caller suites.
- **No oracle.** Per ADR 0008's adapter-crate carve-out
  (ADR 0016), differential testing belongs to the caller.
- **`cargo build` covers compile-time correctness.** The
  harness compiles only when its dependents compile (both
  with and without the `mock` feature); the layer-rule
  check confirms the dev-dep graph stays sane.
- **`with_slow_drain` models poll-count latency, not
  wall-clock time.** The `pending_polls` counter decrements
  once per `poll` call regardless of wall-clock elapsed
  time. A caller using `send_blocking(deadline=100ms)`
  under this mock observes drain latency in poll-count
  terms; the mock does not block for any measurable wall-
  time duration, so a deadline expressed in milliseconds
  has no bearing on how many poll calls the adapter
  accepts before the counter reaches zero.

## Runtime stance

I/O-allowed (test-only). Std + `erly-symbols`,
`erly-erldist`, `erly-erldist-blocking`,
`erly-epmd-blocking`, `erly-etf`, and `erly-rpc`.
`tokio` is an optional feature dep via `mock-tokio`;
without it: no tokio, no async-std. No salsa. No
logging. `Send`; not `Sync` (one fixture per test).

## Open questions

1. **Where does `erly-fixtures` go when it lands?** The
   roadmap names a sibling test-infra crate for BEAM-byte
   / ETF-capture regeneration. If both crates end up in the
   same layer-exclusion bucket, a future restructure may
   collapse them under a `crates/test-infra/` directory.
   The current flat `crates/erly-otp-harness` layout
   matches every other crate; the regroup earns its place
   when the second test-only crate lands.
2. **Dev-dep filter in `cmd_check_layers`?** The xtask
   currently iterates `package.dependencies` of every kind
   (normal, dev, build) and a named exclusion set keeps
   test-only crates out of the layer map. A more general
   fix is filtering `dep.kind != Development` on edges
   pointing *into* test-only crates, dropping the
   exclusion set entirely. Trigger to act: when
   `erly-fixtures` lands and the exclusion set would
   otherwise grow to two entries, switch to the kind
   filter and remove the exclusion entries.

## Notes on design choices

- **Test-only crate over a `test-utils` feature on a
  production crate.** A feature on (say)
  `erly-erldist-blocking` would mean the harness's deps
  on `erly-epmd-blocking` and friends contaminate the
  feature graph of a production crate. Splitting into a
  separate test-support crate keeps the layer map
  clean and the production graph free of test
  scaffolding. (Separate does not mean unpublished: the
  crate is published so downstream projects can dev-depend
  on it; layer exclusion is a distinct concern.)
- **`port_please` over `names`.** Both work; `port_please`
  returns a typed `Found` / `NotFound` discriminant that
  maps directly onto "ready / not yet" without a substring
  search through the names listing. It is also the smaller
  EPMD round trip.
- **No async live-fixture API.** The live `OtpFixture` path is
  blocking; every realotp caller is blocking. An async facade
  would add indirection over `erly-epmd-blocking`. The async
  *mock* path (`mock-tokio` feature) covers tokio-based callers
  that need mock-driven unit tests.
- **`OtpNodeSpec` is fluent, not builder-typestate.** The
  configuration surface is small (four fields). A typestate
  builder (`OtpNodeSpec::new(...).cookie(_).build()`) would
  be ceremony.
