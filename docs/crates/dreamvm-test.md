# dreamvm-test

Status: ready
Milestone: v0.7 (NIF track pre-work -- the out-of-tree native test story)
Layer: exempt -- test-facade infra (per ADR 0001, same stance as
`dreamvm-test-harness` / `dreamvm-acceptance`)

## What this crate is

The public embedded-VM facade: a small, honest surface a crate *outside*
this workspace can add to its own `[dev-dependencies]` to boot a headless
DREAM VM inside its tests, apply an MFA, and replay a committed
differential oracle against the result. It is the out-of-tree test story
for native crates -- it lands ahead of the NIF track so the first NIF
consumer (and any first-party native surface) has a dogfooded way to
exercise real bytecode against a real VM without wiring up the CLI, a
daemon, or a distribution stack.

It is a thin wrapper. Every execution path delegates to the existing
`dreamvm::Vm` machinery (`Vm::new`, `configure_code_path`,
`run_scheduled`, `load`/`load_bytes`); the oracle-replay helper reuses
`dreamvm-test-harness`'s committed-TOML parser and assertion primitives
verbatim. This crate invents no new execution path and no second copy of
the oracle format -- it is composition, not reimplementation.

## Scope

- **`pub struct Vm`** -- the facade. Wraps a `dreamvm::Vm` and nothing
  else. Constructed in one of two modes:

  - **`Vm::headless() -> Vm`** -- a booted, minimal VM. Delegates to
    `dreamvm::Vm::new()`: an empty module registry, the standard BIF
    inventory, no shell, no distribution, no code path. **No OTP is
    loaded and none is resolvable**, so a `gen_server` / `lists:*` /
    `proc_lib` call `undef`s. This is the right mode for testing a
    self-contained module (or a native/NIF surface) whose bytecode does
    not reach into OTP.

  - **`Vm::headless_with_otp() -> Result<Vm, TestVmError>`** -- the same
    minimal VM, plus an OTP code path so standard-library and OTP
    behaviour modules (`lists`, `maps`, `gen_server`, `proc_lib`, ...)
    lazy-load on first cross-module reference. The OTP root is resolved
    in precedence order: (1) the `DREAM_OTP_ROOT` environment variable
    (an on-disk OTP install), (2) otherwise the `erl` on `PATH` is asked
    for `code:root_dir()`. Returns `TestVmError::NoOtpRoot` when neither
    resolves, so a consumer without an OTP toolchain can self-skip its
    OTP-dependent tests cleanly rather than fail opaquely.

  - **`Vm::with_otp_root(root) -> Result<Vm, TestVmError>`** -- the
    explicit form: point the code path at a named OTP root's
    `lib/*/ebin` set, skipping discovery. Returns
    `TestVmError::EmptyOtpRoot` when the root has no `lib/*/ebin`
    directories. `headless_with_otp` is this composed with discovery.

  The `_with_otp` contract is deliberately narrow: it makes OTP
  *modules* resolvable via the scheduler's lazy-load hook. It does **not**
  boot the application controller, the kernel supervision tree, or a
  `.boot` script -- a consumer that needs a *running* `gen_server` starts
  it inside its own test process. This is the honest floor that covers
  "my module calls `lists:foldl/3`" without dragging in a full node boot.

- **`Vm::load(path) -> Result<(), TestVmError>`** /
  **`Vm::load_bytes(bytes) -> Result<(), TestVmError>`** -- load a
  `.beam` from a filesystem path or an in-memory image. Thin pass-throughs
  to the wrapped `dreamvm::Vm`.

- **`Vm::call(module, function, args: &[Term]) -> Result<Term, TestVmError>`**
  -- apply an exported MFA with `Term` arguments, drive it to completion,
  and return the result term. Delegates to `dreamvm::Vm::run_scheduled`:
  the scheduler path handles both straight-line functions (e.g.
  `factorial:fact/1`) and process-bearing ones (`spawn`/`send`/`receive`),
  and -- crucially for `_with_otp` mode -- it is the path that lazy-loads
  cross-module callees from the configured code path. (The synchronous
  single-process `dreamvm::Vm::call` does not lazy-load, so it is not the
  facade's execution path.)

- **`pub fn replay_oracle(vm, module, function, oracle_path) -> Result<(), TestVmError>`**
  -- replay a committed differential-oracle file (the ADR 0008
  `OracleFile` TOML format: a `[provenance]` block plus `[[entries]]`
  each carrying `args` + an `expected_value` or `expected_exception`)
  against a running `Vm`, asserting term-for-term. Every entry's `args`
  are parsed with the harness's `parse_term_notation`, applied via
  `module:function`, and checked with the harness's `assert_matches_oracle`.
  `Result` reports *setup* failures (file IO, TOML parse, an unparseable
  arg); an actual value/class **mismatch panics with the harness's
  diff-shaped message**, matching the assertion contract every in-tree
  oracle test relies on. The `module` + `function` are supplied by the
  caller because the base `OracleFile` format pins one function per file
  (the factorial-shaped oracle); richer per-entry-`function` oracles
  (e.g. `lists`) are a crate-local extension of the format and out of
  this helper's v1 scope.

- **`pub use dreamvm::{Term, VmError}`** -- the term and error types a
  consumer needs to build arguments and inspect results, re-exported so
  an out-of-tree crate depends only on `dreamvm-test`.

- **`pub enum TestVmError`** -- the facade's error type: `Vm(VmError)`,
  `NoOtpRoot`, `EmptyOtpRoot(PathBuf)`, and the oracle setup-error
  variants (`OracleIo`, `OracleParse`, `OracleArg`). Implements
  `std::error::Error` via `thiserror`.

## Out of scope

### Out of domain

- **Fixture generation / `.beam` compilation.** That is
  `cargo xtask gen-fixtures` against the pinned OTP. This crate only
  *loads* already-committed `.beam` bytes.
- **Oracle file generation.** The committed TOML oracles are produced by
  the `cargo xtask gen-*-oracle` subcommands driving real OTP. This crate
  *replays* them; it does not shell out to `erl` to author them.
- **The differential-oracle format and its parser.** Owned by
  `dreamvm-test-harness` (`OracleFile`, `parse_term_notation`,
  `assert_matches_oracle`). This crate reuses those primitives; it does
  not fork them. If the format grows, it grows there.
- **Cluster / daemon / multi-node harness.** That is `dreamvm-acceptance`
  (OS-process cluster over TLS dist) and `dreamvm-test-epmd`. The facade
  is single-VM, in-process, no sockets.
- **Perf rigs / benchmarks.** The criterion benches live in `dreamvm`
  and `dreamvm-bench`; the perf program lives in `docs/perf/`.

### Deferred (with engineering reason)

- **Per-entry-`function` oracle replay.** The richer oracle shape (a
  `function` field per entry, as `dreamvm-bif-lists` uses) is a
  crate-local extension of the base `OracleFile`. *Engineering reason:*
  the base format is the documented shared surface; extending the facade
  helper to the richer shape means either promoting that shape into the
  harness (a harness change, not a facade one) or duplicating a parser
  here (forbidden). Lands when the harness promotes the extended shape to
  its shared surface.
- **A running-OTP boot mode.** `headless_with_otp` makes OTP modules
  *resolvable* but does not boot the application controller / kernel
  supervision tree. *Engineering reason:* the full boot path lives in
  `dreamvm-cli`'s daemon command (layer 9, binary). Exposing a reusable
  in-process "boot the kernel" entry point is a `dreamvm`-crate concern;
  when that lands, the facade gains a `headless_booted()` mode that
  composes it. Until then the honest floor is module-resolution, and a
  consumer starts the servers it needs itself.
- **A single-process (`Vm::call`) execution mode.** The facade drives
  everything through the scheduler path. *Engineering reason:* the
  scheduler path is a strict superset (it also runs straight-line
  functions) and is the only one that lazy-loads OTP; a second call
  method would be a costume with no distinct consumer at v1.

## Layer placement

Exempt from the runtime layer graph, alongside `dreamvm-test-harness`,
`dreamvm-test-fixtures`, `dreamvm-test-epmd`, and `dreamvm-acceptance`
(ADR 0001). It is registered in the `layer_excluded_crates` set in
`crates/xtask/src/main.rs`. Rationale: it links no runtime crate into a
shipped artifact -- within this workspace it is consumed only by its own
integration tests, and out-of-tree it is a `[dev-dependencies]` entry.
Its own dependencies (`dreamvm`, `dreamvm-code-server` at layer 7;
`dreamvm-test-harness` exempt) all sit at or below the top runtime tier,
so it introduces no upward edge even though the layer check skips it.

## Dependencies

- `dreamvm` (path) -- the wrapped `Vm`, `Term`, `VmError`.
- `dreamvm-code-server` (path) -- `CodePath` / `CodePathSources` for the
  OTP code-path assembly (`lib/*/ebin` expansion via the ERL_LIBS rule).
- `dreamvm-test-harness` (path) -- the committed-oracle parser and
  assertion primitives (`load_oracle`, `parse_term_notation`,
  `assert_matches_oracle`, `OracleFile`, `CallResult`). Single source of
  truth for the oracle format; never forked here.
- `thiserror` (workspace) -- `TestVmError` derive.
- `dreamvm-test-fixtures` (path, dev-dependency) -- committed `.beam`
  bytes for the crate's own integration tests (`factorial`).

Note: depending on `dreamvm-test-harness` pulls its `dreamvm-test-fixtures`
dependency (the committed fixture set) into the graph transitively. That
is the cost of reuse-not-duplicate for the oracle parser at v1; splitting
the parser/format into a tiny leaf crate so the facade need not drag the
fixture set is a documented follow-on (see Open questions).

## Test strategy

The crate's own integration test (`tests/embedded_vm.rs`) is written as
the story a third-party native-crate author reads top to bottom:

1. **Headless call of a real committed fixture** -- boot `Vm::headless()`,
   load the committed `factorial.beam` bytes, call `factorial:fact/1`,
   assert the value. Real bytecode, no mocks (ADR 0008 spine).
2. **Oracle replay** -- boot headless, load the same fixture, and
   `replay_oracle` a small committed oracle
   (`tests/oracles/factorial_oracle.toml`, the base `OracleFile` shape)
   through the harness's parser/assertion path, proving the reuse wiring.
3. **`headless_with_otp` lazy-load** -- resolve the OTP code path, load a
   committed fixture (`sieve`) whose body calls an OTP callee
   (`lists:seq/2`), and assert `sieve:run/1`'s result. This is the
   realistic shape: the *entry* module is one you loaded; its cross-module
   OTP callee lazy-loads on first reference (the entry module itself is not
   lazy-loaded -- `run_scheduled` requires it present). Self-skips cleanly
   when no OTP toolchain is present (`TestVmError::NoOtpRoot`).

The fixture is reused from `dreamvm-test-fixtures`; no new `.beam` is
added. The oracle file is the base (single-function) `OracleFile` shape;
its values are the deterministic factorial sequence (pure integer
arithmetic -- `fact/1` has no OTP-state dependency), matching the values
the harness's own in-crate oracle test already pins, and it exists to
exercise the replay wiring, not to prove a stateful surface.

## Runtime stance

Synchronous, blocking API. No `async fn`. The wrapped `dreamvm::Vm` owns
a current-thread tokio runtime internally for async BIFs; the facade adds
no runtime of its own. Per ADR 0002 the test tier is not bound by the
sans-io discipline.

## Definition of done (v1)

- `Vm`, `TestVmError` public and documented with rustdoc (this crate is
  its own documentation for out-of-tree users).
- `Vm::headless`, `headless_with_otp`, `with_otp_root`, `load`,
  `load_bytes`, `call` implemented as thin delegations to `dreamvm::Vm`.
- `replay_oracle` reuses the harness parser + `assert_matches_oracle`;
  no oracle-format code is duplicated.
- Registered in `layer_excluded_crates`; `cargo xtask check-layers`
  passes; the "every crate mapped or excluded" coverage test passes.
- Integration test boots headless, calls a committed real fixture, and
  replays a committed oracle; green under the default feature set.
- Scope doc (this file) lands in the same commit as the crate.

## Open questions

- **Split the oracle parser into a leaf crate.** Depending on
  `dreamvm-test-harness` drags the full committed fixture set into any
  out-of-tree consumer's graph. Extracting `parse_term_notation` +
  `OracleFile` + `assert_matches_oracle` into a tiny
  `dreamvm-oracle-format` leaf that both the harness and this facade
  depend on would keep the single source of truth while dropping the
  fixture weight. Deferred: it is a harness refactor, and v1 favours
  reuse-in-place over a new crate.
- **A `headless_booted()` mode.** Once an in-process "boot the OTP kernel
  + application controller" entry point exists on `dreamvm::Vm` (today it
  lives only in the CLI daemon path), the facade should expose it so
  consumers can test against running OTP servers. Blocked on that
  `dreamvm`-crate seam, not on this facade.
