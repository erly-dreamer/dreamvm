# Compiler type facts in DREAM's JIT

Status: plumbing retained; broader guard-elision work rejected by measurement

## Outcome

OTP's `Type` chunk carries compiler-proven operand types and numeric bounds.
DREAM preserves a small, trusted subset of those facts from the disassembler
through IR lowering and exposes them to the JIT without enlarging the bytecode
instruction stream.

The infrastructure is useful and remains in place. The broader optimization
program did not earn further complexity: facts-on and facts-off measurements
were effectively identical on the admitted workloads because erlc and DREAM's
unboxed lattice already remove the same hot guards.

The JIT currently uses a trusted integer fact to elide a redundant
`IsInteger` test. Tag-guard elision, numeric-range lattice seeding, and
fact-driven overflow-check removal remain unimplemented unless a new workload
shows a material benefit.

## Representation

`erly-beam-disasm` decodes typed operands and exposes the `Type` chunk version.
`dreamvm-loader::ModuleRepr` carries that version and the original typed
operands into IR lowering.

Lowering keeps DREAM's ordinary `Operand` representation unchanged. Facts are
projected into `dreamvm_ir::OperandTypeFacts`, a sparse side table keyed by the
instruction offset and an `OperandRole`. The compact value records the type
kind and independent lower and upper bounds. Open-ended ranges remain
open-ended instead of being collapsed into an absent range.

Keeping facts out of `Instruction` matters: `Instruction` is walked on the hot
interpreter path and has a maintained size ceiling. A typed-register operand
variant would tax every instruction that embeds an operand, including the
common arithmetic, move, and comparison forms.

The side table is metadata for optimization. The interpreter ignores it, and
the instruction sequence is identical whether facts are present or absent.

## Trust boundary

DREAM trusts value facts only from Type-chunk versions 3 and 4, matching the
semantics used by the supported OTP lines. Version 2, an unknown version, a
missing chunk, or the `DREAM_JIT_NO_TYPE_FACTS` diagnostic switch produces an
empty side table.

The gate is applied once while lowering constructs the module. JIT consumers
therefore cannot accidentally use a fact from an unsupported version. An
untrusted module follows the same code path as a module with no facts.

These are value-optimization facts, not memory-safety facts. DREAM retains
bounds checks and other guards that protect Rust memory even when the compiler
proved a BEAM value property. The wider trust rule lives in the
[trust model](../../stewardship/trust-model.md).

## Current consumer

When the side table proves the source of `IsInteger` is an integer, the
Cranelift compiler takes the already-existing successful path without emitting
another runtime type test. This generalizes the same optimization used for an
integer literal.

The optimization is deliberately small:

- it does not change reduction accounting;
- it does not alter interpreter execution;
- disabling facts restores the guarded path; and
- JIT/interpreter equivalence tests cover the fact-enabled result.

## Measurement result

The broader experiment compared the same release binary with facts enabled and
disabled. Interleaved hardware-instruction counts were:

| Workload | Facts disabled | Facts enabled | Change |
| --- | ---: | ---: | ---: |
| `fib(37)` | 2,900,408,869 | 2,900,397,467 | -0.0004% |
| `rec_mutual:mf(40)` | 12,421,792,133 | 12,421,637,690 | -0.0012% |
| `subsys_binparse(64k, 200)` | 2,870,028,114 | 2,869,941,142 | -0.0030% |
| `jit_tailchain(20m)` | 454,624,117 | 454,647,503 | +0.0051% |

Every change was inside the approximately 0.02 percent measurement noise. Fib
and mutual-recursion CLIF output was byte-for-byte identical with facts on and
off.

Two mechanisms explain the result:

- erlc removes many provably true type tests before writing the `.beam`; and
- DREAM's unboxed lattice already bypasses tag guards on the hot integer paths.

The remaining fact uses occur mostly at cold entries and do not survive
amortization over the measured loops. Adding more consumers would duplicate
existing reasoning without improving the workload.

Detailed commands, dumps, and the rejected implementation recipes remain in
[the retained measurement](../runs/type-chunk-step2-2026-07-11.md).

## When to extend it

Do not add another fact consumer because the metadata makes it possible. Start
with a guard-dense workload where the existing compiler and lattice leave a
measurable cost. A candidate must show all of the following:

- the relevant guard remains in generated CLIF with facts disabled;
- enabling the proposed consumer removes that guard;
- hardware instruction counts improve outside measurement noise;
- cycles and wall time do not regress; and
- JIT/interpreter differentials remain identical with facts enabled, disabled,
  absent, and version-untrusted.

Potential consumers include tuple or atom tests, bitstring-unit alignment,
numeric upper bounds, and fixnum overflow proofs. They are leads, not queued
features.

## Verification

The maintained coverage checks that:

- real pinned-OTP fixtures populate the side table;
- `+no_type_opt` fixtures and untrusted chunk versions leave it empty;
- facts do not change the lowered instruction stream;
- a constructed proven-integer fact activates the JIT fast path and matches
  interpreter execution; and
- `DREAM_JIT_NO_TYPE_FACTS` provides a same-binary diagnostic comparison.

See the [`dreamvm-ir` scope](../../crates/dreamvm-ir.md) for the producer
contract and the [`dreamvm-jit-cranelift` scope](../../crates/dreamvm-jit-cranelift.md)
for current JIT admission and equivalence coverage.
