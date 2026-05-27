# dreamvm-jit-cranelift

Status: in progress
Milestone: v0.4 (C1)
Layer: 8 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

Compiles `dreamvm-ir::DreamModule` functions to native code via
Cranelift's IR (`cranelift-codegen`). This is the Tier 1 JIT:
non-specialised, dynamically typed, no guard-tree emission. Tier 1
alone targets the v0.4 success criterion: JIT compiles a hot function
and benchmarks show <=2x C BEAM `beam_asm` performance.

Tier 2 (type-guarded, polymorphic inline caches, consuming
`dreamvm-types`) defers to v0.5+ pending Tier 1 measurements.

## Scope (v0.4 deliverable)

Per plan.md C1: `dreamvm-jit-cranelift` (Tier 1, non-specialized).

### v0.4 deliverable

- Cranelift IR lowering for the `DreamModule` IR instructions covering
  the factorial and ring benchmark workloads.
- Native code emission via `cranelift-jit`.
- Reduction counter integration: wired into the scheduler's yield check
  via a trait object in `dreamvm-interp`.
- Tier 1 benchmark: `factorial(20)` via JIT shows <=2x C BEAM
  `beam_asm` performance.

### Open design questions (for C1 buildout)

From plan.md:
- **Register pinning.** Does Cranelift pin a register for the reduction
  counter, or is it threaded via the call ABI? Decide at C1 spike.
- **Stack-map granularity.** Per-call-site vs per-basic-block for GC
  pause budget. Per-basic-block is simpler but coarser; per-call-site
  is finer but more metadata. Both reversible at v0.5 Tier 2 if
  measurements force a revisit.

### Deferred from v0.4 scope

- **Tier 2 type specialisation.** Type-guarded code paths with
  `dreamvm-types` defer to v0.5+ per the Tier 2 timing decision.
  If Tier 1 alone misses the 2x target, Tier 2 surfaces earlier.

## Out of scope

### Out of domain

- IR construction. Lives in `dreamvm-ir`.
- Scheduling. Lives in `dreamvm-sched`.
- Type classification for specialisation. Lives in `dreamvm-types`.

## Test strategy

- Unit tests: compile a simple function (add two integers); verify the
  native output matches the interpreter's output.
- Benchmark: `factorial(20)` via JIT vs interpreter vs C BEAM
  `beam_asm`. The comparison against C BEAM uses the v0.3.0 baseline
  in `benches/baselines/v0.3.0.json` as the interpreter reference.
- No differential oracle at v0.4: JIT output is semantically equivalent
  to interpreter output by construction; oracle is interpreter-level.

## Runtime stance

Code-generation and execution. Emits and executes native machine code.
The `unsafe` code needed for JIT execution lives behind the
`unsafe-jit` Cargo feature gate (default off) per ADR 0009. The
feature gate must be enabled with benchmark evidence before merging
any `unsafe` code.

## Dependencies (planned for C1)

- `dreamvm-ir` (workspace dep). `DreamModule`, IR instruction types.
- `dreamvm-term` (workspace dep). `Term`, `Repr`.
- `cranelift-codegen` (workspace dep; to be added at C1).
- `cranelift-jit` (workspace dep; to be added at C1).

## Definition of done (v0.4 C1)

- Tier 1 JIT compiles `factorial(20)` to native code.
- Benchmark shows <=2x C BEAM `beam_asm` performance (compare against
  `benches/baselines/v0.3.0.json` interp baseline + C BEAM reference).
- Register pinning and stack-map granularity decisions documented here.
- Scope doc at `Status: ready`.
- All five preflight gates green.

## Open questions

See "Open design questions" in the Scope section above.
