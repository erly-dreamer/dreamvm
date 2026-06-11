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

- **`Harness::new() -> Self`** -- constructs a fresh `Vm`, calls
  [`init_tracing`] so `DREAM_LOG=...` surfaces trace events without
  per-test setup, then preloads the `otp/lists` and `otp/maps` fixture
  bytes. The preloads are a baseline for fixtures that call the
  iterator-shaped higher-order BIFs (`lists:*`, `maps:*`): those
  intercepts were dropped at v0.5 in favour of the `.beam` user-module
  body, which requires the module to be loaded, so a code-path-free
  harness would otherwise `undef` those calls. Beyond the two preloads
  the caller loads fixtures explicitly. No background threads.

- **`Harness::default()`** -- equivalent to `Harness::new()`.

- **`Harness::run_scheduled(module, function, args) -> CallResult`**
  -- wraps `Vm::run_scheduled`, driving the call through the
  multi-process scheduler instead of the synchronous `Vm::call` path.
  Use this for fixtures that need a live mailbox and process table
  (`self() ! Msg` / `receive`, e.g. `wait_timeout`, `recv_marker`).
  The module must already be loaded.

- **`pub fn init_tracing()`** -- idempotent `tracing` subscriber
  installer. No-op unless `DREAM_LOG` is set; installs a
  `tracing_subscriber::fmt` layer filtered by the `DREAM_LOG`
  directive. Called automatically by `Harness::new`; exposed for tests
  that want tracing without a harness.

- **`Harness::load_fixture(name: &str) -> Result<(), HarnessError>`**
  -- looks up a compiled `.beam` by name from `dreamvm-test-fixtures`
  and loads it into the owned `Vm`. `name` is the bare fixture name
  (`"factorial"`). For flat names the harness resolves a path via
  `fixture_path`; for `otp/*` names it loads the embedded bytes via
  `Vm::load_bytes`. Returns `HarnessError::FixtureNotFound` if the name
  is unknown; `HarnessError::VmError(dreamvm::VmError)` on load failure.

- **`Harness::call(module: &str, function: &str, args: &[Term]) -> CallResult`**
  -- wraps `Vm::call`. Returns a `CallResult` -- a wrapper over a
  `pub result: Result<Term, VmError>` field, with assertion helpers:
  - `.expect_ok(self) -> Term` -- asserts no exception; returns the
    return value; panics with a helpful message otherwise.
  - `.expect_exception(self) -> dreamvm_error::Exception` -- asserts an
    exception was raised; returns the full `Exception` value (class,
    value, stacktrace shape).
  - `.expect_value(self, expected: Term)` -- assert helper for a known
    return value; panics with a diff if the result is `Err` or the
    value differs.

  A reduction-count assertion (`expect_reductions`) is not present;
  it lands with the reduction-count oracle in `dreamvm-interp`.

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
    `2432902008176640000`). Values outside `i64` parse as bignums.
  - **Floats**: decimal with a fractional part and optional exponent
    (`1.0`, `-3.14`, `1.5e3`). A bare integer followed by a `.` with no
    fractional digit stays an integer (the dot is left for the caller).
  - **Atoms**: bare identifiers (`foo`, `ok`, `true`) and single-quoted
    atoms (`'with spaces'`, `'it\'s'`, `'café'`). Single-quote escape
    `\'` supported; quoted-atom bodies are decoded as UTF-8. Bare atoms
    are ASCII only (`[a-z_][a-zA-Z0-9_@]*`), matching OTP's `~p`
    printer, which always quotes non-ASCII atoms.
  - **Lists**: `[1, 2, 3]`, `[]` (nil), nested.  Proper lists only
    (see Deferred: improper cons).
  - **Tuples**: `{ok, 42}`, `{}`, nested.
  - **Binaries**: `<<>>`, byte-integer segments `<<1, 2, 255>>`
    (`0..=255`), double-quoted string segments `<<"GET">>`, and mixes
    `<<"GET", 32>>`. String segments expand to their codepoints' UTF-8
    bytes, matching OTP's default utf8 source encoding (so `<<"é">>`
    parses to `<<195, 169>>`, not `<<233>>`). Bit-size segments
    (`<<X:4>>`) are unsupported -- DREAM has no bitstring `Repr` yet.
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
  `Display`, `Debug`, `Clone`, `PartialEq`, `Eq`, and
  `std::error::Error`.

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
  inspection, link / monitor assertion helpers. v0.6-IN. *Engineering
  reason:* process spawn and mailbox require the full process model and
  scheduler. The harness adds helpers once those crates are stable.

- **Improper cons in list notation.** `[H | T]` where `T` is not a
  list (e.g. `[1 | 2]`). v0.6-IN. *Engineering reason:* no BIF in the
  current oracle set returns an improper list; the `|` separator requires
  a look-ahead change in the list parser. Lands when the first oracle
  entry needs it.

- **Map notation.** `#{key => value}`. v0.6-IN. *Engineering reason:*
  map-returning BIFs are present but no oracle entry currently needs map
  notation. Notation lands when the first oracle entry needs it.
- **Cluster harness helpers.** Multi-node setup, cross-node call helpers,
  EPMD fixture support. v0.6-IN. *Engineering reason:* requires full
  distribution substrate (now landed); the harness helpers land with the
  cluster acceptance oracle pass.
- **Mode 3b property-differential support.** Predicate-based
  non-deterministic trace assertions (for concurrent / scheduler-dependent
  behaviour). v0.6-IN. *Engineering reason:* requires `ExecutionTrace`
  from the process model.
- **Higher-order BIF oracle-driver support** (C.2, post-v0.4 residual).
  v0.6-IN. The oracle test driver cannot dispatch through the
  `HO_BIF_REGISTRY`, so oracle entries for `maps:map/filter/fold/foreach`
  and the 16 HO BIFs are documentation-only (OTP-verified values recorded
  but no assertion runs). *Engineering reason:* extending the driver to
  thread a fun-value through HO dispatch is meaty oracle-infra work.
  Real coverage is missing until then.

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
- Parser handles integers (regression-safe), bignums, floats, atoms
  (bare and quoted), lists (proper), tuples, binaries, and
  `Pid(N)` / `Ref(N)` placeholders.
- Parser unit tests grew with the notation surface; the in-crate suite
  is the live source of truth for the count (`cargo test -p
  dreamvm-test-harness`).
- All v0.1 oracle integration tests (dreamvm-bif-erlang, dreamvm-interp)
  continue to pass unchanged.
- Deferred items (improper cons, map notation) scope-doc'd with concrete
  engineering reasons.
- Scope doc bumped to Milestone: v0.2 and `Status: ready`.

## Performance budget

- **`Harness::new`**: `Vm::new` plus loading the `otp/lists` and
  `otp/maps` fixture bytes (`Vm::load_bytes` on each: binary
  allocation and bytecode validation, no filesystem I/O -- the bytes
  are embedded by `dreamvm-test-fixtures`). The preload cost is paid
  once per harness construction.
- **`Harness::load_fixture`**: bounded by `Vm::load` (or
  `Vm::load_bytes` for `otp/*` names) plus the fixture lookup in
  `dreamvm-test-fixtures`. Not separately budgeted; fixture loading is
  per-test setup and expected to dominate test time only on very cold
  runs.
- **Per-test harness overhead** (wrapping `Vm::call`, constructing
  `CallResult`, running a `then_returns` assertion): negligible
  relative to the test body's actual work -- executing `.beam`
  bytecode -- which dominates.
- **`assert_matches_oracle`** (TOML parse + entry-by-entry diff):
  not on the hot path; runs once per test file. No budget constraint
  beyond "don't be embarrassing."

This crate is test-only; it carries no benchmark or timing self-test.
If harness overhead ever becomes suspect, profile through the
consuming crate's oracle test rather than a synthetic self-timer.

## Test strategy

- **Harness self-tests**: the harness wraps `Vm`; if `Vm`'s API
  changes shape, the harness tests catch it. Tests exercise each
  public method against a known-good fixture (`factorial.beam`).
- **Oracle TOML deserialization**: in-crate tests parse inline TOML
  strings into `OracleFile` and construct `OracleEntry` values
  directly, then drive `assert_matches_oracle` against real `Vm`
  execution (e.g. `factorial`, `exceptions` fixtures). End-to-end
  `load_oracle(...)` on a committed file path is exercised by the
  consuming crates' `tests/oracle.rs` (`dreamvm-interp`,
  `dreamvm-bif-erlang`, `dreamvm-sched`), which own the committed
  oracle files; the harness owns the parse/assert primitives, not the
  files.
- **Parser coverage**: each notation form (integers, bignums, floats,
  atoms bare/quoted/UTF-8, lists, tuples, binaries, `Pid`/`Ref`
  placeholders) has direct unit tests, including the error paths
  (unterminated, out-of-range byte, trailing input).
- **Property tests for `OracleEntry` round-trip**: not wired. No
  `proptest` dependency; the schema is small and the integration usage
  in the consuming crates catches shape regressions. Adding proptest
  pairs with a future schema expansion that introduces fields worth
  round-tripping.

## Runtime stance

Synchronous API. The harness exposes two call paths, both blocking:
`Harness::call` (wraps `Vm::call`) for straight-line bytecode, and
`Harness::run_scheduled` (wraps `Vm::run_scheduled`) for fixtures that
need the multi-process scheduler and a live mailbox. Neither is an
`async fn`; the harness itself pulls in no `tokio`/`async-std`. Per ADR
0002 the test tier is not constrained by the sans-io discipline; if a
future `Vm` gains async entry points, the harness may add `async`
helpers.

## Dependencies

Intra-workspace crates are declared as `path` deps; the rest come from
`{ workspace = true }`.

- `dreamvm` (path dep) -- the `Vm` type and `Term` type the harness
  wraps.
- `dreamvm-error` (path dep) -- `Exception`, `Class`.
- `dreamvm-interp` (path dep) -- `InterpError` (for `expect_exception`
  unwrapping).
- `dreamvm-term` (path dep) -- `AtomIndex`, `Pid`, `Ref`, `Repr` (for
  constructing `Term` values in the parser and tests).
- `dreamvm-test-fixtures` (path dep) -- fixture lookup and `.beam`
  binary access.
- `erly-symbols` (workspace dep) -- `erly_symbols::Atom` for
  constructing canonical atoms inside the term-notation parser's
  `make_atom_term` helper.
- `num-bigint` (workspace dep) -- parsing integer literals outside the
  `i64` range into `Term::bigint`.
- `serde` (workspace dep, `derive`) -- oracle struct deserialization.
- `toml` (workspace dep) -- oracle TOML file parsing.
- `thiserror` (workspace dep) -- `HarnessError` derive.
- `tracing` + `tracing-subscriber` (workspace deps) -- the
  `init_tracing` path that surfaces `DREAM_LOG`-gated trace events.

No production dependencies beyond those above; the crate is test-only
by design. `proptest` is not wired (see Test strategy); it lands when
the oracle schema has fields worth property-testing at scale.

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
