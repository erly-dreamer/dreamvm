# dreamvm-test-harness

Status: ready
Milestone: v0.2 (term-notation parser extended at C2)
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
  Fields:
  - `name: String` -- entry label (e.g. `"factorial_20"`); used in
    diagnostic output.
  - `args: Vec<String>` -- input arguments in human-readable term
    notation (re-parsed via `parse_term_notation`).
  - `expected_value: Option<String>` -- expected return value in
    term notation; `None` if the entry expects an exception.
  - `expected_exception: Option<String>` -- expected exception class
    name (`"error"` / `"exit"` / `"throw"`); `None` if the entry
    expects a normal return. The match arm asserts the class against
    the raised exception's `Class::as_str()` and panics on a
    non-exception interpreter fault (so an `InstructionPointerOutOfRange`
    can no longer masquerade as an expected exception).
  - `expected_reason: Option<String>` -- expected exception reason
    term in term notation, asserted against the raised exception's
    `Exception::value` when present; `None` pins the class only. The
    field is `#[serde(default)]` so existing oracle TOML files that
    omit it parse unchanged.

  History note: through v0.3 the exception arm bound the class string
  but asserted nothing -- any `CallError` (including interpreter
  faults) silently matched any expected class. Class assertion was
  wired as part of the same change that added `expected_reason`, once
  the term-notation parser was rich enough to encode reason terms.
  Structured `{Reason, Trace}`-tuple assertions remain a follow-on:
  reason matching today covers the term shapes the parser handles
  (integers, atoms, lists, tuples, bignums); full stack-trace shape
  assertion is still deferred.

- **`pub fn parse_term_notation(s: &str) -> Result<Term, ParseError>`**
  -- parse a term-notation string (v0.2 surface; previously
  `Option<Term>`-returning private function).

  Supported notation:
  - **Integers**: decimal with optional leading `-` (`0`, `-1`,
    `2432902008176640000`).
  - **Atoms**: bare identifiers (`foo`, `ok`, `true`) and single-quoted
    atoms (`'with spaces'`, `'it\'s'`).  Single-quote escape `\'`
    supported.
  - **Lists**: `[1, 2, 3]`, `[]` (nil), nested.  Proper lists only
    (see Deferred: improper cons).
  - **Tuples**: `{ok, 42}`, `{}`, nested.
  - **Pid / Ref placeholders**: require `parse_term_with_bindings`
    (see below); `parse_term_notation` returns `Err` if the input
    contains a placeholder.

- **`pub fn parse_term_with_bindings(s: &str, bindings: &TermBindings) -> Result<Term, ParseError>`**
  -- parse with placeholder resolution.  `Pid(N)` resolves to
  `bindings.pids[N]`; `Ref(N)` resolves to `bindings.refs[N]`.
  Out-of-range index returns `ParseError`.

- **`pub struct TermBindings`** -- placeholder binding context.
  ```rust
  pub struct TermBindings {
      pub pids: Vec<dreamvm_term::Pid>,
      pub refs: Vec<dreamvm_term::Ref>,
  }
  ```
  The test framework populates `pids` / `refs` with the actual
  `Pid` / `Ref` values generated by the process under test, then
  passes the bindings to `parse_term_with_bindings` when asserting
  against oracle entries.

- **`pub struct ParseError`** -- returned by `parse_term_notation` and
  `parse_term_with_bindings` on malformed input.  Implements
  `Display`, `Debug`, `Clone`, `PartialEq`, and `std::error::Error`.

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
  inspection, link / monitor assertion helpers. Deferred to v0.2/v0.3.
  *Engineering reason:* process spawn and mailbox require
  `dreamvm-process` (v0.2) and `dreamvm-sched` (v0.2). The harness
  adds helpers once those crates are stable and the C3 oracle pass
  exercises process-BIF entries.

- **Improper cons in list notation.** `[H | T]` where `T` is not a
  list (e.g. `[1 | 2]`).  *Engineering reason:* no BIF in the v0.2
  oracle set returns an improper list; the `|` separator would require
  a look-ahead change in the list parser.  Lands when the first oracle
  entry needs it.

- **Float notation.** `1.0`, `-3.14`.  *Engineering reason:* no BIF
  oracle entry in v0.2 requires a float literal; the parser frame for
  negative integers is already present and float parsing can slot in
  alongside it.  Lands when the first BIF oracle entry needs a float
  value.

- **Binary notation.** `<<1, 2, 3>>` or `<<"hello">>`.
  *Engineering reason:* binary BIFs land at v0.3; the notation lands
  with the C3 oracle pass for that milestone.

- **Map notation.** `#{key => value}`.  *Engineering reason:* map
  operations are not in the v0.2 BIF set; HAMT map representation
  lands at v0.2 with `dreamvm-gc` but map-returning BIFs land later.
  Notation lands when the first oracle entry needs it.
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
- **Higher-order BIF oracle-driver support** (C.2, post-v0.4 residual).
  The oracle test driver cannot dispatch through the `HO_BIF_REGISTRY`,
  so oracle entries for `maps:map/filter/fold/foreach` and the 16 HO BIFs
  are documentation-only (the OTP-verified values are recorded but no
  assertion runs). *Engineering reason:* extending the driver to thread a
  fun-value through HO dispatch is meaty oracle-infra work; queued for a
  fresh context window. Real coverage is missing until then.

## Definition of done (v0.1)

Completed. All items below shipped at v0.1.

- `Harness`, `CallResult`, `ModuleContext`, `CallBuilder`,
  `OracleFile`, `OracleProvenance`, `OracleEntry`, `HarnessError`
  types defined, public, and documented.
- `Harness::new`, `load_fixture`, and `call` implemented against the
  v0.1 `dreamvm` crate's `Vm` API.
- `load_oracle` parses a TOML oracle file into `OracleFile`;
  `assert_matches_oracle` asserts return value or exception class per
  entry.
- BDD-shaped fluent helpers (`given_module` / `when_called` /
  `then_returns` / `then_exception`) compile and read as spec prose.
- `gen_oracle_input` helpers (`small_integers`, `boundary_integers`,
  `common_atoms`) public and consumed by xtask oracle subcommands.
- [x] `Status: ready`; ADR 0005 7-item release-readiness checklist (Z3 walk: clean).

## Definition of done (v0.2)

- `parse_term_notation` promoted to public `Result<Term, ParseError>`
  API (previously private `Option<Term>`-returning).
- `parse_term_with_bindings` and `TermBindings` added.
- `ParseError` public type with `Display` / `Error` impls.
- Parser handles integers (regression-safe), atoms (bare and quoted),
  lists (proper), tuples, and `Pid(N)` / `Ref(N)` placeholders.
- 29 new parser unit tests (55 total; was 26).
- All v0.1 oracle integration tests (dreamvm-bif-erlang, dreamvm-interp)
  continue to pass unchanged.
- Deferred items (improper cons, floats, binaries, maps) scope-doc'd
  with concrete engineering reasons.
- Scope doc bumped to Milestone: v0.2 and `Status: ready`.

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

- `dreamvm` (workspace dep) -- the `Vm` type and `Term` type
  the harness wraps.
- `dreamvm-error` (workspace dep) -- `Exception`, `Class`.
- `dreamvm-interp` (workspace dep) -- `InterpError` (for
  `expect_exception` unwrapping).
- `dreamvm-term` (workspace dep) -- `AtomIndex`, `Pid`, `Ref`,
  `Repr` (for constructing `Term` values in the parser and tests).
- `dreamvm-test-fixtures` (workspace dep) -- fixture path
  resolution and `.beam` binary access.
- `erly-symbols` (workspace dep) -- `erly_symbols::Atom` for
  constructing canonical atoms inside the term-notation parser's
  `make_atom_term` helper.  Added at v0.2 when `parse_term_notation`
  was extended to support atom literals.
- `serde` with the `derive` feature -- `OracleEntry` deserialization.
- `toml` (workspace dep) -- oracle TOML file parsing.
- `thiserror` (workspace dep) -- `HarnessError` derive.

No production dependencies beyond those above; the crate is
test-only by design. `proptest` is not wired at v0.2 (see Test
strategy); it lands when the oracle schema has fields worth
property-testing at scale.

## Open questions

- **Reduction count sensitivity.** The `expected_reductions` field
  and `expect_reductions` helper are not present at v0.2; reduction-
  count oracle entries land with the per-instruction cost model in
  `dreamvm-interp` at v0.2. Tolerance-band vs exact-count is an open
  question to settle when the field is added.
- **`proptest` for oracle entry round-trips.** Not wired at v0.2.
  The question of `proptest` vs `quickcheck` remains deferred; lands
  when the oracle schema has fields worth property-testing at scale.
  `proptest` remains the current assumption based on shrinking quality.
- **Float literal notation.** No oracle entry currently needs a float
  literal. When one does, the syntax is obvious (`1.0`, `-3.14`), but
  we must nail down the parse/equality semantics relative to `Term::Eq`
  (bit-exact for floats) before landing it.
- **Improper cons notation.** `[H | T]` is unambiguous in Erlang but
  requires look-ahead in the list parser.  The open question is whether
  to use `[H | T]` exactly or `[H, ... | T]` for the multi-element
  head case.  Decide when the first oracle entry needs it.
## Resolved in C2 fix

- **`erly_symbols::Atom` validation.** ~~The `make_atom_term` helper
  panics if the atom string fails `erly_symbols::Atom::from_str`.~~
  (resolved: `make_atom_term` now returns `Result<Term, ParseError>`
  and propagates `AtomError::TooLong` as a clean `ParseError` rather
  than panicking.  UTF-8 quoted-atom decoding likewise returns `ParseError`
  on malformed byte sequences.)
