# dreamvm-test-harness

Status: not started
Milestone: v0.1
Layer: exempt -- test infra (per ADR 0001)

## What this crate is

Test infrastructure for the DREAM workspace. Provides a `Harness`
struct that wraps a `Vm` and loaded fixture state, BDD-shaped fluent
helpers (`given_module` / `when_called` / `then_returns`) that make
crate-level tests read as specification prose, and differential-oracle
assertion helpers (`assert_matches_oracle`, `OracleEntry`) that load
committed TOML oracle files and verify DREAM's output matches C BEAM's
captured canonical results entry-by-entry. Consumed via `[dev-
dependencies]` only; ships no production code.

## Scope

- **`pub struct Harness`** -- the entry point. Owns a `Vm` and the
  fixture state loaded into it. All test interaction flows through
  this type.

- **`Harness::new() -> Self`** -- constructs a fresh `Vm` and returns
  a `Harness` wrapping it. Sets up no fixtures; the caller loads them
  explicitly. Defers to `Vm::new`'s own budget (< 1ms at v0.1; no
  fixture I/O).

- **`Harness::load_fixture(name: &str) -> Result<(), HarnessError>`**
  -- looks up a compiled `.beam` by name from `dreamvm-test-fixtures`
  and loads it into the owned `Vm`. `name` is the bare fixture name
  (`"factorial"`); the harness resolves the path. Returns
  `HarnessError::FixtureNotFound` if the name is unknown;
  `HarnessError::LoadError(dreamvm::VmError)` on `Vm::load` failure.

- **`Harness::call(module: &str, function: &str, args: &[Term]) -> CallResult`**
  -- wraps `Vm::call`. Returns a `CallResult`, a rich result type with
  assertion helpers:
  - `.expect_ok(self) -> Term` -- asserts no exception; returns the
    return value; panics with a helpful message otherwise.
  - `.expect_exception(self) -> ExceptionInfo` -- asserts an exception
    was raised; returns its class, reason, and stack trace.
  - `.expect_reductions(self, n: u64) -> &Self` -- asserts the call
    consumed exactly `n` reductions; returns `&Self` for chaining.

- **`assert_matches_oracle(call_result: &CallResult, oracle_path: &Path)`**
  -- loads a committed oracle TOML from `oracle_path` and asserts the
  `CallResult` matches each `OracleEntry` in the file. Panics with a
  diff-shaped message on any mismatch. The oracle TOML begins with a
  comment block recording the OTP version, generation date, and the
  xtask command that produced it; `assert_matches_oracle` reads those
  fields for diagnostic output on failure.

- **`pub struct OracleEntry`** -- the TOML-deserializable entry shape.
  Fields:
  - `args: Vec<String>` -- input arguments in human-readable term
    notation (used for labelling; the harness re-parses them via
    `dreamvm::term::parse_term_notation`).
  - `expected_return: Option<String>` -- expected return value in term
    notation; `None` if the entry expects an exception.
  - `expected_exception: Option<OracleException>` -- expected exception
    class and reason; `None` if the entry expects a normal return.
  - `expected_reductions: Option<u64>` -- expected reduction count;
    `None` to skip the reduction assertion for this entry.

- **`pub struct OracleException`** -- the nested exception shape within
  `OracleEntry`. Fields: `class: String` (`"error"`, `"exit"`, or
  `"throw"`), `reason: String` (term notation).

- **`gen_oracle_input` helpers** -- curated-input builders used by the
  xtask oracle-generation subcommands when constructing the input sets
  to drive against `erl -noshell`. Examples: `small_integers()`,
  `boundary_integers()`, `common_atoms()`. These live in a `pub mod
  gen_oracle_input` and are the single source of truth for what inputs
  each oracle covers.

- **BDD-shaped fluent helpers** -- a `GivenModule`, `WhenCalled`, and
  `ThenAssert` builder chain:
  ```rust
  harness.given_module("factorial")
         .when_called("fact", &[10.into()])
         .then_returns(3628800.into());

  harness.given_module("factorial")
         .when_called("fact", &[10.into()])
         .then_exception("error", &atom!("function_clause"));
  ```
  `given_module` asserts the named fixture is already loaded (returns
  `GivenModule`); `when_called` records the call site (returns
  `WhenCalled`); `then_returns` / `then_exception` drive `Harness::call`
  and delegate to the appropriate `CallResult` assertion helper.

## Out of scope

### Out of domain

- **Oracle file generation.** Lives in xtask subcommands
  (`cargo xtask gen-bif-oracle`, `cargo xtask gen-interp-oracle`, etc.).
  The harness provides the `gen_oracle_input` input builders those
  subcommands consume; it does not shell out to `erl -noshell` or write
  oracle files itself.
- **Fixture compilation from `.erl` source.** That is `cargo xtask
  gen-fixtures`, which recompiles `.erl` sources against the pinned
  toolchain. The harness only loads already-compiled `.beam` binaries.
- **The oracle input files themselves.** Committed under each crate's
  `tests/oracles/` directory (e.g. `crates/dreamvm-bif-erlang/tests/
  oracles/`). The harness loads and asserts against them; it does not
  own them.
- **CI orchestration.** GitHub Actions config lives under `.github/`;
  the harness has no opinion on when or how tests are invoked.

### Deferred (with engineering reason)

- **Process-model harness helpers.** `spawn_process`, mailbox
  inspection, link / monitor assertion helpers. Deferred to v0.2.
  *Engineering reason:* process spawn and mailbox require
  `dreamvm-process`, which is a v0.2 crate. No process model exists
  at v0.1; factorial does not need spawn.
- **Cluster harness helpers.** Multi-node setup, cross-node call
  helpers, EPMD fixture support. *Engineering reason:* distribution
  requires `dreamvm-distribution` (v0.3+) and tokio-backed adapter
  crates from erly's concurrency direction (`erly-erldist-tokio`,
  `erly-rpc-tokio`, `erly-epmd-tokio`, Wave 2). Until those land,
  there is no node to test against. Trigger: erly-concurrency
  Wave 2 + dreamvm-distribution v0.3.
- **Mode 3b property-differential support.** Predicate-based
  non-deterministic trace assertions (for concurrent / scheduler-
  dependent behaviour). Deferred to v0.2. *Engineering reason:*
  requires `ExecutionTrace` from the process model; no trace type
  exists at v0.1.

## Definition of done (v0.1)

- `Harness`, `CallResult`, `OracleEntry`, `OracleException`,
  `HarnessError` types defined, public, and documented.
- `Harness::new`, `load_fixture`, and `call` implemented against the
  v0.1 `dreamvm` crate's `Vm` API.
- `assert_matches_oracle` parses a TOML oracle file and asserts
  return value, exception class / reason, and reduction count per
  entry.
- BDD-shaped fluent helpers (`given_module` / `when_called` /
  `then_returns` / `then_exception`) compile and tests written with
  them read as specification prose.
- At least one consuming crate (`dreamvm-interp`) has integration
  tests that use the harness against a committed oracle file and pass.
- `gen_oracle_input` helpers (`small_integers`, `boundary_integers`,
  `common_atoms`) are public and consumed by at least one xtask oracle
  subcommand.
- Scope doc bumped to `Status: ready` after the release-readiness
  walk per ADR 0005.

## Performance budget

- **`Harness::new`**: defers to `Vm::new`'s budget (< 1ms); no
  additional allocation beyond the `Harness` wrapper itself.
- **`Harness::load_fixture`**: bounded by `Vm::load` plus one
  filesystem read to locate the fixture in `dreamvm-test-fixtures`.
  Not separately budgeted; fixture loading is per-test setup and
  expected to dominate test time only on very cold runs.
- **Per-test harness overhead** (wrapping `Vm::call`, constructing
  `CallResult`, running a `then_returns` assertion): < 100us. The
  test body's actual work -- executing `.beam` bytecode -- dominates.
- **`assert_matches_oracle`** (TOML parse + entry-by-entry diff):
  not on the hot path; runs once per test file. No budget constraint
  beyond "don't be embarrassing."

Benchmarks: measured via a synthetic harness self-test (`cargo test
-p dreamvm-test-harness -- --nocapture timing`) that records wall time
for `Harness::new`, `load_fixture`, and a single `call` with a trivial
`.beam`. Not a formal benchmark; a smoke check.

## Test strategy

- **Harness self-tests**: the harness wraps `Vm`; if `Vm`'s API
  changes shape, the harness tests catch it. Tests exercise each
  public method against a known-good fixture (`factorial.beam`).
- **Snapshot tests for oracle TOML deserialization**: a committed
  sample oracle TOML is parsed and the resulting `Vec<OracleEntry>` is
  compared against a hard-coded expected value. Catches regressions in
  the TOML schema.
- **Property tests for `OracleEntry` round-trip**: serialize an
  `OracleEntry` to TOML and deserialize back; assert the result equals
  the original. Verifies `serde` derive correctness and TOML encoding
  symmetry. Uses `proptest`.
- **Integration smoke**: a test that loads `factorial.beam`, calls
  `fact/1` with a known input, and asserts via both the fluent helpers
  and `assert_matches_oracle` against a committed oracle file. Green
  on every `cargo test` run; ensures the harness compiles against the
  live `dreamvm` crate.

## Runtime stance

Synchronous. The harness wraps `Vm`, which is synchronous at v0.1
(no process model, no scheduler, no async executor). Per ADR 0002,
the test tier is not constrained by the sans-io discipline; if a
future version of `Vm` gains async entry points, the harness may
add `async` helpers. At v0.1: no `tokio`, no `async-std`, no async
functions.

## Dependencies

- `dreamvm` (workspace dev-dep) -- the `Vm` type and `Term` type
  the harness wraps.
- `dreamvm-test-fixtures` (workspace dev-dep) -- fixture path
  resolution and `.beam` binary access.
- `serde` with the `derive` feature -- `OracleEntry` and
  `OracleException` deserialization.
- `toml` (workspace dep) -- oracle TOML file parsing.
- `proptest` (dev-dep) -- property tests for `OracleEntry` round-trip.

No production dependencies beyond `serde` and `toml`; the crate is
test-only by design.

## Open questions

- **Term notation format for oracle fields.** The `args`,
  `expected_return`, and `expected_exception.reason` fields store
  terms as strings (`"3628800"`, `"{error, badarg}"`). The notation
  needs a spec and a `dreamvm::term::parse_term_notation` entry point.
  Placeholder notation (Erlang-style) is the obvious choice; confirm
  when `dreamvm-term` has a `Display` impl.
- **Reduction count sensitivity.** The `expected_reductions` field
  asserts an exact count. Exact counts may be brittle if the
  interpreter's reduction accounting changes between commits. Consider
  a tolerance band (`expected_reductions_min` / `_max`) or a
  `#[ignore]` attribute for reduction assertions until the scheduler
  model stabilises. Decide before v0.1 ships.
- **`proptest` vs `quickcheck`.** The test-infrastructure design
  discussion does not mandate one over the other; `proptest` is the
  current assumption here based on its shrinking quality. Confirm when
  the workspace-level property-test crate choice is settled.
