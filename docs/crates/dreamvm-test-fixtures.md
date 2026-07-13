# dreamvm-test-fixtures

Status: ready
Milestone: grown continuously v0.2-v0.6 as the test-fixture spine
Layer: exempt -- test infra (per ADR 0001)

## What this crate is

The committed fixture library for the DREAM test suite. Owns three
things: `.erl` source files (plus a small number of hand-written `.S`
BEAM-assembly sources) committed under `sources/` for human
readability and re-generation; compiled `.beam` outputs committed
under `fixtures/` for test stability between `cargo test` runs; and a
Rust loader API that returns fixture bytes or paths by name. The
corpus has grown well past the v0.1 starter set: it now embeds well
over a hundred flat fixtures (arithmetic, guards, exceptions, process
model, supervision, gen_statem, telemetry, TCP active-mode probes,
system-monitor probes, and more) plus a namespaced set of verbatim OTP
behaviour modules under `fixtures/otp/` (`gen_server`, `supervisor`,
`proc_lib`, `logger`, etc.).

The `cargo xtask gen-fixtures` subcommand recompiles every `.erl`
source in `sources/` against the mise-pinned OTP toolchain and writes
the results back to `fixtures/`, recording provenance in
`fixtures/.provenance.toml`. Both inputs and outputs travel together
in source control: the sources so the next reader can understand what
a fixture does, the binaries so tests never depend on a live OTP
installation to run.

## Scope

### Directory layout

- `crates/dreamvm-test-fixtures/sources/` -- `.erl` source files, each
  a complete compilable module, plus a small number of hand-written
  `.S` BEAM-assembly sources for opcodes the compiler will not emit
  directly. Committed. (`.ex` / `.gleam` sources are reserved
  extensions the toolchain recognises but ships none of yet -- see
  Deferred.)
- `crates/dreamvm-test-fixtures/fixtures/` -- `.beam` outputs compiled
  from `sources/` via `cargo xtask gen-fixtures`. Committed alongside
  `fixtures/.provenance.toml`. The `fixtures/otp/` subdirectory holds
  verbatim copies of OTP behaviour modules from the pinned OTP
  installation (not compiled from local sources).
- `crates/dreamvm-test-fixtures/src/lib.rs` -- the Rust loader API
  (five public functions; see below).

### v0.1 fixture set

Five `.erl` sources, each a complete Erlang module:

- `factorial.erl` -- defines `fact/1`; the headline v0.1 success
  criterion (`fact(20)` must produce `2432902008176640000`).
- `arith.erl` -- basic arithmetic: `+`, `-`, `*`, `div`, `rem` with
  edge cases (zero divisor, negative operands, i64 boundary values).
- `compare.erl` -- comparison operators: `==`, `=:=`, `<`, `>`,
  `=<`, `>=` exercised across integer, float, and atom operands.
- `guards.erl` -- type-test guards: `is_integer/1`, `is_atom/1`.
- `exceptions.erl` -- exception paths: calls `erlang:error/1`,
  `erlang:throw/1`, `erlang:exit/1`; one clause per exception class.

All five `.beam` outputs are committed under `fixtures/`.

### v0.2 fixture additions

- `ring.erl` -- `ring:start(N, K)` spawns N processes in a ring and
  sends a token around K times; exercises spawn + send + selective
  receive end-to-end. Added at C1 alongside the scheduled integration.
  ring.beam runs via the scheduler; final hop-count correctness is a
  v0.3 D1 item (see `dreamvm` and `dreamvm-cli` scope docs).

### Loader API (`src/lib.rs`)

```rust
/// Returns the compiled .beam bytes for the named fixture.
/// Bytes are embedded at compile time via `include_bytes!`.
/// Accepts both flat names (`"factorial"`) and OTP-namespaced names
/// (`"otp/gen_server"`). Panics on unknown name -- this is test-only
/// infrastructure; a structured error type is not warranted.
pub fn fixture_bytes(name: &str) -> &'static [u8];

/// Returns the on-disk path to the named fixture's .beam file.
/// O(1): joins `CARGO_MANIFEST_DIR` with `fixtures/<name>.beam`. No
/// filesystem access. Flat names only -- panics on OTP-namespaced
/// names (`otp/...`); load those via `fixture_bytes` instead.
pub fn fixture_path(name: &str) -> PathBuf;

/// Returns all flat fixture names in deterministic (sorted) order.
/// Includes the `otp/<mod>` namespaced names as well.
pub fn list_fixtures() -> &'static [&'static str];

/// Returns the .beam bytes for an OTP behaviour module by bare name
/// (`"gen_server"`, not `"otp/gen_server"`). Returns `None` for an
/// unknown name rather than panicking, so callers can enumerate.
pub fn otp_fixture_bytes(name: &str) -> Option<&'static [u8]>;

/// Returns the bare names of all OTP behaviour fixtures, sorted.
pub fn list_otp_fixtures() -> &'static [&'static str];
```

Flat fixture names are the stem of the source file without extension
(e.g. `"factorial"`, `"arith"`). OTP behaviour modules are addressed
as `"otp/<mod>"` through `fixture_bytes` / `list_fixtures`, or by bare
`<mod>` through `otp_fixture_bytes` / `list_otp_fixtures`.

### xtask `gen-fixtures` subcommand

Lives in `crates/xtask/src/main.rs`. Invoked as
`cargo xtask gen-fixtures`.

Behaviour:

- Walks `crates/dreamvm-test-fixtures/sources/` (and the sibling
  fixture locations under other crates that the task knows about).
- For each `.erl`: runs the mise-pinned `erlc` with `+deterministic`, after
  removing Erlang compiler flags inherited from the developer's environment.
- `.S` (hand-written BEAM assembly) sources are not recompiled here.
  Their `.beam` is committed prebuilt, but they carry provenance
  so an edit to a `.S` source is still caught by the freshness gate.
- `.ex` / `.gleam` sources are recognised but skipped with a warning;
  no Elixir or Gleam compilation path is wired yet (see Deferred).
- Requires `mise` on `PATH` and fails immediately if it is absent.
  Every compile runs through `mise exec`, which activates the pinned
  toolchain; the task does not independently assert the active OTP
  version equals the `mise.toml` pin (the pinned version is read and
  recorded into provenance, and `verify-otp-fixtures` is the gate that
  catches OTP drift on the committed `otp/` copies).
- After successful compilation it writes `fixtures/.provenance.toml`.
  Provenance carries the pinned OTP version, a generation timestamp,
  the compile-pipeline fingerprint, the `git` HEAD, and a `[sources]` table of
  per-source SHA-256 hashes. `check-fixture-provenance` catches a source edit
  that has not gone through fixture generation. Hash-only refresh refuses
  changes to an existing Erlang source; it is reserved for new precompiled
  fixtures and fixtures built by the assembly/escript recipes.

```toml
# Generated by: cargo xtask gen-fixtures
# Do not hand-edit. Regenerate via the same command.

otp_version      = "29.0.1"
compile_pipeline = "erlc-opts=[+deterministic];scrub-env=[ERL_AFLAGS,ERL_FLAGS,ERLC_EMULATOR]"
generated_at     = "2026-06-11T01:15:08Z"
git_commit       = "abc1234..."

[sources]
arith = "d29cc628..."                    # sha256 of sources/arith.erl
# ... one entry per provenance-bearing source
```

Running `gen-fixtures` twice with the same sources and toolchain produces
bit-identical `.beam` outputs. The task skips compilation when the source
hashes, OTP version, and pipeline fingerprint are unchanged; pass `--force`
to rebuild everything. `cargo xtask verify-fixtures-deep` performs the same
compilation in temporary directories and reports the committed and generated
SHA-256 values for any mismatch. Optional fixture stems make a focused check
quick; an unfiltered run checks the complete Erlang corpus.

## Out of scope

### Out of domain

- **Oracle files.** Differential oracle files live alongside the
  consuming crate's tests (`crates/dreamvm-bif-erlang/tests/oracles/`,
  `crates/dreamvm-interp/tests/oracles/`, etc.), not here. This crate
  owns the `.beam` inputs; the oracle that records what C BEAM does
  with those inputs belongs to the crate asserting behavioural
  equivalence.
- **Fixture compilation logic.** Compilation is delegated entirely to
  the upstream toolchain via `mise exec` (`erlc` today; `elixirc` /
  `gleam` if those source paths are ever wired). DREAM does not
  reimplement any compiler; the xtask subcommand is a thin shell
  driver, not a compiler facade.
- **The differential test harness.** BDD-style helpers (the `Harness`
  driver, `assert_matches_oracle`, scheduled-run support) and the
  oracle-comparison infrastructure live in `dreamvm-test-harness`.
  This crate is the fixture store; the harness is the test driver.

### Deferred (with engineering reason)

- **`.ex` and `.gleam` fixtures.** Both extensions are reserved: the
  `gen-fixtures` task recognises them but ships no compilation path,
  and `sources/` contains no `.ex` or `.gleam` files. *Engineering
  reason:* Gleam BIF coverage is v0.6-IN per the BEAM-compat tree (the
  compatibility-binary tree includes Gleam); a Gleam fixture lands
  when a Gleam-specific code path forces a differential oracle entry.
  Elixir/Phoenix acceptance has been driven through the `dreamvm-
  acceptance` flow against an external Phoenix project rather than
  committed `Elixir.*.beam` fixtures in this crate.
- **Fuzz-generated fixtures.** Programmatically generated `.beam`
  files targeting edge cases in the loader / disassembler. *Engineering
  reason:* fuzz infrastructure (`cargo-fuzz` / `libfuzzer` setup) is
  not yet wired; the hand-curated corpus covers the instruction surface
  the interpreter exercises today. Fuzz-generated fixtures land when
  the fuzz harness does.

## Definition of done

- Each fixture has a committed source under `sources/` (`.erl`, or
  `.S` for the hand-written assembly fixtures) and a committed `.beam`
  under `fixtures/` (or `fixtures/otp/` for the verbatim OTP modules).
- `fixtures/.provenance.toml` committed, carrying the `mise.toml` OTP
  pin plus a `[sources]` SHA-256 table; `check-fixture-provenance`
  passes (no stale `.beam`).
- Loader API (`fixture_bytes`, `fixture_path`, `list_fixtures`,
  `otp_fixture_bytes`, `list_otp_fixtures`) public and doc-commented.
- `cargo xtask gen-fixtures` recompiles every `.erl` fixture cleanly
  and is idempotent (two successive runs produce identical `.beam`
  bytes; the provenance hashes are unchanged).
- `cargo xtask verify-fixtures-deep` confirms that the committed Erlang
  fixtures byte-match a clean compilation through the recorded pipeline.
- Crate-internal tests: every name returned by `list_fixtures()`
  resolves without panic via `fixture_bytes` (non-empty, BEAM magic),
  flat names resolve on disk via `fixture_path`, and every name
  reachable through `fixture_bytes` is in the registry (no orphaned
  fixture escapes coverage).
- Integration test (in `dreamvm-loader`): the registry-completeness
  gate parses every fixture from `fixture_bytes` and asserts the
  module count equals `list_fixtures().len()` (distinct module names).
- Scope doc kept current with the shipped surface per ADR 0005.

## Performance budget

- `fixture_bytes`: O(1). Bytes are embedded via `include_bytes!` at
  compile time; the call is a bounds-checked table lookup plus a
  pointer return. No I/O at runtime.
- `fixture_path`: O(1) in fixture count. Joins the `CARGO_MANIFEST_DIR`
  constant with `fixtures/<name>.beam`; one heap allocation for the
  formatted path string, no filesystem access.
- `list_fixtures` / `list_otp_fixtures`: O(1). Each returns a
  reference to a `&'static` slice of string literals.
- `gen-fixtures` whole run: dominated by `erlc` startup latency times
  the number of `.erl` sources (the compiles run sequentially). The
  corpus has grown well past five fixtures, so the run is no longer a
  sub-30-second operation; it is a developer-invoked regeneration
  task, not a per-`cargo test` cost.

No benchmark harness is needed for the loader API; the O(1) claims
follow from the `include_bytes!` / static-slice implementation and
are verified by inspection. If a future fixture set grows large
enough to affect compile times meaningfully, switch to out-of-band
loading and remove the `include_bytes!` approach -- that is the
signal to revisit.

## Test strategy

- **Crate-internal unit tests**: verify loader API correctness. Every
  name in `list_fixtures()` resolves via `fixture_bytes` (non-empty,
  BEAM magic, no panic); every flat (non-`otp/`) name resolves on disk
  via `fixture_path`, and every OTP-namespaced name resolves to a file
  under `fixtures/otp/`. A registration test asserts every fixture
  reachable through `fixture_bytes` is listed (no orphaned fixture
  escapes coverage). These tests are fast and have no external
  dependencies.
- **Integration consumers**: `dreamvm-loader`, `dreamvm-interp`,
  `dreamvm-bif-erlang`, and `dreamvm-host-runtime` use these fixtures as
  real-input sources. The host runtime's process-home coverage uses the
  committed `global` and `fiber_via_registry` callbacks. Its Node eval,
  import, and native get-state tests use committed probes for the same reason.
  Consumer tests provide the functional validation; this crate's tests only
  verify the loader API surface.
- **No differential oracle here.** This crate is infrastructure; it
  has no BEAM-observable behaviour to pin. The oracle discipline (per
  ADR 0008) applies to the consuming crates, not the fixture store.

## Runtime stance

Sans-io. The crate has no runtime: it is a compile-time-embedded
byte store plus a handful of trivial accessor functions. No `tokio`,
`async-std`, or I/O dependencies. Per ADR 0002, the sans-io
discipline is primarily about runtime tier; this crate has no
runtime tier at all. The `gen-fixtures` xtask lives in
`crates/xtask/` and is a build-time tool, not part of this crate's
compiled output.

## Dependencies

- No dependencies at all. The manifest's `[dependencies]` table is
  empty; the crate sits at the base of the test-infra graph and
  validates embedded bytes with an inline BEAM-magic check rather than
  pulling in a parser.
- The xtask `gen-fixtures` consumer (in `crates/xtask/`) uses
  `std::process::Command` to drive `mise exec`; no additional
  crate-level dependencies are introduced here.

## Open questions

- **Should `fixture_bytes` panic or return `Option<&'static [u8]>`?**
  Panicking is intentional for test-only infrastructure: an unknown
  fixture name in a test is a test author error, not a recoverable
  condition. If a consuming crate ever needs a non-panicking variant,
  add `try_fixture_bytes` alongside without changing the panicking
  default.
- **Idempotence tolerance for `.provenance.toml`.** The `generated_at`
  field differs if provenance is regenerated on two different days.
  This is acceptable: the idempotence guarantee is on the `.beam`
  bytes and the `[sources]` hashes, not the timestamp.
- **Binary size at compile time.** The corpus is now well into the
  hundreds of `include_bytes!`-embedded `.beam` files. This has not
  yet been a measurable compile-time problem, but the original
  ~5 MB switch-to-filesystem-loading trigger still stands: track
  total embedded size and revisit if it crosses that bound.
