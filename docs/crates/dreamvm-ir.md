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

- **`pub enum Instruction`** -- the fixed-size IR instruction. The opcode
  set has grown well past the original v0.1 five-fixture seed (factorial,
  arith, compare, guards, exceptions) to cover the process model (v0.2),
  the stacktrace and exception surfaces (v0.4), and binary match/
  construction plus float arithmetic (v0.5); see the milestone line and
  the dedicated binary/float sections below. Each variant carries its
  operands as typed Rust fields, not a variable-length operand list.
  Representative variants:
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
  - `SelectVal { src: Operand, fail: Label, cases: Vec<(OffHeapTerm, Label)> }`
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

  Opcodes the lowerer does not yet handle produce
  `IrError::UnsupportedOpcode` at lowering time; they do not silently
  succeed. The handled set spans the v0.2-v0.5 surfaces above (process
  model, exceptions, binary match/construction, float arithmetic); the
  remaining gap is full BEAM opcode coverage, tracked under Deferred.

- **`pub enum Operand`** -- an IR source operand.
  - `Literal(OffHeapTerm)` -- a resolved, process-independent literal value
    (integer, atom, nil, etc.)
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
  instructions from all functions, concatenated in code order),
  `label_offsets: HashMap<Label, usize>` (built during lowering; the
  interpreter uses this for jump dispatch), `metadata: ModuleMetadata`
  (reflection metadata from the module's chunks; see below), and
  `line_map: LineMap` (source-location index; see below). This
  flat-module design is optimal for the interpreter's hot dispatch path:
  a single index into `instructions` advances the program counter; no
  per-function boundary crossing is needed. `DreamModule` derives `Debug`.
  - **`pub fn function_at_ip(&self, ip: usize) -> Option<&FunctionIr>`** --
    resolves an instruction-pointer offset to its containing function. Uses
    a `FuncInfo` fast path with a largest-entry-label fallback. The
    stacktrace-capture path in `dreamvm-interp` calls this at exception-
    raise time.
  - **`pub fn location_at_ip(&self, ip: usize) -> Option<ResolvedLocation>`**
    -- resolves the `{file, line}` source location active at an instruction
    offset, via the module's `line_map`. The stacktrace builder in
    `dreamvm-interp` calls this per frame to populate the OTP-faithful
    `[{file, F}, {line, L}]` Loc slots. `None` for a module compiled without
    a `Line` chunk (`+slim`) or an `ip` before the first `line` marker.
  - **`pub fn resolve_function(&self, name: &AtomIndex, arity: u32) ->
    Option<usize>`** -- resolves a target `(name, arity)` to its entry
    instruction offset (the combined `functions.find` + `label_offsets`
    probe), the single resolution point for all cross-module call dispatch
    in the interpreter (`call_ext`, `call_ext_only`, `apply`, `apply_last`,
    and the by-name dispatch helpers). Backed by a lazily-built `(name,
    arity) -> entry_ip` cache (a private `OnceLock` field, `function_index`)
    using `rustc_hash` over canonical `AtomIndex` keys: the first call into a
    module builds the index O(n), every later call is a single hash probe O(1).
    The cache derives purely from `functions` + `label_offsets` (immutable after
    lowering), so it never goes stale and needs no maintenance at the
    struct-literal sites; `with_defaults` and `lower()` initialise it empty.
    Replaces the per-call linear scan the dispatch ops used to run, about 10x
    faster per call on a 200-function module (see `docs/crates/dreamvm-interp.md`,
    "Performance budget"). First-wins on duplicate `(name, arity)`, matching the prior
    `Iterator::find` semantics.
  - **`pub fn select_val_index_lookup(&self, ip: usize, value: &Term) ->
    Option<Option<Label>>`**, looks up a large `select_val` through the
    module's compact dense-small-integer index when one exists. The index is
    built during `DreamModule` construction only for case tables with at
    least 16 small-integer cases and a bounded integer span; small,
    non-integer, or sparse tables keep the interpreter's linear scan. The
    outer `Option` distinguishes "no index for this instruction" from "index
    exists but value missed", so the interpreter preserves the old fallback
    and fail-label semantics. Duplicate case values keep first-match
    behavior because the index stores only the first label for each value.
  - **`pub fn jit_skip_get(&self, ip: usize) -> bool` / `pub fn
    jit_skip_mark(&self, ip: usize)`** -- the per-module JIT skip bitmap
    (a private `jit_skip: OnceLock<Arc<[AtomicBool]>>` field, one bit per
    instruction). `dreamvm-interp`'s hot call opcodes (`op_call` /
    `op_call_only` / `op_call_ext`, under `cfg(unsafe-jit)`) mark a call
    site whose callee the leaf JIT declared `InterpreterOnly`, then skip the
    compile-attempt prelude on every later call to it via `jit_skip_get`
    (one relaxed atomic load). The bitmap is lazily allocated on the first
    `jit_skip_mark` (empty/untouched in non-JIT builds -- the marks only
    fire under `cfg(unsafe-jit)`) and shared across schedulers; the skip
    decision is monotone so `Relaxed` ordering suffices. A plain data field
    (no dependency on the JIT crate -- `dreamvm-ir` is a foundation crate);
    a stale flag after code reload just denies the JIT to a function, which
    the interpreter runs correctly. Replaces the interpreter's former
    thread-local `RefCell<HashSet<(module_ptr, ip)>>+FxHash` skip cache
    (2026-07-02; see `docs/perf/experiments/jit-net-win.md`).

- **`pub struct ModuleMetadata`** -- module reflection metadata populated
  by `lower()` from the Attr/CInf/ExpT chunks. Public fields: `exports:
  Vec<(AtomIndex, u32)>` (the export list), `attributes: Option<Term>` and
  `compile: Option<Term>` (the decoded Attr/CInf ETF terms, or `None` when
  the chunk is absent), and `md5: [u8; 16]` (the module's compiled MD5).

- **`pub struct LineMap`** -- sparse source-location index built by `lower()`
  from the `.beam` `Line` chunk (resolved per `line` opcode by
  `erly-beam-disasm`). Stores one `(instruction_offset, file, line)` entry per
  `line` opcode, sorted by offset, with file names interned. `location_at_ip`
  binary-searches for the most-recent marker at or before an offset --
  matching BEAM semantics, where a `line` opcode precedes the instructions it
  covers. File names are the module source basename (`<module>.erl` fallback
  for `+deterministic` builds whose `CInf` `source` is stripped, mirroring
  OTP's load-time derivation). Empty for a module compiled without a `Line`
  chunk (`+slim`) or hand-synthesised in a test. Consumed by
  `dreamvm-interp`'s `build_stacktrace_term` to emit OTP-faithful
  `{M, F, A, [{file, F}, {line, L}]}` frames. Companion type:
  `pub struct ResolvedLocation { file: String, line: u32 }`.

- **`pub fn lower(module: &ModuleRepr, atom_lowerer: &impl AtomLowerer, bif_resolver: &impl BifResolver) -> Result<DreamModule, IrError>`**
  -- the canonical lowering entry point. Walks `module.functions`, maps
  each `erly_beam_disasm::Instruction` to a DREAM `Instruction` variant,
  validates operand shapes, assembles the flat instruction vector with a
  `Label -> offset` index, and verifies all label references. Returns
  `IrError` on any operand shape mismatch, unknown opcode, unresolved BIF
  MFA, or dangling label reference.

- **`pub fn opcode_name(opcode: u32) -> &'static str`** -- maps a BEAM
  genop number to its canonical name (per `genop.tab`). A diagnostic helper
  for error messages and tracing; the lowerer matches on the disassembler's
  resolved opcode name, not this table.

- **`pub trait AtomLowerer`** -- trait for interning atoms at lowering time.
  Converts an `erly_symbols::Atom` reference into a DREAM `AtomIndex`
  (which wraps the canonical `erly_symbols` atom identity per ADR 0004;
  the trait does not fork the identity type). The canonical implementor is
  `dreamvm_atom_table::AtomTable` (via a wrapper). Two interning entry
  points draw the resilience boundary (`docs/stewardship/resilience.md`)
  between the by-construction runtime path and the loader / user-bytecode
  path:
  - `fn lower_atom(&self, &Atom) -> AtomIndex` -- **infallible**. The
    by-construction / runtime entry: the caller asserts the atom is
    well-formed and the table has headroom, so an interning failure is a
    framework invariant violation (panic per resilience.md "panic only for
    invariant violations").
  - `fn try_lower_atom(&self, &Atom) -> Result<AtomIndex, IrError>` --
    **fallible**, and the *only* method the `lower()` pass calls. It builds
    a `DreamModule` from a `.beam` that passed the loader's structural
    validation but could still carry a pathological atom table (an atom
    count that overflows the table cap, or a name exceeding OTP's
    255-codepoint limit). On that format boundary a crashing VM is worse
    than a typed error, so the failure surfaces as `IrError::AtomLowering`
    rather than a panic. The default impl delegates to `lower_atom` (so
    infallible implementors keep working, treating any failure as a
    by-construction invariant); loader-path wrappers (`dreamvm`'s
    `TableLowerer`, `dreamvm-sched`'s `SchedAtomLowerer`) **override** it
    to surface the atom table's interning error. Scope of this fallibility
    is the loader / user-bytecode path only -- truly-internal interning on
    the runtime side stays an infallible framework-invariant panic.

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
  - Three module-private helpers decode the variable-length structures the
    binary and metadata surfaces carry: `lower_bs_match_commands` walks the
    flat `bs_match` operand list into a `Vec<BsMatchCommand>` (see the
    binary-match section), `lower_bs_create_bin_segments` walks the
    `bs_create_bin` 6-operand groups into a `Vec<BsConstructSegment>` (see
    the binary-construction section), and `convert_etf_to_term` decodes the
    Attr/CInf chunks into `Term`s for `ModuleMetadata` (raising
    `IrError::ChunkDecode` on a malformed chunk).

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
  - `ChunkDecode { chunk, reason }` -- a whole-chunk ETF decode failure
    while building `ModuleMetadata` (the Attr and CInf chunks), raised by
    `convert_etf_to_term` during metadata lowering
  - `AtomLowering { atom: String, reason: String }` -- an atom from loaded
    bytecode could not be interned into the in-VM atom table (cap-exceeded
    or over-long name). Raised on the loader / user-bytecode path via
    `AtomLowerer::try_lower_atom`, the format-boundary degradation
    (resilience.md) that replaces the prior `expect("atom table cap")`
    panic in the loader-path wrappers.
  Derives `thiserror::Error`.

### Binary-match lowering (v0.5 A1)

- **`pub enum BsMatchCommand`** -- one command in a `bs_match` command
  list, decoded from the flat operand sequence per
  `resolve_bs_match_commands` (`lib/compiler/src/beam_disasm.erl:1462`):
  `EnsureAtLeast`, `EnsureExactly`, `Integer`, `Binary` (size `Option<u64>`;
  `None` = `all`), `Eq` (literal compare), `Skip`, `GetTail`. The
  `get_tail` command carries `{Live, Unit, Dst}`: codegen emits the middle
  field as the bits-per-`Unit` (`beam_ssa_codegen.erl`
  `bs_translate_instr({bs_ensured_get_tail,Live,Ctx,Unit,Dst}) ->
  {get_tail,Live,Unit,Dst}`). `beam_disasm.erl`
  (`resolve_bs_match_commands`) names the same positional field `Src` in
  its clause head, but the value is the unit count, not a register -- the
  emulator and JIT generators both discard the middle field
  (`emu/generators.tab` `am_get_tail` reads only Ctx + Dst;
  `jit/beam_jit_bs.cpp` reads only `current[0]`/`current[2]`).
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
- **Verified against OTP 29.0.1:** binary construction emits *only*
  `bs_create_bin`; the legacy `bs_init`/`bs_put*` family is absent, so no
  lowering arms for it exist.

### Native records (OTP 29 typed records)

- **`DreamModule::records: Vec<RecordDef>`** -- lowered from the loader's
  `RawRecordDef`s (the `"Recs"` chunk). `RecordDef { name, is_exported,
  fields: Vec<RecordFieldDef { name, default: Option<Term> }> }`; a `None`
  default is a mandatory field. Defaults are `convert_etf_to_term`-converted
  under the `lower()` `OffHeapScope`, so each is the immortal off-heap form
  (VM-owned, process-independent -- the arc-A discipline).
- The six record opcodes (186-191) lower with their full operands: the
  `GetRecordElements` `elements: Vec<(field_atom, dst_reg)>` list and the
  `GetRecordField` `id` / `field` operands (previously dropped) are now carried;
  `PutRecord` keeps its `updates` list. `dreamvm-interp` executes them.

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
- **`RegisterFile` type.** RESOLVED differently: `dreamvm-ir` names
  `Register` variants but does not own or allocate the register file.
  The `x_regs`/`y_stack` fields live in `dreamvm-interp`'s
  `ProcessImpl<P>`, which has the process-lifetime context. The decision-
  deck #4 `RegisterFile` struct was never extracted as a separate type;
  the fields live inline on `ProcessImpl<P>`.
- **`SelectVal` case table storage.** The IR still stores the source case
  list as `Vec<(OffHeapTerm, Label)>` because the case count is variable. A
  separate dense-small-integer dispatch index now exists for large bounded
  tables, so the old "separately stored table" question is resolved for that
  measured shape. Remaining storage questions are narrower: boxed slice or
  inline-small storage for the source list, and a non-integer / sparse-table
  strategy if a real workload proves linear scan is hot there.
- **`deallocate` / `call_*_last` reduction cost.** OTP charges a single
  reduction for `i_call_last` (`DISPATCH_REL` decrements `FCALLS` once;
  `instrs.tab` `deallocate` adjusts only the stack pointer and never
  dispatches). DREAM splits `call_last` / `call_ext_last` into a
  `Deallocate` plus a `CallOnly` IR instruction, and `StandardCost`
  charges one reduction per IR instruction -- so the split currently
  costs two reductions where OTP costs one. v0.6-IN (BEAM-compat direct
  divergence). *Engineering reason:* the fix (making `Deallocate` zero-
  cost) belongs to the K3 reduction-accounting sub-project.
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

## Definition of done

The original v0.1 definition-of-done is below and is met. Subsequent
milestones (the surfaces in the milestone line) extend the opcode set
incrementally; each lands with its real-fixture and constructed-input
tests rather than re-stating a full DoD. `Status: ready` means the scope
doc and its public-API claims match the shipped code per the ADR 0005
readiness walk, not that BEAM opcode coverage is complete (that growth is
tracked under Deferred).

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
  values) and renders BIFs as `module:function/arity` names rather than
  raw `BifRef` registry indices, since those indices shift whenever a new
  BIF is inserted into `dreamvm-bif-erlang`'s registry.
- Per-opcode unit tests: constructed `erly_beam_disasm::Instruction`
  inputs exercise the operand shape validation, including malformed-input
  paths, for the lowering functions whose operand shapes the real fixtures
  do not already exercise. The broader opcode surface is covered through
  real `.beam` fixture lowering rather than a dedicated per-opcode test for
  every variant.
- BIF resolver integration: `lower()` takes `&impl BifResolver`; unknown
  BIF MFA returns `IrError::UnknownBif`; `dreamvm-bif-erlang::BifTable`
  implements `BifResolver`.
- Label bounds checking: all label references in the lowered stream are
  verified to exist in `label_offsets`; dangling references return
  `IrError::LabelOutOfRange`.
- Scope doc bumped to `Status: ready` after the release-readiness walk
  per ADR 0005.

## Performance budget

- **`lower()` per module:** not microbenchmarked. Lowering is a single
  forward pass: each `erly_beam_disasm::Instruction` maps to its DREAM
  variant through a `match`, atoms intern via the `AtomLowerer`, and a
  final label-resolution pass walks the flat stream once. Cost is linear
  in instruction count with a small constant; there is no quadratic or
  super-linear step. The earlier `<100us` (factorial-class) / `<10ms`
  (Phoenix.Endpoint-class) figures are design targets, not measurements,
  and no criterion harness exists under `crates/dreamvm-ir/benches/` yet.
  Because lowering runs once per module at load time and never on the hot
  dispatch path, a microbenchmark has not been a forcing function; it
  should be added if module-load latency ever shows up in a real profile.
- The hot-path cost of reading `Instruction` values in the interpreter
  dispatch loop is `dreamvm-interp`'s concern; `dreamvm-ir`'s budget is
  decode time only.
- Memory: the fixed-size instruction encoding costs more than a
  variable-length alternative. At small-module scale this is negligible;
  at Phoenix scale it is measurable but accepted (decision-deck #5
  documents the trade-off explicitly). The per-variant size is bounded by
  the largest variant; memory has not been microbenchmarked.

## Move-elimination assessment (ADR 0018 IR-instruction-count lever)

ADR 0018 names "IR instruction count (register allocation / `Move`
elimination)" as a stable-Rust, no-new-unsafe interpreter-side dispatch
lever for the v0.6 Gate-2 perf path: fewer instructions lowered is
strictly fewer dispatches, independent of per-dispatch cost. This crate
was assessed for that lever and the verdict is **no safe elimination is
available on the real corpus** -- the `.beam` bytecode DREAM lowers
carries no redundant moves for the IR layer to remove.

**Why.** erlc's own SSA pipeline already does aggressive move/copy
elimination before bytecode emission. `beam_ssa_opt` runs `ssa_opt_live`
(liveness-driven dead-assignment removal) multiple times -- it is even
re-run "one more time to clean up after the previous" -- alongside
`ssa_opt_cse` (common-subexpression) and `ssa_opt_dead`, with the
register allocator `beam_ssa_pre_codegen` and `beam_trim` downstream. By
the time a `move` reaches the bytecode stream it is live: its destination
is read before being overwritten. OTP source:
`lib/compiler/src/beam_ssa_opt.erl` (the `ssa_opt_live` / `ssa_opt_cse`
/ `ssa_opt_dead` pass list) and `beam_trim.erl`.

**Empirical confirmation.** A scan of the full committed fixture corpus
(164 modules, ~20k instructions, ~3k `Move`s) found **zero** self-moves
(`move R, R`) and **zero** safe dead-destination moves. The scan is kept
as a committed regression test
(`safe_move_elimination_opportunities_are_zero_on_the_real_corpus` in
`tests/lower_tests.rs`); a companion test
(`detector_fires_on_a_constructed_self_move`) proves the detector is not
vacuous. If a loader/erlc change ever reintroduces redundant moves, the
corpus test goes non-zero and the lever reactivates.

**Safety invariants for any future elimination pass.** Two subtleties
make a naive pass a correctness bug, and any real pass must respect them:

1. **Flat-stream offset coupling.** `DreamModule::label_offsets` and
   `line_map` are keyed by an instruction's *offset* in the flat
   `instructions` vector. Removing an instruction shifts every later
   offset, so an elimination pass must rewrite both maps (and re-run
   `check_label_refs`) -- it is not a local edit.
2. **Implicit register reads.** Many instructions read X registers
   *without naming them* in their typed operand fields, by BEAM
   calling/runtime convention: `Send` reads X(0)/X(1);
   `Apply`/`ApplyLast`/`CallFun`/`CallFun2`/`PutTuple`/`Raise` read
   argument registers. A liveness check that inspects only an
   instruction's named operands reports those reads as absent and will
   flag a *live* move as dead -- dropping a value the next `Send`/call
   consumes. A correct pass needs a complete, exact read/write model for
   every variant; the conservative reading ("do not eliminate") is the
   default this assessment lands on.

**Operand pre-resolution (the adjacent ADR 0018 sub-lever).** Already
fully exploited and contained in this crate's output: an `Operand` is a
two-variant enum (`Literal(OffHeapTerm)` | `Register(X|Y)`) the interpreter
reads with a single match plus a direct register-file index; atoms are
pre-interned to `AtomIndex`, BIF MFA triples to `BifRef`, literals to
`OffHeapTerm`, and labels resolve through the dense `LabelOffsets` array (no
per-dispatch hashing, the "A3" optimization). There is no per-execution
operand decode left to hoist into lower time. No follow-up filed: the
sub-lever has no remaining shovel-ready work in `dreamvm-ir`.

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
  Regeneration is opt-in via `DREAMVM_UPDATE_SNAPSHOT=1 cargo test`; the
  committed snapshot is a PR gate (a missing or mismatched file fails the
  test). The snapshot pins the exact instruction sequence, operand values,
  stable `M:F/A` BIF names, and label offsets so any lowering regression is
  immediately visible. This is a regression detector, not a differential
  oracle against C BEAM: per ADR 0008's golden-snapshot rationale, the IR's
  internal shape is DREAM-specific, so an oracle comparing IR shapes would
  compare DREAM against its own model.

  The differential oracle (ADR 0008) is not skipped, only relocated: the
  IR's *behaviour* must match C BEAM, but that match is observed by
  executing the lowered IR, which is `dreamvm-interp`'s differential oracle
  against C BEAM, not a property of the IR shape. A lowering bug that
  misreads an operand surfaces there as a behavioural divergence. This
  crate's own gate is the structural snapshot plus the real-fixture
  lowering tests.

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
- `erly-etf` (workspace dep). ETF term decoding for the Attr/CInf chunks
  (`convert_etf_to_term`) and the `BigInt` inline-spill source.
- `erly-symbols` (workspace dep). The `Atom` type the `AtomLowerer` trait
  interns into `AtomIndex`; the canonical identity home (ADR 0004).
- `num-bigint` (workspace dep). Bignum conversion in the `bigint_to_term`
  bridge for wide integer literals.
- `thiserror` (workspace dep). `IrError` derive.

## Open questions

The `SelectVal` case-table storage shape (heap `Vec` vs inline cap vs a
separately stored table) is tracked under Deferred, not duplicated here.
Atom interning is resolved: `lower()` takes an `&impl AtomLowerer` and
interns through it (see the `AtomLowerer` entry above), so no later
`&mut AtomTable` parameter is needed.

- **`DreamModule` ownership model.** `dreamvm-interp` borrows
  `DreamModule` for the lifetime of execution; hot reload (v0.3+) needs
  concurrent access. The current model is simple ownership with no
  sharing. The right sharing primitive (Arc, epoch-based reclamation,
  BEAM-style two-generation model) is a v0.3 decision; `dreamvm-ir`
  should not pre-commit to an ownership shape that blocks it.
