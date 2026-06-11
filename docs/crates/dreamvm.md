# dreamvm

Status: ready
Milestone: v0.1 (`Vm::new`/`load`/`call`, factorial headline); v0.2 (`Vm::run_scheduled` multi-process scheduler path, `Vm::load_bytes`, embedded tokio runtime for async BIFs); v0.4+ (full BIF-table aggregation via `build_bif_table`, cross-module module-table registration); v0.6 (atom-cap/length failures surfaced as typed `VmError::AtomTableError`)
Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The top-level embeddable VM facade. Provides a unified, non-generic
public API -- `Vm::new()`, `vm.load(path)`, `vm.load_bytes(bytes)`,
`vm.call(module, fun, args)`, and `vm.run_scheduled(module, fun, args)`
-- plus the `build_bif_table()` aggregator. It wires together
`dreamvm-loader`, `dreamvm-ir`, `dreamvm-interp`, `dreamvm-sched`, the
full `dreamvm-bif-*` surface, `dreamvm-atom-table`, and `dreamvm-term`
into a single usable handle. `Vm::call` is the v0.1 synchronous path:
one process per call, no scheduler, runs on the calling thread.
`Vm::run_scheduled` (v0.2) spawns the entry function as a process and
drives the full multi-process scheduler (spawn/send/receive) until the
pool drains. The non-generic surface is a forward-compat commitment:
per-pool and per-policy machinery lives entirely behind the `Vm`
handle, so consumers are insulated from it as those internals grow.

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
  returning `Result` is the fallible path (see Deferred). Well-
  known atoms (`ok`, `error`, `true`, `false`, etc.) are interned
  lazily on first use rather than pre-seeded; the atom table's cap
  is enforced regardless of when atoms are interned.

- **`Vm::load(&mut self, path: impl AsRef<Path>) -> Result<(), VmError>`**
  -- load a `.beam` file into the module registry. Delegates to
  `dreamvm-loader` for parsing and validation; inserts the resulting
  module into the registry keyed by module name. Takes `&mut self`
  because the registry is mutated; the multi-threaded shape swaps to
  interior mutability (RwLock-backed registry) when more than one
  process needs concurrent access. Idempotent: loading the same
  module twice replaces the prior entry (hot-reload protocol is
  `dreamvm-code-server`'s concern).

- **`Vm::load_bytes(&mut self, bytes: &[u8]) -> Result<(), VmError>`**
  -- like `load`, but parses a `.beam` image from an in-memory byte
  slice instead of reading from the filesystem. Used by test
  infrastructure that embeds `.beam` bytes via `include_bytes!` and by
  the OTP fixture loader in `dreamvm-test-fixtures`.

- **`Vm::call(&self, module: &str, function: &str, args: &[Term])
  -> Result<Term, VmError>`** -- call an exported function. Looks up
  the module in the registry, resolves the function by name and arity
  (`args.len()` as `u32`), constructs a single `Process` for the
  call, runs the interpreter to completion, and returns the result
  term. Synchronous v0.1 path; no scheduler, so it cannot service
  inter-process `spawn`/`send`/`receive`.

- **`Vm::run_scheduled(&self, module: &str, function: &str, args:
  &[Term]) -> Result<Term, VmError>`** -- spawn the entry function as
  a process and drive the `dreamvm-sched` multi-process scheduler to
  completion, returning the entry process's result. Use this instead
  of `call` when the code uses `spawn/3`, `send` (`!`), or `receive`.
  Registers all loaded modules for cross-module dispatch before
  spawning.

- **`build_bif_table() -> dreamvm_bif_erlang::BifTable`** -- assemble
  the full merged BIF dispatch table. Starts from `BifTable::new()`
  (which collects `erlang:*` and inventory-submitted BIFs) and
  explicitly extends it with each non-erlang BIF crate's
  `BIF_REGISTRY` (`lists`, `maps`, `crypto`, `persistent_term`,
  `asn1rt_nif`, `gen_tcp`/`inet`, `ssl`, `jiffy`, `logger`,
  `prim_file`), using insert-or-skip semantics so the result is
  correct regardless of linker dead-stripping. Finally calls
  `extend_process_bif_resolver()` to populate the resolver-only index.
  `ets:*`, `pg:*`, `code:*`, and `application_controller:*` are
  deliberately *not* here (process-context, host-runtime-backed, or
  interpreter-intercepted -- see the function docs).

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
  - `SchedulerError(String)` -- scheduler-level failure from
    `run_scheduled` (e.g. the pool drained before the entry process
    returned). A string because it signals a DREAM scheduler bug;
    fail-fast classification, not a BEAM exception class.
  - `AtomTableError(AtomTableError)` -- the atom table refused to
    intern a module or function name (cap reached, or the 255-byte
    BEAM limit exceeded). Surfaced as a typed error rather than a
    panic because the name is user-supplied; matches OTP, which fails
    the operation and keeps the VM running (resilience.md).

- **Internal: `Vm` owns a `ModuleStore`** -- an internal map from
  `AtomIndex` to `(ModuleRepr, DreamModule)` pairs. Both the raw
  `ModuleRepr` (from `dreamvm-loader`, used by `inspect` subcommands)
  and the lowered `DreamModule` (from `dreamvm-ir`, used for execution)
  are retained. Also owns an `AtomTable` (from `dreamvm-atom-table`)
  and a `BifTable` (from `dreamvm-bif-erlang`). Constructs a `Process`
  per `call` invocation (v0.1 single-process model). None of these
  types appear in the public API surface.

- **Internal: embedded tokio runtime.** `Vm` owns a `current_thread`
  `tokio::runtime::Runtime`, entered (via `handle().enter()`) around
  `call` and `run_scheduled` so the async BIFs (`gen_tcp:*`, `ssl:*`)
  can resolve `Handle::current()` and `block_on` their leaf futures on
  the scheduler thread. Not part of the public API surface. See the
  Runtime stance section.

## Out of scope

### Out of domain

- **Command-line surface.** Argument parsing, subcommands (`run`,
  `inspect`, `compile`), exit codes, startup banner -- all
  `dreamvm-cli`. `dreamvm` is a library; the binary is a separate
  crate so CLI deps do not pollute the library.
- **Config-file parsing.** `dream.toml` loading and `VmConfig`
  deserialisation are `dreamvm-config` work. `Vm::new` uses
  defaults; `Vm::with_config` accepts a `VmConfig` struct once
  that crate exists.
- **Structured logging.** Tracing subscriber setup and log-format
  config are `dreamvm-logging` work. `dreamvm` may emit
  `tracing` spans but does not configure the subscriber.
- **Per-pool scheduling API.** The scheduler, pool configuration, and
  reduction accounting are internal to `dreamvm-interp` and scheduler
  crates. The pool-selection API is internal; it does not surface in
  the public API.
- **Hot-reload trigger API.** `dreamvm-code-server` owns the
  reload-coordination surface. `Vm::load` replaces a module
  in-registry but does not run the two-phase commit protocol.
- **Distribution and clustering.** Node names, cookies, dist
  connections, global process registry -- all in `dreamvm-node` and
  related crates.
- **JIT control API.** Cranelift integration and JIT tier promotion
  are `dreamvm-jit-cranelift` concerns; not exposed here.
- **Embedded-deployment async API** (`Vm::load_release`, `Vm::start`,
  `Vm::wait`, `Vm::start_async`). OTP-release bootstrapping
  requires application controller, supervisor trees, and dist support.

### Deferred (with engineering reason)

- **`Vm::spawn` and an opaque `ProcessHandle`.** In-domain (this is
  the right crate for the VM handle), not yet on the public surface.
  The v0.2 multi-process entrypoint shipped as `Vm::run_scheduled`
  instead: it spawns the entry process and drives the scheduler to
  completion, which is what consumers needed. A standalone `spawn`
  returning a live `ProcessHandle` (caller drives the pool, queries
  process state) is deferred until an embedder needs that finer-grained
  control; `run_scheduled` covers the run-to-completion case today.
- **`Vm::with_config(VmConfig)` constructor.** In-domain. Deferred
  until `VmConfig` from `dreamvm-config` stabilises. `Vm::new` uses
  hardcoded defaults until then.
- **Persistent VM state across `Vm` instances.** In-domain. Requires
  the code server and a durable module registry.
- **`Vm::load_bytes` silent-replace semantics** (post-v0.4 residual).
  The function itself is implemented and in Scope above; what is
  deferred is *aligning its replace semantics* with `CodeServer`.
  `load`/`load_bytes` use `HashMap::insert` (silent replace on a
  re-load of the same module name) where `CodeServer` uses
  `entry().or_insert_with`. *Engineering reason:* benign today -- `Vm`
  is not `Sync` and there is no concurrent load path -- but a
  multi-scheduler concern; align with the CodeServer semantics when
  multi-scheduler load lands. v0.6-IN.
- **ring.beam end-to-end correctness.** Resolved at v0.3 D1.
  The C1 substrate ran `ring.beam` but returned a Pid; the function-exit
  register convention and receive-resume ordering were fixed in the D1
  debug pass. The factorial headline and ring fixture both pass.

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

## Definition of done (v0.2+ additions)

- `Vm::run_scheduled()` public and working: spawns the entry function
  as a process, drives the `dreamvm-sched` scheduler to completion
  across `spawn`/`send`/`receive`, and returns the entry result.
- `Vm::load_bytes()` public: loads a `.beam` image from an in-memory
  byte slice (used by the embedded-fixture test path).
- `build_bif_table()` aggregates the full BIF surface (all
  `dreamvm-bif-*` registries + the process-BIF resolver index).
- `VmError::SchedulerError` covers a pool-drain-without-return from
  `run_scheduled`; `VmError::AtomTableError` covers atom-cap/length
  refusal on a user-supplied module or function name (typed error, no
  panic).
- OTP behaviour modules (gen_server, gen, proc_lib, supervisor,
  gen_statem, application) lower to DREAM IR without error; the
  `ring`/`sieve`/`gen_server_ping_pong` scheduler-driven paths run
  end-to-end.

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

Benchmarks: `cargo bench -p dreamvm`. The committed benches under
`crates/dreamvm/benches/` are `ring` (process spawn/send/receive
round-trips through `run_scheduled`), `sieve` (compute-bound
recursion), and `gen_server_ping_pong` (OTP behaviour call/reply
loop) -- they exercise the scheduler-driven path end-to-end, not just
the single-call dispatch overhead. The `Vm::call` dispatch overhead
itself is too small to measure meaningfully without first benchmarking
the interpreter regime. The numeric targets above are projections from
the constituent crates' implementations.

## Test strategy

- **Integration tests at the `Vm`-API level** using real `.beam`
  fixtures from `dreamvm-test-fixtures`. The core correctness tests
  call into `Vm` the same way `dreamvm-cli` does.
- **Orchestration probes drive lower-level pieces directly.** As the
  crate became the VM assembly point, a substantial part of its
  load-bearing coverage exercises the boot and scheduler wiring head-on
  -- the `tests/` probes import `dreamvm_ir::lower`,
  `dreamvm_code_server`, and `dreamvm_sched::{Scheduler, BootExecutor,
  ...}` and drive those paths to assert integration behaviour the
  `Vm` facade alone cannot reach. This is intentional: the top crate is
  where the wiring is, so the wiring is tested here.
- **Top-level golden check**: the `factorial(20)` end-to-end
  correctness check lives at this layer as a hard-coded golden
  assertion against the C-BEAM-verified value
  (`2_432_902_008_176_640_000`). This crate carries no ADR 0008
  *committed* oracle artifact or `xtask` refresh path of its own -- the
  committed differential oracles live in the behaviour-must-match
  crates below (interp, the BIF crates, loader). The factorial check
  here is the top-level success criterion, not a differential-oracle
  surface.
- **Error-path tests**: `UnknownModule` (call before load),
  `UnknownFunction` (wrong name, wrong arity), `LoadError` (corrupt
  `.beam`), `AtomTableError` (atom name over the 255-byte limit).
- **No mocking** of internal crates: tests use real `dreamvm-loader`,
  `dreamvm-interp`, `dreamvm-sched`, and the `dreamvm-bif-*`
  implementations. Bugs that cross boundaries are bugs; they should
  surface here.

## Runtime stance

The scheduler is single-threaded cooperative; `call` and
`run_scheduled` drive the interpreter/scheduler synchronously on the
calling thread. Per ADR 0002 the runtime tier is not sans-io (it
drives the interpreter, which performs reductions).

`Vm` owns a `current_thread` `tokio::runtime::Runtime`, built in
`Vm::new()` and entered via `handle().enter()` for the duration of
`call`/`run_scheduled`. This makes `Handle::current()` resolve on the
(non-worker) executing thread so the async BIFs (`gen_tcp:*`, `ssl:*`)
can `block_on` their leaf futures inline -- valid on a non-worker
thread with an entered handle. A `current_thread` (not `multi_thread`)
runtime is deliberate: there is no `tokio::spawn` onto it, so a worker
pool would be pure thread churn (and a CI thread-limit risk when many
`Vm`s exist in tests). No background threads are started. The async
surface lives behind the BIF futures, not behind feature-gates on the
public method set.

## Dependencies

Core pipeline:

- `dreamvm-atom-table` -- `AtomTable` + `AtomTableError`; the atom
  intern pool.
- `dreamvm-loader` -- `load_beam()`/`parse_beam()` and `ModuleRepr`.
- `dreamvm-ir` -- `lower()` pass; `DreamModule`, `IrError`,
  `AtomLowerer`.
- `dreamvm-interp` -- interpreter; `call_function` entry and
  `InterpError`.
- `dreamvm-sched` -- `Scheduler`, `EntryPoint`, `SpawnOpts`; drives
  `run_scheduled`.
- `dreamvm-term` -- `Term`, `Repr`, `AtomIndex`; public value currency.
- `dreamvm-error` -- `Class` and `Exception` types (re-exported).
- `erly-symbols` -- `Atom` type used in the `AtomLowerer` adapter.

BIF surface aggregated by `build_bif_table()`:

- `dreamvm-bif-erlang` -- `BifTable`; the `erlang:*` + inventory base.
- `dreamvm-bif-lists`, `-maps`, `-crypto`, `-asn1`, `-inet`, `-ssl`,
  `-jiffy`, `-file` -- per-domain `BIF_REGISTRY` slices.
- `dreamvm-persistent-term` -- `persistent_term:*` BIFs.
- `dreamvm-logging` -- `logger:*`/`error_logger:*` BIFs.
- `dreamvm-ets` -- ETS registry types (ETS BIFs are dispatched in the
  interpreter, not aggregated here).

Infrastructure:

- `tokio` -- the embedded `current_thread` runtime for async BIFs.
- `inventory` -- link-time BIF collection.
- `thiserror` -- `VmError` derive.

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
  `dreamvm-ir::AtomLowerer` lives at layer 6). v0.6 tech debt.
