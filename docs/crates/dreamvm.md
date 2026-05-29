# dreamvm

Status: ready
Milestone: v0.2 (scheduled integration at C1; Vm::run_scheduled replaces synchronous call path)
Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The top-level embeddable VM facade. Provides a unified, non-generic
public API -- `Vm::new()`, `vm.load(path)`, `vm.call(module, fun,
args)` -- that wires together `dreamvm-loader`, `dreamvm-interp`,
`dreamvm-bif-erlang`, and `dreamvm-term` into a single usable handle.
v0.1 is deliberately minimal: one process per call, synchronous
execution on the calling thread, no scheduler. The non-generic surface
is a forward-compat commitment: per-pool and per-policy machinery
(v0.2+ `Vm::spawn`, opaque `ProcessHandle`, multi-pool enum dispatch)
lives entirely behind the `Vm` handle; v0.1 consumers are not
exposed to it and will not need to change as those internals grow.

## Scope

- **`pub struct Vm`** -- the top-level VM handle. Non-generic at the
  public API surface. Owns the module registry, atom table, and BIF
  inventory. Constructed once; reused across `load` and `call`
  invocations.

- **`Vm::new() -> Self`** -- construct a VM with default
  configuration: initialises the atom table (default cap matches
  OTP's `+t` 1M-atom limit), builds the BIF registry from
  `dreamvm-bif-erlang`'s static inventory, and constructs an empty
  module store. Infallible at v0.1 (no path that can fail without a
  programmer error); returns `Self` directly. `Vm::with_config`
  returning `Result` is the v0.2 fallible path (see Deferred). Well-
  known atoms (`ok`, `error`, `true`, `false`, etc.) are interned
  lazily on first use rather than pre-seeded; the atom table's cap
  is enforced regardless of when atoms are interned.

- **`Vm::load(&mut self, path: impl AsRef<Path>) -> Result<(), VmError>`**
  -- load a `.beam` file into the module registry. Delegates to
  `dreamvm-loader` for parsing and validation; inserts the resulting
  module into the registry keyed by module name. Takes `&mut self`
  because the registry is mutated; the v0.2 multi-threaded shape will
  swap to interior mutability (RwLock-backed registry) when more than
  one process needs concurrent access. Idempotent: loading the same
  module twice replaces the prior entry (v0.1; hot-reload protocol is
  a v0.3 concern).

- **`Vm::call(&self, module: &str, function: &str, args: &[Term])
  -> Result<Term, VmError>`** -- call an exported function. Looks up
  the module in the registry, resolves the function by name and arity
  (`args.len()` as `u32`), constructs a single `Process` for the
  call, runs the interpreter to completion, and returns the result
  term. v0.1 runs synchronously on the calling thread; no scheduler
  involvement.

- **`pub enum VmError`** -- the top-level error type. Variants:
  - `LoadError(LoaderError)` -- `.beam` parse or validation failure,
    wrapping `dreamvm-loader`'s error type.
  - `IrError(IrError)` -- IR lowering failure (unsupported opcode,
    unknown BIF, malformed operand), wrapping `dreamvm-ir`'s error type.
  - `CallError(InterpError)` -- interpreter fault or unhandled
    exception, wrapping `dreamvm-interp`'s error type.
  - `UnknownModule(String)` -- no module with the given name has been
    loaded. `String` rather than `Atom` so `dreamvm-cli` can format the
    error without holding a reference into the `Vm`'s atom table.
  - `UnknownFunction { module: String, function: String, arity: u32 }`
    -- module exists but exports no function matching the given
    (module, function, arity) triple. Named fields for readability at
    the call site; `String` fields for the same reason as
    `UnknownModule`.

- **Internal: `Vm` owns a `ModuleStore`** -- an internal map from
  `AtomIndex` to `(ModuleRepr, DreamModule)` pairs. Both the raw
  `ModuleRepr` (from `dreamvm-loader`, used by `inspect` subcommands)
  and the lowered `DreamModule` (from `dreamvm-ir`, used for execution)
  are retained. Also owns an `AtomTable` (from `dreamvm-atom-table`)
  and a `BifTable` (from `dreamvm-bif-erlang`). Constructs a `Process`
  per `call` invocation (v0.1 single-process model). None of these
  types appear in the public API surface.

- **Forward-compat: `Vm::spawn` (v0.2 placeholder).** v0.1 does not
  define `Vm::spawn`; the v0.1 surface does not constrain its shape.
  v0.2 adds `Vm::spawn` returning an opaque `ProcessHandle`; the
  handle internally dispatches across pools via an enum
  (`InnerHandle::Latency` / `InnerHandle::Throughput`). v0.1 consumers
  using `Vm::call` are unaffected.

## Out of scope

### Out of domain

- **Command-line surface.** Argument parsing, subcommands (`run`,
  `inspect`, `compile`), exit codes, startup banner -- all
  `dreamvm-cli`. `dreamvm` is a library; the binary is a separate
  crate so CLI deps do not pollute the library.
- **Config-file parsing.** `dream.toml` loading and `VmConfig`
  deserialisation are v0.5 `dreamvm-config` work. `Vm::new` uses
  defaults; `Vm::with_config` (v0.2+) accepts a `VmConfig` struct once
  that crate exists.
- **Structured logging.** Tracing subscriber setup and log-format
  config are v0.5 `dreamvm-logging` work. `dreamvm` may emit
  `tracing` spans but does not configure the subscriber.
- **Per-pool scheduling API.** The scheduler, pool configuration, and
  reduction accounting are internal to `dreamvm-interp` and future
  scheduler crates. The pool-selection API is v0.2+ internal; it does
  not surface in the v0.1 public API.
- **Hot-reload trigger API.** `dreamvm-code-server` (v0.3) owns the
  reload-coordination surface. `Vm::load` replaces a module
  in-registry but does not run the two-phase commit protocol.
- **Distribution and clustering.** Node names, cookies, dist
  connections, global process registry -- all v0.3+.
- **JIT control API.** Cranelift integration and JIT tier promotion
  are v0.4+ `dreamvm-jit` concerns; not exposed here.
- **Embedded-deployment async API** (`Vm::load_release`, `Vm::start`,
  `Vm::wait`, `Vm::start_async`). OTP-release bootstrapping
  is v0.3+; requires application controller, supervisor trees, and
  dist support.

### Deferred (with engineering reason)

- **`Vm::spawn` and `ProcessHandle`.** In-domain (this is the right
  crate for the VM handle). Deferred to v0.2 because spawning
  requires the process model, mailbox, and scheduler infrastructure
  that v0.2 ships. v0.1 has no scheduler; a `ProcessHandle` backed
  by nothing would be a lie.
- **`Vm::with_config(VmConfig)` constructor.** In-domain. Deferred to
  v0.2 because `VmConfig` depends on `dreamvm-config` (v0.5) or an
  interim inline struct whose shape would be unstable. v0.1 uses
  hardcoded defaults; no consumer needs config knobs before
  `dreamvm-cli` exists.
- **Persistent VM state across `Vm` instances.** In-domain. Deferred
  to v0.3: requires the code server and a durable module registry.
  v0.1 `Vm` instances are independent.
- **Multi-VM-instance support / multi-tenancy.** In-domain. Deferred
  to post-v0.5: requires tenant isolation, per-tenant atom tables, and
  the multi-tenancy work in `dreamvm-config`.
- **`Vm::load_bytes` silent module replace** (post-v0.4 residual).
  `load_bytes` uses `HashMap::insert` (silent replace on a re-load of the
  same module name) where `CodeServer` uses `entry().or_insert_with`.
  *Engineering reason:* benign today -- `Vm` is not `Sync` and there is no
  concurrent load path -- but a multi-scheduler v0.5 concern; align with
  the CodeServer semantics when multi-scheduler load lands. v0.5.
- **ring.beam end-to-end correctness.** Deferred to v0.3 D1.
  *Engineering reason:* the C1 substrate runs `ring.beam` bytecode but
  the entry process returns a Pid instead of the expected integer hop
  count. Root cause is a function-exit register convention or
  receive-resume ordering issue in `dreamvm-interp` / `dreamvm-ir`;
  fixing it requires a focused debug pass on the receive / return
  instruction sequence before the full ring fixture is declared correct.
  The v0.1 factorial headline (`fact(20) -> 2432902008176640000`) runs
  correctly through the v0.2 scheduled path.

## Definition of done (v0.1)

- `Vm::new()`, `Vm::load()`, `Vm::call()` public and working.
- `VmError` variants cover `LoadError`, `CallError`, `UnknownModule`,
  `UnknownFunction`; each carries enough detail for `dreamvm-cli` to
  produce a clean error message without further introspection.
- Integration test: `Vm::new(); vm.load("factorial.beam")?;
  vm.call("factorial", "fact", &[Term::Int(20).into()])?` returns
  `Term::Int(2432902008176640000)`.
- Error-path integration tests: missing module returns
  `VmError::UnknownModule`; missing function returns
  `VmError::UnknownFunction` with correct MFA; bad `.beam` file
  returns `VmError::LoadError`.
- All public functions have docstrings naming preconditions, error
  conditions, and performance notes.
- Scope doc bumped to `Status: ready` after the release-readiness
  walk per ADR 0005.

## Performance budget

- **`Vm::new`**: under 100us cold. Covers atom-table initialisation,
  BIF inventory construction (static array walk), and empty module
  registry allocation. No I/O.
- **`Vm::load` (factorial.beam-class module)**: under 500us. Spends
  most of the budget in `dreamvm-loader`'s parse + validation pass
  plus registry insertion. This crate adds only the registry map
  insert on top of loader's budget.
- **`Vm::call` (factorial(20))**: bounded by `dreamvm-interp`'s
  execution budget. This crate adds under 1us of dispatch overhead:
  one module-registry lookup, one function-export lookup, one
  `Process` construction, one call into the interpreter.

Benchmarks: not measured at v0.1. The `cargo bench -p dreamvm`
harness against the factorial fixture and committed baselines under
`crates/dreamvm/benches/` land at v0.2 alongside the
`dreamvm-interp` benchmark harness (the dispatch overhead added here
is too small to measure meaningfully without first benchmarking the
interpreter regime). The numeric targets above are projections from
the constituent crates' implementations; they are not measured
budgets.

## Test strategy

- **Integration tests at the `Vm`-API level** using real `.beam`
  fixtures from `dreamvm-test-fixtures`. Tests call into `Vm` the
  same way `dreamvm-cli` does; no internal APIs exercised directly.
- **Differential oracle**: the `factorial(20)` end-to-end correctness
  check lives at this layer. `Vm::call("factorial", "fact",
  &[Term::Int(20)])` is asserted against the pinned C BEAM result.
  This is the v0.1 top-level success criterion.
- **Error-path tests**: `UnknownModule` (call before load),
  `UnknownFunction` (wrong name, wrong arity), `LoadError` (corrupt
  `.beam`).
- **No mocking** of internal crates: tests use real `dreamvm-loader`,
  `dreamvm-interp`, and `dreamvm-bif-erlang` implementations. Bugs
  that cross boundaries are bugs; they should surface here.

## Runtime stance

Synchronous v0.1. `Vm::call` runs on the calling thread; no `tokio`,
no `async-std`, no background threads. Per ADR 0002 the runtime tier
is not sans-io (it drives the interpreter, which performs reductions),
but v0.1 introduces no async surfaces. Future async surfaces
(v0.2+ `Vm::spawn`, v0.3+ `Vm::start`) live behind separate methods,
not behind feature-gates on the existing surface; v0.1 callers are
not affected by their introduction.

## Dependencies

- `dreamvm-atom-table` -- `AtomTable`; owns the atom intern pool.
- `dreamvm-bif-erlang` -- `BifTable`; static v0.1 BIF inventory.
- `dreamvm-error` -- `Class` and `Exception` types (re-exported).
- `dreamvm-interp` -- interpreter; `call_function` entry and
  `InterpError`.
- `dreamvm-ir` -- `lower()` pass; `DreamModule` and `IrError`.
- `dreamvm-loader` -- `load_beam()` and `ModuleRepr`.
- `dreamvm-term` -- `Term`, `Repr`, and `AtomIndex`; public value
  currency.
- `erly-symbols` -- `Atom` type used in the `AtomLowerer` adapter.

## Open questions

- **Should `Vm::new` accept a `VmConfig` in v0.1, or hardcode
  defaults?** Current decision: hardcode defaults; `Vm::with_config`
  deferred to v0.2 when a consumer (`dreamvm-cli`) exists to drive
  the config shape. Revisit if interim config knobs are needed before
  v0.2.
- **`VmError` display format.** Resolved: `VmError` derives
  `thiserror::Error` and implements `Display` directly. `dreamvm-cli`
  pattern-matches for exit-code classification and falls back to the
  `Display` form for the human-readable message. The two-layer approach
  (match for codes, Display for prose) proved clean in practice.
- **`Vm::load` idempotency semantics.** Replacing a loaded module
  silently is the v0.1 choice (no hot-reload protocol). Should loading
  a module that is already loaded be an error, a no-op, or a silent
  replace? v0.1 ships silent replace; revisit at v0.3 when the
  code-server protocol lands.
- **Duplicate `AtomLowerer` adapter.** `dreamvm` has `TableLowerer` and
  `dreamvm-cli` has `IrAtomLowerer` -- both are one-line wrappers over
  `AtomTable` that implement `dreamvm_ir::AtomLowerer`. The cleanest fix
  is hoisting the blanket impl into `dreamvm-atom-table` itself; blocked
  on the layer rule (`dreamvm-atom-table` is layer 5 and
  `dreamvm-ir::AtomLowerer` lives at layer 6). Note for v0.2 when the
  layer map is reconsidered.
