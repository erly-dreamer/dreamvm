# dreamvm-ir

Status: not started
Milestone: v0.1
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The Internal Representation layer for DREAM. Lowers the raw
`erly_beam_disasm::Instruction` stream -- produced at module-load time
by `dreamvm-loader` -- into a fixed-size, typed DREAM instruction shape.
Per decision-deck #5, instructions are fixed-size per variant; this costs
memory relative to a variable-length encoding but pays back at dispatch
time: the interpreter's match arms never need to secondary-dispatch on
operand shape. Each per-opcode lowering function validates the operand
list, looks up atoms through the module's atom table, resolves BIF
MFA-tuples to `BifRef` indices via the inventory, and converts raw label
indices to typed `Label` values. The output is a `DreamModule` -- the
post-lowering in-memory module shape that `dreamvm-interp` consumes
directly.

## Scope

- **`pub enum Instruction`** -- the fixed-size IR instruction. v0.1
  covers the opcode set required for the factorial run path (~15-20
  opcodes). Named variants:
  - `FuncInfo { module: AtomIndex, function: AtomIndex, arity: u32 }`
  - `Move { src: Term, dst: Register }`
  - `GcBif2 { fail: Label, live: u32, bif: BifRef, a: Term, b: Term, dst: Register }`
  - `IsEqExact { fail: Label, a: Term, b: Term }`
  - `IsInteger { fail: Label, src: Term }`
  - `SelectVal { src: Term, fail: Label, cases: Box<[(Term, Label)]> }`
  - `Call { arity: u32, label: Label }`
  - `CallOnly { arity: u32, label: Label }`
  - `CallExt { arity: u32, destination: ExtFunc }`
  - `CallExtOnly { arity: u32, destination: ExtFunc }`
  - `Allocate { stack_need: u32, live: u32 }`
  - `Deallocate { n: u32 }`
  - `Return`
  - `Label { id: u32 }` (marker; present in the instruction stream to
    support label-indexed dispatch table construction)
  - Additional arithmetic and guard opcodes as needed by the factorial
    path (e.g. `IsNonemptyList`, `GetList`, `PutList`, `TestHeap`).
  Variants outside the v0.1 set produce `IrError::UnsupportedOpcode` at
  decode time; they do not silently succeed.

- **`pub struct Register`** -- the in-VM register identifier. Two
  variants: `X(u32)` (X-register; one of 1024 per-process slots per
  decision-deck #4) and `Y(u32)` (Y-register; stack-frame slot allocated
  by `Allocate`/`Deallocate`). Wraps `erly_beam_disasm::Operand::XReg`
  and `Operand::YReg` after shape validation.

- **`pub struct Label(u32)`** -- a typed jump-target index. Produced by
  converting `erly_beam_disasm::Operand::Label(n)`. Label 0 is the
  "no-fail" sentinel; non-zero labels index the function's label table in
  `DreamModule`.

- **`pub struct ExtFunc { module: AtomIndex, function: AtomIndex, arity: u32 }`**
  -- a fully-resolved external call target, produced from
  `erly_beam_disasm::Operand::ExtFunc` after atom-table lookup.

- **`pub struct DreamFunction`** -- one function's lowered IR: a
  `Vec<Instruction>` plus the label-to-offset index table that the
  interpreter uses to resolve jump targets without a linear scan.

- **`pub struct DreamModule`** -- the post-lowering in-memory module.
  Contains: module name (`AtomIndex`), exports (`Vec<(AtomIndex, u32,
  Label)>`), the lowered function table (`Vec<DreamFunction>`), and the
  atom table slice used during lowering (held for the interpreter's atom
  identity checks). `DreamModule` derives `Debug`; the v0.1 success
  criterion requires a debug-printable module.

- **`pub fn decode(module: &ModuleRepr) -> Result<DreamModule, IrError>`**
  -- the canonical lowering entry point. Calls `erly_beam_disasm::
  disassemble` on the raw code bytes from `ModuleRepr`, then runs the
  per-opcode lowering pass over the resulting `Disassembly`. Returns
  `IrError` on any operand shape mismatch, unknown opcode, out-of-range
  label, or atom-table miss.

- **Per-opcode lowering functions** (module-private, tested via `decode`):
  each validates the `args: Vec<Operand>` shape for its opcode, rejects
  unexpected arities or tag combinations, and produces the typed
  `Instruction` variant. Specifically:
  - `Operand::Atom(Some(atom))` becomes `AtomIndex` after intern through
    the module's atom table; `Operand::Atom(None)` (the nil atom) is an
    error at positions that require a named atom.
  - `Operand::ExtFunc { module, function, arity }` is looked up in the
    inventory-built BIF table to produce `BifRef`; if not found it
    becomes an `ExtFunc` call target.
  - `Operand::Label(n)` becomes `Label(n)`.
  - `Operand::XReg(n)` / `Operand::YReg(n)` become `Register::X(n)` /
    `Register::Y(n)`.
  - Unknown or mis-shaped operand combinations produce
    `IrError::OperandMismatch`.

- **`pub enum IrError`** -- the error type. Variants include:
  `UnsupportedOpcode { op: String }`, `OperandMismatch { op: String,
  position: usize, expected: &'static str, got: String }`,
  `LabelOutOfRange { label: u32 }`, `AtomTableMiss { index: u32 }`,
  `DisasmError(erly_beam_disasm::DisasmError)`. Derives `thiserror::Error`.

## Out of scope

### Out of domain

- **Bytecode interpretation.** Executing `Instruction` values is
  `dreamvm-interp`. `dreamvm-ir` produces the IR; it does not run it.
- **JIT lowering.** Lowering `DreamModule` to Cranelift IR is
  `dreamvm-jit-cranelift`, landing at v0.4. The fixed-size `Instruction`
  shape is deliberately JIT-friendly (no secondary operand dispatch
  needed in the Cranelift lowering pass), but that pass is not here.
- **Load-time spec checking and type annotation.** Spec-aware validation
  against `erly-types` lands with `dreamvm-types` at v0.4. `dreamvm-ir`
  carries the raw `Type`-chunk index from `erly_beam_disasm::Operand::
  TypedReg` without interpreting it; the type lattice query is out of
  domain for this crate.
- **Raw `.beam` IFF parsing and Code-chunk decoding.** That is
  `dreamvm-loader` (IFF chunks) and `erly-beam-disasm` (compact-term
  operand decoding). `dreamvm-ir` consumes `ModuleRepr` and
  `erly_beam_disasm::Disassembly`; it does not touch raw bytes.

### Deferred (with engineering reason)

- **Full BEAM opcode coverage.** v0.1 ships ~15-20 opcodes covering the
  factorial path. Complete opcode coverage lands incrementally through
  v0.2-v0.5 as each feature surface (process spawn, exception handling,
  binary operations, ETS, distribution) requires it. *Engineering
  reason:* each opcode also needs an interpreter implementation in
  `dreamvm-interp`; lowering an opcode ahead of its interpreter arm
  produces dead IR that cannot be tested for correctness. Coverage grows
  in lockstep with the interpreter.
- **`RegisterFile` type.** Decision-deck #4 defines
  `RegisterFile { x: [Term; 1024], y: SmallVec<[Term; 16]> }` as a
  process-level structure. `dreamvm-ir` names `Register` variants but
  does not own or allocate the register file; that lives in
  `dreamvm-interp`'s `Process` type, which has the process-lifetime
  context. *Engineering reason:* `RegisterFile` allocation requires the
  heap and process model introduced in `dreamvm-interp` at v0.1 and
  `dreamvm-gc` at v0.2; a dependency here would invert the layer order.

## Definition of done (v0.1)

- `Instruction`, `Register`, `Label`, `ExtFunc`, `DreamFunction`,
  `DreamModule`, and `IrError` types defined and public.
- `decode()` succeeds on `factorial.beam`; the resulting `DreamModule`
  is debug-printable and the instruction sequence is inspectable.
- All opcodes in the v0.1 factorial path are covered; any other opcode
  produces `IrError::UnsupportedOpcode` rather than panicking or
  silently succeeding.
- Real-fixture test: `decode(load_beam("factorial.beam"))` succeeds,
  round-trips through `Debug`, and the instruction count matches a known
  value committed in the test.
- Differential oracle: the lowered instruction sequence for
  `factorial.beam` matches a golden `DreamModule` `Debug` snapshot
  committed under `crates/dreamvm-ir/tests/fixtures/factorial_ir.snap`.
  Snapshot regenerated via `cargo xtask gen-ir-golden`.
- Per-opcode unit tests: constructed `erly_beam_disasm::Instruction`
  inputs exercise each lowering function's operand shape validation,
  including malformed-input paths.
- Scope doc bumped to `Status: ready` after the release-readiness walk
  per ADR 0005.

## Performance budget

- **`decode()` per module:** <100us for a small module (factorial-class,
  ~5 functions, ~50 instructions). <10ms for a Phoenix.Endpoint-class
  module (~500 functions, ~5000 instructions). Measured in a
  `criterion`-based benchmark under `crates/dreamvm-ir/benches/`.
- The hot-path cost of reading `Instruction` values in the interpreter
  dispatch loop is `dreamvm-interp`'s concern; `dreamvm-ir`'s budget is
  decode time only.
- Memory: the fixed-size instruction encoding costs more than a
  variable-length alternative. At the scale of a small module this is
  negligible; at Phoenix scale it is measurable but acceptable
  (decision-deck #5 documents the trade-off explicitly).

## Test strategy

- **Real fixtures:** `factorial.beam` from `dreamvm-test-fixtures`.
  `decode()` tested end-to-end; output asserted against the golden
  snapshot. Additional fixtures added per-milestone as opcode coverage
  grows.
- **Constructed-input tests:** per-opcode lowering functions exercised
  with hand-built `erly_beam_disasm::Instruction` values. Each test
  covers the happy path and at least one malformed-operand path
  (wrong tag, wrong arity, out-of-range index). Lives in
  `crates/dreamvm-ir/tests/`.
- **Differential oracle:** golden `DreamModule` snapshot committed at
  `crates/dreamvm-ir/tests/fixtures/factorial_ir.snap`. Regenerated via
  `cargo xtask gen-ir-golden`; committed regeneration is a PR gate.
  The oracle pins the exact instruction sequence, operand values, and
  label offsets so any decode regression is immediately visible.

## Runtime stance

Sans-io. Pure data transformation: bytes in (via `ModuleRepr` and
`erly_beam_disasm::Disassembly`), typed IR out. No `tokio`, no
`async-std`, no I/O of any kind. Per ADR 0002, IR/bytecode tier.

## Dependencies

- `dreamvm-loader` (workspace dep). Provides `ModuleRepr` -- the input
  to `decode()`.
- `dreamvm-term` (workspace dep). `Term`, `AtomIndex`, `BifRef` appear
  in `Instruction` operand positions.
- `erly-beam-disasm` (workspace path dep). `Disassembly`, `Function`,
  `Instruction`, `Operand` -- the raw source consumed by the lowering
  pass.
- `thiserror` (workspace dep). `IrError` derive.
- `smallvec` (workspace dep). Used internally for small operand lists;
  not exposed in the public API at v0.1.

## Open questions

- **`SelectVal` cases as `Box<[(Term, Label)]>` vs `Vec`.** The
  fixed-size-per-instruction constraint is bent slightly here: `SelectVal`
  carries a heap-allocated slice because the case count is variable.
  Alternatives: cap the list at a compile-time constant and store inline;
  or treat `SelectVal` as a meta-instruction that references a separately
  stored case table. Deferred to v0.2 when benchmarking can inform the
  decision; the heap allocation is acceptable at v0.1 scale.
- **Atom interning during `decode()`.** Currently `decode()` takes
  `AtomIndex` values directly from `ModuleRepr`'s pre-built atom table.
  If `dreamvm-atom-table` moves to a global intern model before v0.2,
  the lowering pass will need a `&mut AtomTable` parameter. Coordinate
  with `dreamvm-atom-table` scope doc before the interface changes.
- **`DreamModule` ownership model.** `dreamvm-interp` borrows
  `DreamModule` for the lifetime of execution; hot reload (v0.3+) will
  need concurrent access. The v0.1 model is simple ownership with no
  sharing. The right sharing primitive (Arc, epoch-based reclamation,
  BEAM-style two-generation model) is a v0.3 decision; `dreamvm-ir`
  should not pre-commit to an ownership shape that blocks it.
