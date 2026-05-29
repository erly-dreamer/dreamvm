# dreamvm-ir

Status: ready
Milestone: v0.2 (new opcodes for process model at C1); v0.4 (function_at_ip for stacktrace, G2-main); v0.5 (A1 binary-match lowering: BsMatch command list, BsStartMatch3, BsGetPosition/BsSetPosition, BsMatchCommand + BsFieldFlags; A2 binary-construction lowering: BsCreateBin + BsConstructSegment; A3 float-arithmetic lowering: FReg operand kind + Fconv/FmoveToFReg/FmoveFromFReg/Fadd/Fsub/Fmul/Fdiv/Fnegate)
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
MFA-tuples to `BifRef` indices via the `BifResolver` trait, and converts
raw label indices to typed `Label` values. The output is a `DreamModule` --
the post-lowering in-memory module shape that `dreamvm-interp` consumes
directly.

## Scope

- **`pub enum Instruction`** -- the fixed-size IR instruction. v0.1
  covers the opcode set required for the five fixture modules (factorial,
  arith, compare, guards, exceptions). Each variant carries its operands
  as typed Rust fields, not a variable-length operand list. Named variants:
  - `FuncInfo { module: AtomIndex, function: AtomIndex, arity: u32 }`
  - `Label { n: u32 }` -- label marker in the flat instruction stream
  - `Line { index: u32 }` -- source location hint; carried raw
  - `Move { src: Operand, dst: Register }`
  - `GcBif2 { fail: Label, live: u32, bif: BifRef, a: Operand, b: Operand, dst: Register }`
  - `GcBif1 { fail: Label, live: u32, bif: BifRef, a: Operand, dst: Register }`
  - `Bif2 { fail: Label, bif: BifRef, a: Operand, b: Operand, dst: Register }`
  - `Bif1 { fail: Label, bif: BifRef, a: Operand, dst: Register }`
  - `IsEqExact { fail: Label, a: Operand, b: Operand }`
  - `IsGe { fail: Label, a: Operand, b: Operand }`
  - `IsInteger { fail: Label, src: Operand }`
  - `IsAtom { fail: Label, src: Operand }`
  - `SelectVal { src: Operand, fail: Label, cases: Vec<(Term, Label)> }`
  - `Call { arity: u32, label: Label }`
  - `CallOnly { arity: u32, label: Label }` (also handles `call_last`; see below)
  - `CallExt { arity: u32, dest: ExtFunc }`
  - `CallExtOnly { arity: u32, dest: ExtFunc }` (also handles `call_ext_last`; see below)
  - `Allocate { stack_need: u16, live: u16 }`
  - `Deallocate { n: u16 }`
  - `Return`

  The `call_last` opcode lowers as `Deallocate { n }` followed by
  `CallOnly { arity, label }`, making the frame cleanup explicit in the IR.
  Similarly `call_ext_last` lowers as `Deallocate { n }` + `CallExtOnly`.

  Operand positions that may hold either a register or an immediate value
  use `Operand` (see below), not raw `Term`. This is required: a raw `Term`
  cannot carry an X-register reference.

  Variants outside the v0.1 set produce `IrError::UnsupportedOpcode` at
  lowering time; they do not silently succeed.

- **`pub enum Operand`** -- an IR source operand.
  - `Literal(Term)` -- a resolved literal value (integer, atom, nil, etc.)
  - `Register(Register)` -- an X or Y register reference

- **`pub enum Register`** -- the in-VM register identifier.
  - `X(u16)` -- X-register (argument / result / temporaries)
  - `Y(u16)` -- Y-register (stack-frame locals, allocate/deallocate)
  Wraps `erly_beam_disasm::Operand::XReg` and `Operand::YReg` after
  shape validation.

- **`pub struct FReg(pub u32)`** -- a floating-point register reference
  (`{fr,N}`). Distinct from `Register` because float registers address BEAM's
  separate float-register bank and hold raw IEEE-754 doubles, not boxed
  `Term`s. Used only by the float-arithmetic family (below). Wraps
  `erly_beam_disasm::Operand::FloatReg` after shape validation. (v0.5 A3)

- **Float-arithmetic instructions** (v0.5 A3). The OTP-28 float-opcode family,
  lowered from the genop forms `fconv/2` (97), `fmove/2` (96), `fadd/4` (98),
  `fsub/4` (99), `fmul/4` (100), `fdiv/4` (101), `fnegate/3` (102):
  - `Fconv { src: Operand, dst: FReg }` -- term -> FR (badarith on non-number).
  - `FmoveToFReg { src: Operand, dst: FReg }` -- the `fload` direction of
    `fmove`: float literal / float-holding register -> FR.
  - `FmoveFromFReg { src: FReg, dst: Register }` -- the `fstore` direction:
    FR -> X/Y register, boxing a `Repr::Float`.
  - `Fadd`/`Fsub`/`Fmul`/`Fdiv { fail: Label, a: FReg, b: FReg, dst: FReg }`.
  - `Fnegate { fail: Label, src: FReg, dst: FReg }`.

  `fmove` is one opcode in the bytecode with two directions; lowering
  disambiguates by inspecting which operand is a `FloatReg` (OTP's
  `ops.tab:1337-1338` `fload`/`fstore` split). A `fmove` with float registers
  on both sides (or neither) is rejected with `IrError::OperandMismatch`.
  Lowering also gained a `DisasmOperand::Float` arm in `lower_operand_val`
  (float literals appear only as float-op sources). The per-op `badarith`
  finite-check lives in the interpreter, not the IR; the `fail` labels are
  always `Label::NO_FAIL` from the OTP 24+ compiler (float ops trap rather
  than branch). See `docs/crates/dreamvm-interp.md` for the execution model.

- **`pub struct Label(pub u32)`** -- a typed jump-target index. Labels
  appear in the flat instruction stream as `Instruction::Label` markers.
  `DreamModule::label_offsets` maps each `Label` to its offset in the
  flat `instructions` vector. Label 0 is the "no-fail" sentinel
  (`Label::NO_FAIL`); non-zero labels are verified to exist in
  `label_offsets` before `lower()` returns.

- **`pub struct ExtFunc { module: AtomIndex, function: AtomIndex, arity: u32 }`**
  -- a fully-resolved external call target, produced from
  `erly_beam_disasm::Operand::ExtFunc` after atom-table lookup.

- **`pub struct FunctionIr`** -- per-function metadata for the lowered IR.
  Contains: `name: AtomIndex`, `arity: u32`, `entry: Label` (the label
  marking this function's entry point).

- **`pub struct DreamModule`** -- the post-lowering in-memory module.
  Contains: `name: AtomIndex`, `functions: Vec<FunctionIr>` (per-function
  metadata in code order), `instructions: Vec<Instruction>` (all
  instructions from all functions, concatenated in code order), and
  `label_offsets: HashMap<Label, usize>` (built during lowering; the
  interpreter uses this for jump dispatch). This flat-module design is
  optimal for the interpreter's hot dispatch path: a single index into
  `instructions` advances the program counter; no per-function boundary
  crossing is needed. `DreamModule` derives `Debug`.

- **`pub fn lower(module: &ModuleRepr, atom_lowerer: &impl AtomLowerer, bif_resolver: &impl BifResolver) -> Result<DreamModule, IrError>`**
  -- the canonical lowering entry point. Walks `module.functions`, maps
  each `erly_beam_disasm::Instruction` to a DREAM `Instruction` variant,
  validates operand shapes, assembles the flat instruction vector with a
  `Label -> offset` index, and verifies all label references. Returns
  `IrError` on any operand shape mismatch, unknown opcode, unresolved BIF
  MFA, or dangling label reference.

- **`pub trait AtomLowerer`** -- trait for interning atoms at lowering time.
  Converts an `erly_symbols::Atom` reference into a DREAM `AtomIndex`.
  The canonical implementor is `dreamvm_atom_table::AtomTable` (via a
  wrapper).

- **`pub trait BifResolver`** (re-exported from `dreamvm-term`) -- trait for
  resolving BIF MFA triples to `BifRef` indices. Defined in `dreamvm-term`
  (layer 4) so both `dreamvm-ir` and `dreamvm-bif-erlang` can use it
  without a sibling-layer dependency. The canonical implementor is
  `dreamvm_bif_erlang::BifTable`.

- **Per-opcode lowering functions** (module-private, tested via `lower`):
  each validates the `args: Vec<Operand>` shape for its opcode, rejects
  unexpected arities or tag combinations, and produces the typed
  `Instruction` variant. Specifically:
  - `Operand::Atom(Some(atom))` becomes `AtomIndex` after intern through
    the module's atom table; `Operand::Atom(None)` (the nil atom) maps
    to `Term::Nil`.
  - `Operand::ExtFunc` in BIF operand position is resolved via
    `bif_resolver.resolve_bif(module, function, arity)`; unknown MFA
    produces `IrError::UnknownBif`. In non-BIF positions (call_ext* etc.)
    it becomes an `ExtFunc` call target.
  - `Operand::Label(n)` becomes `Label(n)`.
  - `Operand::XReg(n)` / `Operand::YReg(n)` become `Register::X(n)` /
    `Register::Y(n)`.
  - `Operand::Integer(i64)` becomes a `Repr::Int` literal.
    `Operand::BigInteger(erly_etf::BigInt)` -- the inline `i`-tag spill for
    integer literals wider than `i64` (e.g. `1 bsl 100`, crypto/ns constants,
    `X + 2^64`) -- becomes a full-precision `Repr::BigInt` literal via the
    shared `bigint_to_term` bridge (`erly_etf::BigInt` sign + little-endian
    base-256 digits -> `num_bigint::BigInt::from_bytes_le` -> `Term::bigint`,
    which eager-demotes back to `Repr::Int` when the value fits `i64`). This
    is the same bridge the `LitT` ETF-literal path (`E::BigInt`) uses, so the
    inline and literal-table bignum paths normalise identically. (v0.5 A5;
    the wide-inline path was unreachable until erly-beam-disasm grew the
    `BigInteger` variant -- it previously raised `IntegerTooWide`.)
  - Unknown or mis-shaped operand combinations produce
    `IrError::OperandMismatch`.

- **`pub enum IrError`** -- the error type. Variants:
  - `UnsupportedOpcode(erly_beam_disasm::Opcode)` -- opcode not in the
    v0.1 set
  - `OperandMismatch { opcode: Opcode, reason: String }` -- wrong operand
    shape
  - `Disasm(#[from] erly_beam_disasm::DisasmError)` -- disassembler error
  - `UnknownBif { module: AtomIndex, function: AtomIndex, arity: u32 }` --
    BIF MFA not registered in the resolver
  - `LabelOutOfRange { label: u32 }` -- a label reference in an
    instruction does not appear in `label_offsets`
  Derives `thiserror::Error`.

### Binary-match lowering (v0.5 A1)

- **`pub enum BsMatchCommand`** -- one command in a `bs_match` command
  list, decoded from the flat operand sequence per
  `resolve_bs_match_commands` (`lib/compiler/src/beam_disasm.erl:1462`):
  `EnsureAtLeast`, `EnsureExactly`, `Integer`, `Binary` (size `Option<u64>`;
  `None` = `all`), `Eq` (literal compare), `Skip`, `GetTail`
  (`{Live, Unit, Dst}` per `beam_ssa_codegen.erl:2865`).
- **`pub struct BsFieldFlags`** -- `little`/`signed`/`native`, decoded from
  the raw `BSF_*` bitfield (`erl_bits.h:461-465`); the interpreter maps it
  onto `dreamvm_term::FieldFlags`.
- `Instruction::BsMatch` now carries `commands: Vec<BsMatchCommand>` (the
  v0.4 stub discarded the command list). New `Instruction` variants:
  `BsStartMatch3 { fail, src, live, dst }` (the form OTP 28 `.beam` files
  emit), `BsGetPosition { ctx, dst, live }`, `BsSetPosition { ctx, pos }`.
  `BsStartMatch4` and `BsGetTail` are unchanged in shape.

### Binary-construction lowering (v0.5 A2)

- **`pub enum BsConstructSegment`** -- one segment in a `bs_create_bin`
  construction list, decoded from the flat 6-operand groups
  `[Type, Seg, Unit, Flags, Val, Size]` per `resolve_bs_create_bin_list`
  (`lib/compiler/src/beam_disasm.erl:1444`) and `bs_args`
  (`beam_ssa_codegen.erl:1908`): `Integer`, `Binary` (size `Option<Operand>`;
  `None` = `all`), `Utf8`, `Utf16`, `Utf32`, `Float`, `String` (literal
  bytes, upgraded from the StrT chunk by the erly resolve pass), and
  `Append` (covers both `append` and `private_append`). The `Seg` index is
  JIT-only and dropped; `signed` is meaningless for construction and is not
  carried (the compiler omits it from `bs_create_bin` segments).
- New `Instruction` variant
  `BsCreateBin { fail, alloc, live, unit, dst, segments }`. The size operand
  in `Integer`/`Binary`/`Float` is kept as an `Operand` (a literal count or
  a register holding one), so a runtime size like `<<Len:16, ...>>` lowers
  cleanly.
- **Verified against OTP 28.3:** binary construction emits *only*
  `bs_create_bin`; the legacy `bs_init`/`bs_put*` family is absent, so no
  lowering arms for it exist.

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

- **Full BEAM opcode coverage.** v0.1 ships the opcodes covering the
  five fixture modules (factorial, arith, compare, guards, exceptions).
  Complete opcode coverage lands incrementally through v0.2-v0.5 as each
  feature surface (process spawn, exception handling, binary operations,
  ETS, distribution) requires it. *Engineering reason:* each opcode also
  needs an interpreter implementation in `dreamvm-interp`; lowering an
  opcode ahead of its interpreter arm produces dead IR that cannot be
  tested for correctness. Coverage grows in lockstep with the interpreter.
- **`RegisterFile` type.** Decision-deck #4 defines
  `RegisterFile { x: [Term; 1024], y: SmallVec<[Term; 16]> }` as a
  process-level structure. `dreamvm-ir` names `Register` variants but
  does not own or allocate the register file; that lives in
  `dreamvm-interp`'s `Process` type, which has the process-lifetime
  context. *Engineering reason:* `RegisterFile` allocation requires the
  heap and process model introduced in `dreamvm-interp` at v0.1 and
  `dreamvm-gc` at v0.2; a dependency here would invert the layer order.
- **`SelectVal` case table as `Box<[(Term, Label)]>`.** Currently uses
  `Vec<(Term, Label)>` because the case count is variable. The
  fixed-size constraint is bent here: `SelectVal` carries a heap
  allocation. *Engineering reason:* picking between inline storage,
  boxed slice, or a separately-stored case table requires
  representative workloads to measure dispatch cost; the v0.1 fixtures
  exercise `SelectVal` only at trivial case counts. The decision lands
  at v0.2 alongside the criterion harness and the broader opcode
  coverage that brings realistic case-table sizes into the picture.
- **`deallocate` / `call_*_last` reduction cost.** OTP charges a single
  reduction for `i_call_last` (`DISPATCH_REL` decrements `FCALLS` once;
  `instrs.tab` `deallocate` adjusts only the stack pointer and never
  dispatches). DREAM splits `call_last` / `call_ext_last` into a
  `Deallocate` plus a `CallOnly` IR instruction, and `StandardCost`
  charges one reduction per IR instruction -- so the split currently
  costs two reductions where OTP costs one. *Engineering reason:* the
  fix (making `Deallocate` zero-cost in the cost model) belongs to the
  reduction-accounting / BIF-trapping sub-project, which is being landed
  as one coherent piece rather than piecemeal. Threading a per-instruction
  cost adjustment now -- ahead of that work -- would be an isolated tweak
  to a model that the sub-project will revisit wholesale. Tracked there.
  OTP source: `erts/emulator/beam/emu/instrs.tab` (deallocate) +
  `macros.tab` (`DISPATCH` decrements `FCALLS`).
- **`allocate_heap` heap_need.** The `allocate_heap` opcode carries a
  `HeapNeed` word that drives OTP's pre-call heap-growth check
  (`instrs.tab` `AH` / `NeedHeap`). DREAM's lowering currently discards
  that operand: the IR has no `AllocateHeap` variant, so a future GC
  cannot perform the pre-allocation heap check at the `allocate_heap`
  site. `TestHeap` already carries `heap_need` for the parallel case.
  *Engineering reason:* the heap-need value is only actionable once the
  allocation-pressure GC trigger lands, which is part of the same
  reduction-accounting / allocation-pressure sub-project (GC is deferred
  to that coherent piece). Adding an `AllocateHeap` IR variant whose
  `heap_need` no consumer reads would be an unused field pre-1.0 -- the
  exact shape the simplicity discipline deletes. Lands with the GC
  trigger work. OTP source: `erts/emulator/beam/emu/instrs.tab` (`AH`).

## Definition of done (v0.1)

- `Instruction` (with `Operand` and `Register` as operand types),
  `Label`, `ExtFunc`, `FunctionIr`, `DreamModule`, `AtomLowerer`,
  `BifResolver` (re-export from `dreamvm-term`), and `IrError` types
  defined and public.
- `lower()` succeeds on all five fixture modules; the resulting
  `DreamModule` is debug-printable and the instruction sequence is
  inspectable.
- All opcodes in the five-fixture path are covered; any other opcode
  produces `IrError::UnsupportedOpcode` rather than panicking or
  silently succeeding.
- Real-fixture tests: all five `.beam` fixtures lower without error;
  factorial-specific structural assertions (function count, instruction
  count, presence of IsEqExact/GcBif2/Call/Return) pass.
- Golden snapshot: the lowered instruction sequence for `factorial.beam`
  matches `crates/dreamvm-ir/tests/fixtures/factorial_ir.snap`. The
  snapshot uses stable atom-name rendering (not hash-derived AtomIndex
  values) and pins BifRef indices to the sequential BIF_REGISTRY positions
  from `dreamvm-bif-erlang`.
- Per-opcode unit tests: constructed `erly_beam_disasm::Instruction`
  inputs exercise each lowering function's operand shape validation,
  including malformed-input paths.
- BIF resolver integration: `lower()` takes `&impl BifResolver`; unknown
  BIF MFA returns `IrError::UnknownBif`; `dreamvm-bif-erlang::BifTable`
  implements `BifResolver`.
- Label bounds checking: all label references in the lowered stream are
  verified to exist in `label_offsets`; dangling references return
  `IrError::LabelOutOfRange`.
- Scope doc bumped to `Status: ready` after the release-readiness walk
  per ADR 0005.

## Performance budget

- **`lower()` per module:** <100us for a small module (factorial-class,
  ~5 functions, ~50 instructions). <10ms for a Phoenix.Endpoint-class
  module (~500 functions, ~5000 instructions). Not measured at v0.1;
  the criterion harness under `crates/dreamvm-ir/benches/` lands at
  v0.2 alongside the v0.2 opcode-coverage expansion that will exercise
  realistic application-module sizes. The factorial-class lowering
  pass is dominated by per-opcode `match` arms; the numeric bound is
  a projection, not a measurement.
- The hot-path cost of reading `Instruction` values in the interpreter
  dispatch loop is `dreamvm-interp`'s concern; `dreamvm-ir`'s budget is
  decode time only.
- Memory: the fixed-size instruction encoding costs more than a
  variable-length alternative. At the scale of a small module this is
  negligible; at Phoenix scale it is measurable but acceptable
  (decision-deck #5 documents the trade-off explicitly). Memory cost
  not measured at v0.1.

## Test strategy

- **Real fixtures:** five `.beam` files from `dreamvm-test-fixtures`.
  `lower()` tested end-to-end on all five; factorial-specific structural
  assertions verify function count, instruction count, and key instruction
  variants. Additional fixtures added per-milestone as opcode coverage
  grows.
- **Constructed-input tests:** per-opcode lowering functions exercised
  with hand-built `erly_beam_disasm::Instruction` values. Each test
  covers the happy path and at least one malformed-operand path
  (wrong tag, wrong arity, out-of-range index). Lives in
  `crates/dreamvm-ir/tests/`.
- **Golden snapshot (regression detection):** golden `DreamModule`
  snapshot committed at `crates/dreamvm-ir/tests/fixtures/factorial_ir.snap`.
  Regenerated via `DREAMVM_UPDATE_SNAPSHOT=1 cargo test`; committed
  regeneration is a PR gate. The snapshot pins the exact instruction
  sequence, operand values, BifRef indices, and label offsets so any
  lowering regression is immediately visible. This is a regression
  detector, not a differential oracle against C BEAM: per ADR 0008:85-89,
  the IR's internal shape is DREAM-specific, so an oracle would compare
  DREAM against its own model -- which is circular and therefore not
  applicable here.

## Runtime stance

Sans-io. Pure data transformation: bytes in (via `ModuleRepr` and
`erly_beam_disasm::Disassembly`), typed IR out. No `tokio`, no
`async-std`, no I/O of any kind. Per ADR 0002, IR/bytecode tier.

## Dependencies

- `dreamvm-loader` (workspace path dep). Provides `ModuleRepr` -- the
  input to `lower()`.
- `dreamvm-term` (workspace path dep). `Term`, `AtomIndex`, `BifRef`,
  and `BifResolver` appear in `Instruction` operand positions or the
  `lower()` signature.
- `erly-beam-disasm` (workspace path dep). `Disassembly`, `Function`,
  `Instruction`, `Operand` -- the raw source consumed by the lowering
  pass.
- `thiserror` (workspace dep). `IrError` derive.

## Open questions

- **`SelectVal` cases as `Vec<(Term, Label)>`.** The fixed-size-per-
  instruction constraint is bent here: `SelectVal` carries a heap-
  allocated Vec because the case count is variable. Alternatives: cap
  the list at a compile-time constant and store inline; or treat
  `SelectVal` as a meta-instruction referencing a separately stored case
  table. Deferred to v0.2 when benchmarking can inform the decision.
- **Atom interning during `lower()`.** Currently `lower()` takes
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
