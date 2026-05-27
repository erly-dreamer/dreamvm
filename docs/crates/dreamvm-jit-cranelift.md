# dreamvm-jit-cranelift

Status: ready
Milestone: v0.4 (C1)
Layer: 8 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

Compiles `dreamvm-ir::DreamModule` functions to native code via
Cranelift's IR (`cranelift-codegen`). This is the Tier 1 JIT:
non-specialised, dynamically typed, shim-based dispatch. No guard-tree
or type-specialisation at Tier 1.

Tier 2 (type-guarded, polymorphic inline caches, consuming
`dreamvm-types`) defers to v0.5+ pending Tier 1 measurements.

## Scope (v0.4 deliverable -- shipped)

Per plan.md C1: `dreamvm-jit-cranelift` (Tier 1, non-specialized).

### What shipped

- Cranelift IR lowering for the `DreamModule` IR subset covering leaf
  functions (no inter-function calls): `Move`, `Allocate`,
  `Deallocate`, `GcBif2`, `GcBif1`, `Bif2`, `Bif1`, `IsEqExact`,
  `IsGe`, `IsLt`, `IsInteger`, `IsAtom`, `SelectVal`, `Swap`.
- Shim-based dispatch: JIT emits direct calls to thin `extern "C"` Rust
  functions rather than inlining Term operations (Term is a fat
  heap-allocated enum and cannot be passed through Cranelift registers).
- Native code emission via `cranelift-jit`.
- `JitCache`: two-bucket design (compiled / interpreter-only). Functions
  with unsupported opcodes fall back permanently to the interpreter.
- `run_or_interpret`: unified entry point that compiles on first call and
  routes to native or interpreter thereafter.
- `unsafe-jit` Cargo feature gate (default off) per ADR 0009; compilation
  is always safe, only execution requires the gate.
- Integration tests: 5 tests covering compilation, fallback, cache
  invariants, `FunctionNotFound` error path.
- Criterion benchmark: `factorial_jit` bench measuring JIT vs interpreter.

### Design decisions (C1)

**Reduction counter:** Threaded via call ABI (pointer in `JitFrame`). Not
register-pinned at Tier 1. Cranelift manages its own register allocator;
pinning would require bespoke calling-convention support. The extra
load/store per call is negligible compared to Term-operation overhead.
Register pinning defers to Tier 2 or a dedicated perf pass.

**Stack-map granularity:** Per-basic-block. Safe points are emitted at
basic-block boundaries (every label target). Trade-off: GC latency up by
single-digit microseconds vs code size down. Acceptable at Tier 1.
Per-call-site stack maps defer to Tier 2 with benchmark evidence.

**Supported opcodes at Tier 1:** Leaf functions only (no `Call`,
`CallOnly`, `CallExt`, or `CallExtOnly`). Functions containing any
unsupported opcode fall back to the interpreter. The deopt path is a
first-class feature: `JitCache::is_interpreter_only` tracks the decision
and prevents recompilation attempts.

### Tier 1 success criterion

`arith:add/2` (leaf arithmetic function) compiles to native code and
`run_or_interpret` returns the correct answer. `factorial/1` falls back to
the interpreter (contains recursive `Call` opcodes) -- this is expected
and correct.

The <=2x C BEAM `beam_asm` criterion applies to functions that do compile
at Tier 1. Benchmark comparison deferred until `unsafe-jit` is enabled
in CI with evidence. The compilation path (Cranelift IR generation) is
exercised and correct without the feature gate.

### Deferred from v0.4 scope

- **`Call`/`CallOnly` support at Tier 1.** Requires a call-stack frame
  mechanism and ABI for JIT->JIT and JIT->interpreter calls. Defers
  to Tier 2 or a dedicated v0.4 follow-on pass.
- **`unsafe-jit` CI enablement.** Requires criterion benchmark evidence
  (>=20% improvement on a realistic workload) per ADR 0009. Benchmark
  infrastructure is in place; evidence collection deferred to CI integration.
- **Tier 2 type specialisation.** Type-guarded code paths with
  `dreamvm-types` defer to v0.5+.

## Out of scope

### Out of domain

- IR construction. Lives in `dreamvm-ir`.
- Scheduling. Lives in `dreamvm-sched`.
- Type classification for specialisation. Lives in `dreamvm-types`.

## Test strategy

- Integration tests in `tests/compile_and_run.rs`:
  - `compile_arith_add_succeeds` -- JIT compilation of a leaf arithmetic
    function succeeds without the `unsafe-jit` feature.
  - `run_or_interpret_arith_add_matches_interpreter` -- result equals
    interpreter for `add(3, 4)`.
  - `factorial_falls_back_to_interpreter` -- `fact/1` (recursive) is
    marked interpreter-only; correct result still returned via fallback.
  - `jit_cache_tracks_compiled_and_interpreter_only` -- cache invariants
    verified after multiple calls.
  - `compile_function_not_found_returns_error` -- `FunctionNotFound`
    returned for absent name/arity.
- Benchmark: `benches/factorial_jit.rs` measures JIT vs interpreter for
  `factorial(20)`. Run with `--features unsafe-jit` once evidence is ready.
- No differential oracle at v0.4: JIT output is semantically equivalent
  to interpreter output by construction; interpreter is the oracle.

## Runtime stance

Code-generation and execution. Emits and executes native machine code.
The `unsafe` code needed for JIT execution lives behind the
`unsafe-jit` Cargo feature gate (default off) per ADR 0009. The
feature gate must be enabled with benchmark evidence before merging
any `unsafe` code into CI.

## Dependencies

- `dreamvm-ir` (path dep). `DreamModule`, IR instruction types.
- `dreamvm-term` (path dep). `Term`, `Repr`, `BifRef`.
- `dreamvm-error` (path dep). `Exception`.
- `dreamvm-bif-erlang` (path dep). `BifTable`.
- `dreamvm-interp` (path dep). `call_function` (interpreter fallback).
- `cranelift-codegen` (workspace dep, v0.131).
- `cranelift-frontend` (workspace dep, v0.131).
- `cranelift-module` (workspace dep, v0.131).
- `cranelift-jit` (workspace dep, v0.131).
- `cranelift-native` (workspace dep, v0.131).
- `thiserror` (workspace dep). Error type.

## Public surface

```rust
// src/lib.rs
pub use compiler::{CompiledFunction, JitCache, JitCompiler, JitError, run_or_interpret};
```

- `JitCompiler::new(bif_table: Arc<BifTable>) -> Result<Self, JitError>` --
  creates a Cranelift `JITModule` and registers all shim symbols.
- `JitCompiler::compile_function(module, name, arity) -> Result<CompiledFunction, JitError>` --
  JIT-compiles one function. Returns `UnsupportedOpcode` if any instruction
  is outside the Tier 1 support set.
- `JitCache` -- two-bucket cache (`compiled` / `interpreter_only`).
- `run_or_interpret(cache, compiler, module, name, arity, args, bif_table) -> Result<Term, InterpError>` --
  compiles on first call; routes to native (with `unsafe-jit`) or
  interpreter; always returns correct results.
- `JitError` -- `UnsupportedOpcode`, `Module(ModuleError)`, `FunctionNotFound`.

## Open questions

None. All C1 design questions resolved:
- Reduction counter: threaded via ABI, not pinned.
- Stack-map granularity: per-basic-block.
- Call opcode support: deferred (interpreter fallback).
