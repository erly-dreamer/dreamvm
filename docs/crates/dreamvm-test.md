# dreamvm-test

Status: ready
Milestone: v0.7 origin (NIF track pre-work -- the out-of-tree native test
story); v0.8 B5 grew the codec + attribute surface (`load_beam`, `decode`,
`boot_test`, `#[dreamvm_test::test]`, `replay`)
Layer: exempt -- test-facade infra (per ADR 0001, same stance as
`dreamvm-test-harness` / `dreamvm-acceptance`)

## Stability tier

This is a NEW PUBLIC SURFACE. Every public item added by v0.8 B5 is marked
**experimental (E3b tier)** in its doc comment -- the convention E3b will
formalize in the surface-inventory registry. Consumers must expect the
experimental items to move pre-1.0.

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
  **`Vm::load_beam(bytes) -> Result<(), TestVmError>`** -- load a
  `.beam` from a filesystem path or an in-memory image. Thin pass-throughs
  to the wrapped `dreamvm::Vm`. `load_beam` (renamed from `load_bytes` in
  B5 to match 07-assembly.md) accepts an ordinary module OR a NIF wrapper
  module, so Tier-0 interception is testable end to end.

- **`Vm::decode::<T>(term) -> Result<T, TestVmError>`** (experimental) --
  decode a `Term` into a Rust value through the shipped `dreamvm-nif`
  codec (`FromTerm`). A thin convenience over `FromTerm::from_term`,
  surfaced on the VM so a consumer depends only on `dreamvm-test` for the
  full round trip (`let p: Point = vm.decode(&vm.call(..)?)?;`). It is the
  SAME conversion a native `#[bif]` / typed-import body uses -- a test
  decodes a VM-produced term exactly as production native code would.
  Renamed-nothing; new in B5, over the CURRENT shipped codec traits (B1
  later renames `FromTerm`/`IntoTerm` to `Decode`/`Encode`, at which point
  this follows).

- **`Vm::boot_test(f) -> R`** (experimental) -- boot a headless VM, hand it
  to `f: FnOnce(&mut Vm) -> R`, return `f`'s result. The expansion target
  of the `#[dreamvm_test::test]` attribute; the VM is `Vm::headless()`
  (no OTP).

- **`#[dreamvm_test::test]`** (experimental) -- the `tokio::test`-feel
  attribute (owned by the `dreamvm-test-macro` proc-macro crate,
  re-exported here as `dreamvm_test::test`). `#[dreamvm_test::test] fn
  t(vm: &mut Vm) { .. }` expands to a plain `#[test]` wrapping
  `Vm::boot_test(|vm| { .. })`, killing the per-test `Vm::headless()`
  boilerplate. See `docs/crates/dreamvm-test-macro.md` for the naming
  reconciliation (`dreamvm::test`/`&Vm` in the doc sketch -> the shipped
  `dreamvm_test::test`/`&mut Vm`).

- **`Vm::call(module, function, args: &[Term]) -> Result<Term, TestVmError>`**
  -- apply an exported MFA with `Term` arguments, drive it to completion,
  and return the result term. Delegates to `dreamvm::Vm::run_scheduled`:
  the scheduler path handles both straight-line functions (e.g.
  `factorial:fact/1`) and process-bearing ones (`spawn`/`send`/`receive`),
  and -- crucially for `_with_otp` mode -- it is the path that lazy-loads
  cross-module callees from the configured code path. (The synchronous
  single-process `dreamvm::Vm::call` does not lazy-load, so it is not the
  facade's execution path.)

- **`pub fn replay(vm, module, function, oracle_path) -> Result<(), TestVmError>`**
  (experimental; renamed from `replay_oracle` in B5 to match
  07-assembly.md) -- replay a committed differential-oracle file (the
  ADR 0008 `OracleFile` TOML format: a `[provenance]` block plus
  `[[entries]]` each carrying `args` + an `expected_value` or
  `expected_exception`) against a running `Vm`, asserting term-for-term.
  Every entry's `args` are parsed with the harness's `parse_term_notation`,
  applied via `module:function`, and checked with the harness's
  `assert_matches_oracle`. `Result` reports *setup* failures (file IO,
  TOML parse, an unparseable arg); an actual value/class **mismatch panics
  with the harness's diff-shaped message**, matching the assertion contract
  every in-tree oracle test relies on.

  **Spec-vs-tree note:** 07-assembly.md spells this `replay(vm, oracle.toml)`
  (2 args). The committed `OracleFile` format carries neither the module nor
  the function -- not in `[provenance]`, not per entry -- so the MFA MUST be
  supplied by the caller. Honoring the 2-arg form needs the harness format to
  grow module/function fields, which is a `dreamvm-test-harness` change, out
  of B5's facade scope. Richer per-entry-`function` oracles (e.g. `lists`)
  are likewise a crate-local extension out of this helper's scope.

- **`pub use dreamvm::{Term, VmError}`** -- the term and error types a
  consumer needs to build arguments and inspect results, re-exported so
  an out-of-tree crate depends only on `dreamvm-test`.

- **`pub use dreamvm_nif::{FromTerm, IntoTerm}`** -- the shipped codec
  traits, re-exported so a consumer builds args (`IntoTerm`) and decodes
  results (`FromTerm` / `Vm::decode`) depending only on `dreamvm-test`.

- **`pub use dreamvm_test_macro::test`** -- the `#[dreamvm_test::test]`
  attribute (above).

- **`pub enum TestVmError`** -- the facade's error type: `Vm(VmError)`,
  `Decode(String)` (a `FromTerm` shape mismatch from `Vm::decode`),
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

### Deferred (with engineering reason) -- the v0.8 B5 STOP

07-assembly.md's facade sketch is richer than what B5 shipped. The gap is not
laziness: the whole persistent-VM half of the sketch needs a seam the shipped
`dreamvm::Vm` does NOT expose, and one piece is an explicit cross-cutting STOP.
Recorded here so the next increment picks it up deliberately, not by surprise.

- **The persistent-VM / test-process cluster: LANDED (v0.8 C3, `live.rs` --
  `LiveVm`).** The B5 STOP was "the shipped `dreamvm::Vm` exposes no
  persistent-scheduler handle / mailbox reader / kill entry point." C3 built
  that seam (`dreamvm::Vm::build_persistent_scheduler` L7 +
  `dreamvm_host_runtime::HeadlessVm` L8), so the cluster lands on it:
  - `LiveVm::start(dreamvm::Vm)` boots a persistent `HeadlessVm` and installs a
    native message-SINK `RustProcess` under a well-known name; every term the
    sink receives is detached off-heap and forwarded to a channel the facade
    drains -- turning the off-thread mailbox read into a plain channel receive
    (no reaching into `ProcessTable` off-thread).
  - `assert_received::<T>()` / `try_received::<T>()` / `assert_no_message()`
    read the sink; `sink()` is the name a test sends to
    (`node.send(vm.sink(), &msg)`); `drain()` is the bounded quiescence wait;
    `kill(pid)` routes a `HostOp::TerminateLocal` onto the live scheduler.
  - Tests (`tests/live_facade.rs`, real running scheduler): a `Node::send`
    round-trips to `assert_received`; a killed process's name no longer
    resolves so a further send is not delivered. The tests are synchronous and
    drive the async `send` through a local `block_on` -- `LiveVm::start` consumes
    a `dreamvm::Vm`, whose `current_thread` runtime must not drop inside an async
    context.

- **The virtual clock (`Vm::advance_ms`).** *Engineering reason:* the explicit
  cross-cutting STOP. Deterministic `advance_ms` needs the scheduler to read an
  INJECTED time source instead of the global monotonic clock. Today
  `dreamvm_timer::now_ms()` is a process-global `OnceLock<Instant>` epoch read
  ambiently at 15+ sites across `dreamvm-sched` / `dreamvm-process` /
  `dreamvm-interp`; there is no injection seam. A new clock trait / injected
  time source at the scheduler boundary is exactly the sim-determinism seam
  03-env-and-suspend.md frames as "time-warp-correct now and sim-mockable
  LATER" and 00-vision.md's horizon chapter owns. It is not a facade decision;
  reported to the orchestrator for adjudication (see the B5 report).

- **`call_typed::<R: Request>` + `stub_server::<R>`.** *Engineering reason:*
  both need C2's `Request` trait, which does not exist yet. A costume trait
  now would be worse than the seam. Left as a commented reservation; lands with
  C2.

- **The `Peer` multi-node API.** *Engineering reason:* it boots a second node
  and forwards I/O; it has no consumer until the first cross-node test
  (F1 / C6-distribution). Lands with that consumer.

- **The incident-bundle-on-failure.** *Engineering reason:* E3's crashdump
  enrichment owns the bundle. B5 wires nothing new here; the shipped panic-log
  capture already fires. Lands with E3.

- **A `trybuild` ui-test suite for `#[dreamvm_test::test]`'s diagnostics.**
  See `docs/crates/dreamvm-test-macro.md`.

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
- `dreamvm-nif` (path) -- the shipped codec (`FromTerm`/`IntoTerm`), for
  `Vm::decode` and the re-export. Promoted from a dev-dependency to a normal
  dependency in B5 (the re-export is public surface, not test-only).
- `dreamvm-test-macro` (path) -- the `#[dreamvm_test::test]` attribute,
  re-exported as `dreamvm_test::test`.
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

1. **Headless call of a real committed fixture** -- load the committed
   `factorial.beam` bytes, call `factorial:fact/1`, assert the value. Real
   bytecode, no mocks (ADR 0008 spine). Written with `#[dreamvm_test::test]`
   -- the dogfood that proves the attribute drops the `Vm::headless()` line.
1b. **`decode` round trip** -- also `#[dreamvm_test::test]`: call
   `factorial:fact/1` and `vm.decode::<i64>` the result, exercising the
   shipped `FromTerm` codec end to end (the round trip a typed import runs).
2. **Oracle replay** -- boot headless, load the same fixture, and
   `replay` a small committed oracle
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
  `load_beam`, `call` implemented as thin delegations to `dreamvm::Vm`;
  `decode` / `boot_test` / `#[dreamvm_test::test]` added in B5 over the
  shipped codec + a proc-macro home, marked experimental.
- `replay` reuses the harness parser + `assert_matches_oracle`;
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
