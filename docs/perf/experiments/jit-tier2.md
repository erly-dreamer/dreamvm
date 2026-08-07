# Type-specializing JIT experiment

Status: retained implementation; current work continues in the Gate-2 program

> **SUPERSEDED (2026-07-18) for any "net loss" claim (e.g. the leaf-JIT-via-seam
> "net loss" note below):** those verdicts came from the s3a/s3d/s3dab/live_jit
> benches, which drove the JIT via per-iteration `call_function` and so measured
> Cranelift RECOMPILE cost (per-call module clone + a fresh `CodeLoadEpoch` `Arc`
> per call after `5a4dcad04`), not execution. The shared-`Arc` + stable-epoch
> harness fix shows the JIT a net win on these shapes (single-host; re-baseline
> owed). See `benches/live_jit.rs`'s superseded note for the mechanism.

## Outcome

DREAM's Cranelift tier is no longer accurately described as a leaf-only,
shim-dispatch JIT. The experiment established a selective type-specializing
path for fixnum-heavy regions, kept unboxed values across supported instruction
windows, and added native call and recursion shapes that avoid repeated
interpreter re-entry.

The useful implementation remains behind the `unsafe-jit` feature and is part
of the normal CLI build. Unsupported instructions, failed specialization
guards, code replacement, and recoverable compiler failures still return to
the interpreter.

This note records what the experiment proved. The exact current admission,
fallback, and reduction contracts live in the
[`dreamvm-jit-cranelift` scope](../../crates/dreamvm-jit-cranelift.md). Future
coverage work belongs to the [Gate-2 JIT program](../../design/archive/gate2-jit-program.md).

## Problem

The first live JIT compiled small functions through a re-entrant leaf seam.
Native instruction execution was faster, but each leaf call still paid for
frame setup, register materialization, cache lookup, and interpreter/JIT
handoff. On representative leaves that boundary cost could exceed the work the
JIT removed.

The experiment tested two related changes:

- keep a hot caller and eligible callees inside one native region or native
  call chain; and
- replace boxed-term arithmetic within that region with guarded fixnum
  operations and an unboxed value lattice.

The design follows BeamAsm's practical lesson—specialize common tagged values
without turning the compiler into a speculative optimizing JIT—while keeping
DREAM's interpreter as the semantic and deoptimization tier.

## Retained specialization

The JIT emits native fast paths for supported fixnum arithmetic and comparison
forms:

- `+` and `-` load tagged operands, check their fixnum tags when needed,
  perform signed arithmetic, and box the result through a drop-safe store;
- `*` additionally detects full-width overflow and deoptimizes so the
  interpreter can construct the exact bignum result;
- fixnum comparison guards use native signed comparisons; and
- boolean-producing comparison BIF forms use the same value path.

A specialization miss is not a BEAM guard failure. A float, bignum, or other
valid non-fixnum input deoptimizes the region and lets the interpreter perform
the general operation. It does not jump to the bytecode instruction's failure
label.

The unboxed lattice carries eligible fixnum values as raw SSA integers across
adjacent operations. Supported self-tail loops feed those values through loop
header block parameters, avoiding a tag, box, store, reload, and unbox cycle on
every iteration. Straight-line leaves and admitted recursive segments use the
same principle where control flow and yield boundaries make the value lifetime
explicit.

Values are flushed back to process-owned registers before native yield,
unwind, deoptimization, or any boundary that requires ordinary `Term` roots.
The store path skips `Term::drop` only when both the old and new values are
known immediates; heap-owned slots retain the general drop-safe assignment.

## Retained call shapes

The surrounding JIT work added the call structures needed for specialization
to matter:

- small eligible same-module call trees may inline;
- larger eligible functions can use native calls or tail calls;
- self-tail recursion can become a native loop;
- eligible recursive strongly connected components run in bounded native
  bursts; and
- selected cross-module calls can remain native when the target is warm and
  code-generation checks succeed.

Each shape preserves the process-owned continuation and register state needed
to return to the interpreter. Code-load epochs and cache invalidation prevent a
compiled caller from jumping into replaced code.

## Measurements

The experiment produced clear local wins once arithmetic and call-boundary
costs were removed together:

- a straight-line fixnum-add chain improved roughly 22–32 percent over the
  earlier shim-based JIT;
- a self-tail arithmetic loop moved from about 2.35 times to about 6 times
  faster than the interpreter after multiply joined add and subtract on the
  native path; and
- removing the generic drop path from an immediate-over-immediate integer
  store reduced an amplified tailchain median from 1,539 ms to 1,210 ms in the
  recorded parent/current comparison.

Those numbers explain why the implementation was retained. They are historical
experiment results, not current release claims. Use
[`docs/perf/status.md`](../status.md) and fresh quiet-host runs for current
comparisons.

The experiment also produced an important negative result: compiling isolated
leaves through the old re-entry seam was a net loss. Adding more opcode shims
without keeping the caller native would not solve the application workload.

## Correctness constraints

The optimization is allowed to change execution speed, never BEAM behavior.
The retained design depends on the following rules:

- fixnum bounds are the VM's i61 range, not the host's i64 range;
- bignum promotion and mixed-type behavior remain the interpreter's general
  path;
- a speculative miss deoptimizes rather than taking a BEAM failure branch;
- overwriting a register remains drop-safe for heap-owned terms;
- live values are materialized before GC, yield, unwind, and replay
  boundaries;
- reductions are charged for the executed bytecode path, including native
  calls and loop backedges; and
- unsupported or effectful regions do not enter a replay shape that could
  duplicate observable work.

Coverage includes JIT/interpreter equivalence over fixnum edges, bignum
promotion, float and other guard misses, recursive fairness, reduction
accounting, heap shortfall, reload invalidation, and both feature states.

## Unsafe boundary

Cranelift construction is safe Rust, but executing generated code and accessing
raw register storage require the crate's `unsafe-jit` feature. The feature is
the audited boundary required by ADR 0009. A build without it follows the safe
interpreter path.

Compiler finalization is treated as fallible even when the upstream API can
panic. DREAM catches that boundary, retires the compiler instance, and falls
back to the interpreter rather than trusting partially finalized state.

## What comes next

The remaining problem is coverage rather than another arithmetic micro-fast
path. Real OTP and Elixir workloads combine cross-module calls, funs, apply,
exceptions, bit syntax, process operations, and Y-register forms. The Gate-2
program sequences those capabilities around versioned dispatch targets and
the existing process-owned continuation model.

Do not extend this experiment by adding a specialization merely because an IR
instruction can be lowered. A new path should first identify a current hot
workload, prove native activation, show a material counter or wall-time win,
and retain interpreter equivalence and scheduler fairness.
