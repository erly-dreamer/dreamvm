# dreamvm-test-harness

Status: ready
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
  -- wraps `Vm::call`. Returns a `CallResult`, a result wrapper with
  assertion helpers:
  - `.expect_ok(self) -> Term` -- asserts no exception; returns the
    return value; panics with a helpful message otherwise.
  - `.expect_exception(self) -> dreamvm_error::Exception` -- asserts an
    exception was raised; returns the full `Exception` value (class,
    value, stacktrace shape).
  - `.expect_value(self, expected: Term)` -- assert helper for a known
    return value; panics with a diff if the result is `Err` or the
    value differs.
  - `.expect_reductions(self, n: u64)` -- deferred to v0.2 with the
    reduction-count oracle (see `dreamvm-interp` Deferred section);
    not present at v0.1.

- **`pub fn load_oracle(path: impl AsRef<Path>) -> Result<OracleFile, HarnessError>`**
  -- loads a committed oracle TOML from `path` and deserialises it
  into a typed `OracleFile` (provenance + entries).
- **`pub fn assert_matches_oracle(call_result: &CallResult, entry: &OracleEntry)`**
  -- asserts the `CallResult` matches the entry, panicking with a
  diff-shaped message on any mismatch.

- **`pub struct OracleFile`** -- `{ provenance: OracleProvenance,
  entries: Vec<OracleEntry> }`.
- **`pub struct OracleProvenance`** -- the TOML `[provenance]`
  section: `otp_version`, `generated_at`, `xtask_command`. Read for
  diagnostic output on oracle mismatches.

- **`pub struct OracleEntry`** -- the TOML-deserializable entry shape.
  Fields at v0.1:
  - `name: String` -- entry label (e.g. `"factorial_20"`); used in
    diagnostic output.
  - `args: Vec<String>` -- input arguments in human-readable term
    notation (re-parsed via `dreamvm::term::parse_term_notation`).
  - `expected_value: Option<String>` -- expected return value in
    term notation; `None` if the entry expects an exception.
  - `expected_exception: Option<String>` -- expected exception class
    name (`"error"` / `"exit"` / `"throw"`); `None` if the entry
    expects a normal return. v0.1 asserts class only; structured
    reason matching lands at v0.2 with the term-notation parser
    expansion that lets oracles encode `{Reason, Trace}` tuples.

  v0.1 deliberately keeps `expected_exception` as a plain class
  string (not a nested `OracleException` struct with a reason field)
  because v0.1's term-notation parser handles integers only -- a
  structured reason field would have no way to encode the tuple
  reasons OTP produces. The richer shape lands at v0.2.

- **`gen_oracle_input` helpers** -- curated-input builders used by the
  xtask oracle-generation subcommands when constructing the input sets
  to drive against `erl -noshell`. Examples: `small_integers()`,
  `boundary_integers()`, `common_atoms()`. These live in a `pub mod
  gen_oracle_input` and are the single source of truth for what inputs
  each oracle covers.

- **BDD-shaped fluent helpers** -- a `ModuleContext` / `CallBuilder`
  builder chain:
  ```rust
  harness.given_module("factorial")
         .when_called("fact", &[Term(Repr::Int(10))])
         .then_returns(Term(Repr::Int(3628800)));

  harness.given_module("exceptions")
         .when_called("raise_error", &[Term(Repr::Int(1))])
         .then_exception(dreamvm_error::Class::Error);
  ```
  `given_module` returns a `ModuleContext` bound to the loaded
  module; `when_called` records the call site (returns `CallBuilder`);
  `then_returns` / `then_exception` drive `Harness::call` and delegate
  to the appropriate `CallResult` assertion helper. The v0.1 oracle
  uses class-only assertions for exceptions (see `OracleEntry` above);
  the `then_exception` helper accepts a `dreamvm_error::Class` for the
  same reason.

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

- `Harness`, `CallResult`, `ModuleContext`, `CallBuilder`,
  `OracleFile`, `OracleProvenance`, `OracleEntry`, `HarnessError`
  types defined, public, and documented. (The `OracleException`
  struct shape from earlier drafts deferred to v0.2; v0.1 uses
  `expected_exception: Option<String>` on `OracleEntry` directly --
  see Scope section for the engineering reason.)
- `Harness::new`, `load_fixture`, and `call` implemented against the
  v0.1 `dreamvm` crate's `Vm` API.
- `load_oracle` parses a TOML oracle file into `OracleFile`;
  `assert_matches_oracle` asserts return value or exception class per
  entry. Structured exception-reason and reduction-count assertions
  deferred to v0.2 (see Scope and Deferred sections).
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
- **Oracle TOML deserialization**: the committed `dreamvm-interp` and
  `dreamvm-bif-erlang` oracle TOML files are parsed and asserted
  entry-by-entry against real `Vm` execution via the consuming crates'
  `tests/oracle.rs`. The harness's `load_oracle` and
  `assert_matches_oracle` paths are exercised end-to-end there;
  isolated schema snapshot tests deferred to v0.2 when the schema
  expands (reduction counts, structured exception reasons).
- **Property tests for `OracleEntry` round-trip**: deferred to v0.2.
  No `proptest` dependency is wired at v0.1; the schema is small
  enough that the integration usage in the consuming crates catches
  shape regressions. Adding proptest is paired with the v0.2 schema
  expansion that introduces fields worth round-tripping.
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
No production dependencies beyond `serde` and `toml`; the crate is
test-only by design. `proptest` is not wired at v0.1 (see Test
strategy); it lands with the v0.2 schema expansion.

## Open questions

- **Term notation format for oracle fields.** The `args`,
  `expected_return`, and `expected_exception.reason` fields store
  terms as strings (`"3628800"`, `"{error, badarg}"`). The notation
  needs a spec and a `dreamvm::term::parse_term_notation` entry point.
  Placeholder notation (Erlang-style) is the obvious choice; confirm
  when `dreamvm-term` has a `Display` impl.
- **Reduction count sensitivity.** Resolved: deferred to v0.2.
  The `expected_reductions` field and `expect_reductions` helper are
  not present at v0.1; reduction-count oracle entries land with the
  per-instruction cost model in `dreamvm-interp` at v0.2. Tolerance-
  band vs exact-count remains an open question to settle when the
  field is added.
- **`proptest` vs `quickcheck`.** Not relevant at v0.1 (no property
  tests wired). The decision lands when the v0.2 schema expansion
  introduces fields worth property-testing; `proptest` remains the
  current assumption based on shrinking quality.
