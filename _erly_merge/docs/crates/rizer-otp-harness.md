# rizer-otp-harness

Status: ready
Release: v0.1
Layer: not in the layer map (test-only, like `xtask` and the
planned `rizer-fixtures`; excluded via the `cmd_check_layers`
exclusion set)

## What this crate is

A test-only support library for rizer's real-OTP integration
tests. It owns the boilerplate that every `tests/realotp.rs`
file in the workspace was duplicating: locate a pair of free
TCP ports, spawn an ephemeral `epmd`, spawn an `erl` node
pinned to that EPMD instance, **poll EPMD until the node has
registered** (replacing the fixed `thread::sleep(800ms)` that
five crates copied), and expose typed guards that tear the
processes down on `Drop`.

Consumers are the `tests/realotp.rs` files of the phase-9.5
adapter and live-wrapper crates that drive `rizer-erldist-
blocking` against a real BEAM node:

- `rizer-cluster`
- `rizer-trace-live`
- `rizer-instrument-live`
- `rizer-msacc-live`
- `rizer-process-info`

The crate is consumed exclusively as a `[dev-dependencies]`
entry. It ships no public types intended for production use,
no oracle, and no ADR 0008 differential surface -- the
real-OTP differential surface lives in each consumer's own
`tests/realotp.rs`. This crate factors out the *plumbing*,
not the *assertions*.

References:

- `rizer-epmd-blocking::port_please` -- the readiness probe.
- The pre-consolidation realotp helpers (see git history of
  `crates/rizer-process-info/tests/realotp.rs` and siblings)
  for the duplicated shape this crate replaces.

## Scope

### Crate-wide shape

```text
/// Returns a free localhost TCP port. Caller binds it to the
/// EPMD daemon or the erl distribution port range.
pub fn free_port() -> u16;

/// Probes whether `epmd` is on PATH. Returns `false` and
/// prints a `mise install` hint when it is not.
pub fn epmd_available() -> bool;

/// Probes whether `erl` is on PATH. Returns `false` and
/// prints a `mise install` hint when it is not.
pub fn erl_available() -> bool;

/// Ephemeral `epmd -daemon -port <port>` child. Spawned with
/// `start(port)`; killed via `epmd -kill` plus `Child::kill`
/// on `Drop`.
pub struct EpmdGuard { /* private */ }

impl EpmdGuard {
    pub fn start(port: u16) -> Option<Self>;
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
    /// Cookie used by both peers. Default: `rizer_testcookie`.
    pub cookie: String,
    /// Erlang expression passed via `-eval`. Default:
    /// `"timer:sleep(infinity)."`. Override when a test needs
    /// the spawned node to drive workload (e.g. trace-live's
    /// `lists:seq/2` loop).
    pub eval: String,
    /// Maximum wall-clock budget for the post-spawn EPMD
    /// readiness probe. Default: 5 seconds. Polling cadence
    /// (50ms) is fixed; the budget is the user-visible knob.
    pub readiness_timeout: Duration,
}

impl OtpNodeSpec {
    pub fn new(short_name: impl Into<String>) -> Self;
    pub fn cookie(self, c: impl Into<String>) -> Self;
    pub fn eval(self, e: impl Into<String>) -> Self;
    pub fn readiness_timeout(self, d: Duration) -> Self;
}

/// A booted-and-ready epmd + erl pair.
pub struct OtpFixture { /* private; holds EpmdGuard + OtpNodeGuard */ }

impl OtpFixture {
    /// Boot epmd + erl per `spec`. Returns `None` when the
    /// toolchain is not available (CI without OTP installed)
    /// or the readiness probe times out. Both shapes are
    /// pre-existing realotp behaviour: skip the test instead
    /// of failing.
    pub fn start(spec: &OtpNodeSpec) -> Option<Self>;

    pub fn epmd_port(&self) -> u16;
    /// Full node name, e.g. `processinfotest@127.0.0.1`.
    pub fn node_name(&self) -> &str;
    pub fn cookie(&self) -> &str;

    /// Default `ConnectOptions` pointing at this fixture's
    /// EPMD / dist pair, with 5-second connect / read /
    /// write timeouts.
    pub fn connect_options(&self) -> rizer_erldist_blocking::ConnectOptions;

    /// `HandshakeIdentity` for a local-side initiator with
    /// the given short name and creation = 1.
    pub fn local_identity(
        &self,
        local_short_name: &str,
    ) -> rizer_erldist::HandshakeIdentity;

    /// Parsed `NodeName` for the spawned peer.
    pub fn peer_node_name(&self) -> rizer_symbols::NodeName;
}
```

### Behavioural guarantees

1. **Readiness probe replaces fixed-sleep.** `OtpFixture::start`
   loops `rizer_epmd_blocking::port_please(short_name,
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
   `rizer_testcookie` matches every existing realotp.rs.
   Tests that need a cookie variant override via
   `OtpNodeSpec::cookie`.
5. **Sans local state on the host.** Each fixture binds to
   freshly-allocated ports (`free_port`); concurrent test
   processes do not collide. `127.0.0.1` is hardcoded;
   IPv6-only hosts are out of scope (matches existing
   realotp.rs behaviour).

## Out of scope

### Out of domain

- **Production-grade OTP node lifecycle.** This crate is for
  test scaffolding. A consumer that wants to run an
  embedded BEAM in production builds it themselves; nothing
  here is `Send + Sync` for cross-thread reuse.
- **Differential test assertions.** Each consumer crate owns
  the assertions it makes against the booted node. The
  harness intentionally exposes plumbing only.
- **Fixture-byte regeneration.** `rizer-fixtures` (the
  separate, not-yet-extant crate referenced in the roadmap)
  owns the BEAM-byte / ETF-capture / dist-recording
  regeneration tooling. This crate spawns *live* nodes
  consumers query directly.
- **Distributed clusters / multi-node setup.** v0.1 boots
  exactly one `erl` node per fixture. The single-node
  shape covers every existing consumer.
- **Async / tokio.** This is integration-test scaffolding;
  the consumers are blocking by construction (every adapter
  is layer 5+ blocking).

### Deferred (with engineering reason)

- **Multi-node fixture.** A `OtpClusterFixture` that boots
  N peer nodes pre-connected by `net_kernel:connect_node/1`
  earns its place when a consumer test exercises peer-list
  introspection (the `cluster::system::nodes` verb is the
  natural first consumer; today's realotp tests assert
  only "the call returns" rather than "the peer list
  contains the spawned peers"). *Engineering reason:*
  multi-node coordination wants a pre-link RPC step the
  current single-node shape cannot express; lands when
  `rizer-net-kernel` ships.
- **Pinned-OTP-version harness.** `OtpNodeSpec::otp_release(26)`
  selecting a non-pinned `erl` via `mise exec`. *Engineering
  reason:* the multi-OTP-fixture xtask helpers
  (`oracle::shared::mise_exec` / `otp_release_for`) already
  cover the regenerate-fixtures workflow; live multi-OTP
  realotp testing is a separate axis and lands when a
  consumer needs it (e.g. `rizer-crashdump-diff`'s
  cross-OTP-version diff currently uses static fixtures).
- **Workload helpers.** `OtpNodeSpec::workload(Workload::SeqLoop)`
  for canned eval scripts, instead of the free-form `eval`
  string. *Engineering reason:* only `rizer-trace-live`
  needs a custom workload today; canned helpers earn their
  place at the third consumer.

## Definition of done for v0.1

- `OtpFixture::start`, `OtpNodeSpec`, `EpmdGuard`,
  `OtpNodeGuard`, `free_port`, `epmd_available`,
  `erl_available` implemented per the shapes above.
- Workspace registration:
  - `crates/rizer-otp-harness` added to root
    `Cargo.toml::workspace.members`.
  - Added to `excluded` set in
    `crates/xtask/src/main.rs::cmd_check_layers` (test-only
    crate, not in `layer_map`).
- Per-consumer migration:
  - `rizer-cluster`, `rizer-trace-live`,
    `rizer-instrument-live`, `rizer-msacc-live`, and
    `rizer-process-info` each gain a `[dev-dependencies]`
    entry on `rizer-otp-harness` and replace their inline
    `EpmdGuard` / `OtpNodeGuard` / `start_otp_node` /
    `epmd_available` / `erl_available` / `free_port` /
    `connect_options` helpers with calls into the harness.
  - The fixed `thread::sleep(Duration::from_millis(...))` in
    each `start_otp_node` becomes the harness's `port_please`
    backoff loop.
- All five gates green
  (`cargo build --workspace`, `cargo test --workspace`,
  `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo fmt --check --all`, `cargo xtask check-layers`).
- All five `tests/realotp.rs` suites pass under
  `cargo test -p <crate> --test realotp [--features blocking]
  -- --ignored` against the mise-pinned OTP toolchain.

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

- **No `tests/` directory of its own.** This crate's
  contract is exercised by every consumer's
  `tests/realotp.rs`. A failure of the harness surfaces as
  a failure of all five consumer suites; that signal is
  louder than a synthetic harness unit test.
- **No oracle.** Per ADR 0008's adapter-crate carve-out
  (ADR 0016), differential testing belongs to the consumer.
- **`cargo build` covers compile-time correctness.** The
  harness compiles only when its dependents compile; the
  layer-rule check confirms the dev-dep graph stays sane.

## Runtime stance

I/O-allowed (test-only). Std + `rizer-symbols`,
`rizer-erldist`, `rizer-erldist-blocking`,
`rizer-epmd-blocking`. No tokio, no async-std, no salsa,
no logging. `Send`; not `Sync` (one fixture per test).

## Open questions

1. **Where does `rizer-fixtures` go when it lands?** The
   roadmap names a sibling test-infra crate for BEAM-byte
   / ETF-capture regeneration. If both crates end up in the
   same layer-exclusion bucket, a future restructure may
   collapse them under a `crates/test-infra/` directory.
   v0.1 keeps the flat `crates/rizer-otp-harness` layout
   to match every other crate; the regroup earns its place
   when the second test-only crate lands.
2. **Dev-dep filter in `cmd_check_layers`?** The xtask
   currently iterates `package.dependencies` of every kind
   (normal, dev, build) and a named exclusion set keeps
   test-only crates out of the layer map. A more general
   fix is filtering `dep.kind != Development` on edges
   pointing *into* test-only crates, dropping the
   exclusion set entirely. Trigger to act: when
   `rizer-fixtures` lands and the exclusion set would
   otherwise grow to two entries, switch to the kind
   filter and remove the exclusion entries.

## Notes on design choices

- **Test-only crate over a `test-utils` feature on a
  production crate.** A feature on (say)
  `rizer-erldist-blocking` would mean the harness's deps
  on `rizer-epmd-blocking` and friends contaminate the
  feature graph of a production crate. Splitting into a
  separate, never-published crate keeps the layer map
  clean and the production graph free of test
  scaffolding.
- **`port_please` over `names`.** Both work; `port_please`
  returns a typed `Found` / `NotFound` discriminant that
  maps directly onto "ready / not yet" without a substring
  search through the names listing. It is also the smaller
  EPMD round trip.
- **No async API.** Every consumer is blocking. An async
  facade would add nothing but indirection.
- **`OtpNodeSpec` is fluent, not builder-typestate.** The
  configuration surface is small (four fields). A typestate
  builder (`OtpNodeSpec::new(...).cookie(_).build()`) would
  be ceremony.
