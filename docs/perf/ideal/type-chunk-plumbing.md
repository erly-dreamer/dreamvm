# Type-chunk plumbing: proven operand types from loader to JIT

Design study, 2026-07-09. OTP 25+ `.beam` files carry a `Type` chunk: the
compiler's proven per-operand types, including integer range bounds. OTP's
`beam_validator` checks those claims at compile time; BeamAsm then TRUSTS them
to emit "skipped overflow test because the result is always small" and
"simplified test for small operands" code (visible in `erl +JDdump`). DREAM
decodes the chunk in erly but DROPS it during IR lowering, then re-derives the
same facts at runtime via guards + the Tier-2 unboxed lattice. This doc traces
the drop, inventories the JIT consumers, settles the trust question, estimates
the win honestly against the lattice overlap, and sequences the work.

Bottom line up front: the facts survive intact from the disassembler all the
way INTO `dreamvm-ir::lower`, where a single operand-lowering arm discards them.
The plumbing is a per-module side table (NOT a wider `Instruction`), the trust
posture is "trust with structural load validation" matching OTP's own loader,
and the win is a 5-10% instruction reduction concentrated on ENTRY and
FIRST-USE guards -- NOT a structural fork. It does not unlock any
currently-rejected admission; it removes guards on regions already admitted.

## 1. The drop point (facts reach dreamvm-ir, then die there)

The type facts are already fully decoded and carried, unmodified, from the
disassembler through the loader and into IR lowering:

- `erly-beam-disasm` decodes `z=5` typed registers into
  `Operand::TypedReg { reg: Box<Operand>, type_index: u32, typ: BeamType }`
  (`crates/erly-beam-disasm/src/operand.rs:74-81`, decoded at
  `operand.rs:312-329`). `BeamType` carries `kinds: Vec<BeamTypeKind>`,
  `numeric_range: Option<BeamTypeRange>` (i64 low/high bounds), and
  `bitstring_unit` (`crates/erly-beam-disasm/src/types.rs:85-96`). This is the
  external, deliberately-reduced form of OTP's `beam_types` lattice -- exactly
  the primary-type bitset plus numeric bounds, which is all the JIT needs.
- `dreamvm-loader` re-exports `erly_beam_disasm::Instruction` verbatim in
  `ModuleRepr::functions`; it does not touch operands
  (`docs/crates/dreamvm-loader.md`, Out of domain: IR lowering).
- `dreamvm-ir::lower` is where the fact dies. `lower_operand_val`'s TypedReg
  arm strips the annotation and recurses on the inner register:

  `crates/dreamvm-ir/src/lower.rs:3367-3370`
  ```
  DisasmOperand::TypedReg { reg, .. } => {
      // Strip the type annotation; the underlying register is what matters.
      lower_operand_val(op, reg, name, atom_table)
  }
  ```

  This is the hot drop: every arithmetic SOURCE operand (the `a`/`b` of
  `GcBif2`/`Bif2`, the `src` of `IsInteger`, `Move` sources) flows through
  `lower_operand` -> `lower_operand_val` and loses its `typ`. The same `{ reg,
  .. }` strip repeats in five sibling accessors, all discarding the fact:
  `is_float_reg` (`lower.rs:3519`), `require_freg` (`:3537`), `require_y_reg`
  (`:3577`), `operand_to_register` (`:3611`, the DST-register path), and the
  `init_yregs` list walk (`:1349`). The scope doc already states this is
  intentional at v0.5: "dreamvm-ir carries the raw `Type`-chunk index ...
  without interpreting it; the type lattice query is out of domain for this
  crate" (`docs/crates/dreamvm-ir.md`, Out of domain).

### What the IR must carry it in (side table, not a wider operand)

DREAM's IR `Operand` is a two-variant enum,
`Literal(OffHeapTerm) | Register(Register)`
(`crates/dreamvm-ir/src/lib.rs:199-208`). The naive move -- add a
`TypedRegister { reg, fact }` variant -- is BLOCKED by the density invariant:
`instruction_stays_dense` asserts `size_of::<Instruction>() <= 72`
(`crates/dreamvm-ir/src/lib.rs:4074-4083`). `Instruction` is the max over 592
variants and is walked on the hot dispatch path, so one fat operand taxes the
I-cache footprint of the whole stream. Variants that grow past 72 bytes are
BOXED, not accommodated -- `MakeFun3` was boxed for exactly this reason
(`lib.rs:1481`), and `ExtFunc` niche-packs its BIF slot into a single
`NonZeroU32` to stay in budget (`lib.rs:227-243`). Growing `Operand` would
inflate `GcBif2` (two operands), `Bif2`, `Move`, and every compare -- the
densest, hottest variants. Rejected.

The right shape is a sparse per-module SIDE TABLE on `DreamModule`, keyed by
the operand's position, mirroring two structures the module already carries:
`LineMap` (sparse `(offset, file, line)`, `docs/crates/dreamvm-ir.md`) and the
dense-small-integer `select_val` index (`select_val_index_lookup`). The key is
`(instruction_offset, operand_role)` where `operand_role` distinguishes
`a`/`b`/`src`/`dst`; the value is a COMPACT fact, not the full `BeamType`:

```
struct OperandTypeFact {
    // reduced projection of BeamType.kinds -- only the categories the JIT
    // consumes today (small-integer / integer / float). One byte of bitflags.
    kind: TypeFactKind,
    // BeamType.numeric_range projected to i64 bounds when finite.
    range: Option<(i64, i64)>,
}
```

Rationale for the projection rather than storing `BeamType` directly: the JIT
consumes only "is this a small integer / integer" and "what are its i64 range
bounds" (section 2). Carrying `Vec<BeamTypeKind>` per operand would allocate on
a load-time hot path and store facts no consumer reads -- the unused-field
shape the simplicity discipline deletes. `lower()` populates the table only for
operands whose `typ` is JIT-actionable (integer/float kinds with or without a
range); the vast majority of TypedReg operands (any/tuple/map/etc.) contribute
no entry. The table lives on `DreamModule`, built during the same forward pass
that already builds `label_offsets` and `line_map`, so it costs one match arm
in the operand path and no second walk.

`DreamModule` stays the JIT's only input, so the JIT reads facts by
`(ip, role)` where `ip` is the absolute offset it already has while iterating
`module.instructions[s..e]` in `emit_instrs`. No new parameter threads through
the emitter.

## 2. JIT consumer inventory (file:line, fact -> elision)

All in `crates/dreamvm-jit-cranelift/src/compiler.rs`. Each site currently
re-derives at runtime what the Type chunk already proved.

1. First-use operand tag guard -- `fixnum_operand_value` (`:9789`). For an
   X-register operand NOT in the lattice, it emits load `x_base` / load `word` /
   `band` tag / `icmp` fixnum / `sshr` -- five instructions plus the caller's
   `brif` to deopt (`:9811-9820`). The Y-register path adds a bounds fence and
   the same tag guard (`:9822-9852`). `emit_guarded_x_fixnum_value` (`:9625`) is
   the same shape for the recursion entry operands. FACT: `kind = small-integer`
   proves the tag test always passes -> emit the `sshr` extract with NO tag
   guard and NO deopt edge. This is BeamAsm's "simplified test for small
   operands."

2. Guard-chain construction -- `emit_fixnum_arith` (`:9973`) collects the
   per-operand guards (`:9989-10006`) and branches each to `deopt_block`. FACT
   on both operands removes the guards entirely, so the all-fixnum `fast` block
   becomes the fall-through with no branch.

3. Overflow checks -- `emit_fixnum_arith` Add/Sub (`:10021-10048`) and Mul
   (`:10059-10071`). Today Add/Sub emit the overflow branch ONLY when
   `lattice.active` (raw i64 accumulators may have grown past i61); the
   inactive path already skips it for two freshly-guarded i61 operands
   (`:10012-10018`). FACT: an operand `range` proving the result stays within
   i61 (`FIXNUM_MIN..=FIXNUM_MAX`) elides the active-path Add/Sub overflow
   branch; a range proving the product fits i64 narrows Mul. This is BeamAsm's
   "skipped overflow test because the result is always small."

4. Store range checks -- `emit_store_int` (`:9667-9736`) emits `icmp` against
   `FIXNUM_MIN` (`:9677`) and `FIXNUM_MAX` (`:9692`) before the fast tagged
   store, falling to `shim_store_int` otherwise. FACT: a `dst` range within
   fixnum bounds elides both comparisons and the slow-path block.

5. `IsInteger` guard -- the X-register arm (`:5470-5509`) loads the word, tests
   the fixnum tag, and on a miss calls `shim_is_integer` (for the BigInt case).
   FACT: `kind` in `{small-integer, integer}` makes `IsInteger` statically true
   -> drop the whole test, exactly as the `Operand::Literal` arm already does
   when `t.is_integer()` (`:5511-5518`). The `select_val` integer-header path
   benefits identically.

6. Lattice seeding -- `UnboxedLattice` (`:9099-9121`) tracks `x_lower_bounds` /
   `y_lower_bounds` (`:9104`, `:9110`) and feeds `sub_literal_cannot_overflow`
   (`:9865`), `arith_result_lower_bound` (`:9879`), and `operand_lower_bound`
   (`:9857`). Two facts feed straight in: (a) a Type range's LOW bound seeds
   `x_lower_bounds` at region entry, before any comparison has run to establish
   it via `record_cmp_success_lower_bound` (`:9897`); (b) the lattice tracks NO
   upper bounds today -- the Type range's HIGH bound is a strictly new capability
   that lets an `add_cannot_overflow` predicate (symmetric to the existing
   `sub_literal_cannot_overflow`) fire on the active path.

### Admission is NOT type-gated (honest correction)

The brief asked which admission-planner rejections a Type fact would unlock.
Answer, from the code: essentially none, today. `recursion_scc` (`:8208`)
rejects on call-graph shape, arity disagreement, and `RECURSION_SCC_MAX`;
`recursion_admit` (called `:8283`) rejects on opcode/Y-depth. `lattice_eligible`
(`:9217`) / `leaf_lattice_eligible` (`:9226`) / `segment_lattice_eligible`
(`:9257`) gate on OPCODE support (`_ => return false`) and on
`fixnum_arith_write` (`:9266`), which itself only checks `classify_fixnum_operand
(a).is_some()` (`:9764`) -- and a register ALWAYS classifies syntactically.
None of these consult proven types. So the Type chunk does not admit a
currently-rejected function.

Where types could widen admission is a FUTURE lever, not a current rejection:
if an accumulator is written by a BIF whose result the Type chunk proves is a
small integer, a later extension could keep that register in the lattice
instead of forcing the region to the generic path. Worth noting, out of scope
for the first cut. The doc should not oversell admission breadth.

### Further levers surfaced by the Step 0 decode work (future, not first-cut)

- **Guard elision generalizes past `IsInteger` (item 5).** The same
  "proven single-kind -> drop the type test" applies to `is_tuple` /
  `is_atom` / `is_map` / `is_nil` / `is_list` whenever an operand's
  `kinds` is a single non-integer kind -- a broader lever in
  guard-dense code than the integer-only framing. These are TYPE-TEST
  (value) guards, so they inherit the value-fact trust line from
  section 3; memory-safety guards (tuple-element bounds) stay guarded.
- **`bitstring_unit: Option<u16>` is decoded but unexploited.** A proven
  bitstring unit could elide alignment/size checks in `bs_*` binary
  match/construct. Value-fact class; needs its own consumer inventory
  pass over the binary-match emit paths before it is more than a lead.
- **Expectation-setter: the external Type chunk is deliberately
  REDUCED.** It carries no per-function argument-type tuples and no
  tuple-element / fun-arg types (that richer structure is
  OTP-internal only), so there is no argument-type fact to mine --
  per-operand kinds + numeric ranges + bitstring units are the whole
  surface.

## 3. Trust and validation design

The stewardship model is per-crate-tier (`docs/stewardship/trust-model.md`):
the erly format crates and `dreamvm-loader` "trust user-supplied bytes from the
user's own toolchain"; runtime crates "trust loaded bytecode that passed the
loader's validation." DREAM is single-tenant; hardening against MALICIOUS
bytecode is explicitly out of scope. The `.beam` came from the user's own
`erlc`, which ran `beam_validator` at compile time -- the same guarantee OTP
relies on.

What OTP does at LOAD is purely STRUCTURAL. `parse_type_chunk_data`
(`erts/emulator/beam/beam_file.c:622-691`) validates: `count >= 1` and item-count
bounds (`:631-633`), each entry decodes for the declared version (`:640-684`),
and -- load-bearing -- the first entry MUST be the ANY sentinel:

`beam_file.c:687-688`
```
LoadAssert(types->entries[0].type_union == BEAM_TYPE_ANY);
LoadAssert(types->entries[0].min > types->entries[0].max);
```

A `LoadAssert` failure rejects the whole module load (`badfile`). OTP does NOT
re-verify the type CLAIMS against dataflow at load -- it TRUSTS them and BeamAsm
emits code assuming them. So "C BEAM rejects invalid type chunks at load" means
STRUCTURALLY invalid, not semantically lying.

The three options, adjudicated:

- (a) Load-time beam_validator-lite in `dreamvm-loader`: re-verify the claimed
  types against an abstract interpretation of the dataflow. REJECTED. OTP
  itself does not do this at load; a structurally-valid-but-lying chunk that
  OTP accepts, DREAM would then reject -- a differential DIVERGENCE (unobservable
  on sound toolchain output, but a divergence nonetheless), for a large amount
  of new code duplicating the compiler's job. Wrong tier.

- (b) Facts as pure HINTS -- emit the guard anyway, use the fact only to pick a
  layout: gives up the entire win (the point is to ELIDE guards) for the
  arithmetic consumers. Keep it in reserve for a specific, narrow class only
  (below).

- (c) TRUST with structural load validation, consistent with the existing
  crate-tier model. RECOMMENDED. The facts the JIT consumes (section 2) are all
  VALUE-affecting, not memory-safety-affecting: eliding the tag guard in
  `fixnum_operand_value` turns into a `sshr` on an in-bounds register word --
  a WRONG VALUE if the fact were wrong, never an out-of-bounds access. Under the
  single-tenant trust posture a wrong fact requires a hand-forged `.beam` (the
  multi-tenant threat that is out of scope), and on sound toolchain output the
  fact is never wrong. Trusting it is exactly how OTP treats the same bits.

The one obligation option (c) adds: `dreamvm-loader` (via erly) must match
OTP's STRUCTURAL load-time rejection so differential behavior on MALFORMED
`.beam` inputs matches C BEAM. erly already rejects most of it in
`decode_type_table` (`crates/erly-beam-disasm/src/types.rs:136-214`): version
gate (`:147-149`), count bound (`:150-154`), per-entry truncation
(`read_u16`/`read_i64`), trailing bytes (`:165-169`), and TypeIndexOutOfRange
on the `z=5` consume side (`operand.rs:319-323`). The GAP is OTP's entry-0-ANY
assertion (`beam_file.c:687-688`): erly decodes entry 0 like any other and
would ACCEPT a chunk whose first entry is not ANY, where OTP rejects it. That
gap is invisible today because the facts are dropped; the moment the JIT TRUSTS
them it becomes a real differential-parity item. Close it in erly.

Scope guard for future facts: any later fact that would elide a MEMORY-SAFETY
guard -- a bounds check on tuple-element / binary-index / heap deref -- does NOT
inherit this trust. Those stay option (b) hints (keep the guard, use the fact
for layout) unless the loader validates that specific claim. Document this line
in `trust-model.md` when the code lands: value-facts trusted, safety-facts not.

## 4. Win estimate per scenario (honest about lattice overlap)

Budgets from `recursion-rows.md`: fib sits at ~48 ins/node (DREAM) vs ~42 (OTP),
already 0.86x on CYCLES; mutual is +28% instructions. The prior next-steps note
estimated 5-10% instruction reduction on fib/mutual from inline term ops on
first-use values. That is the honest ceiling here, and it OVERLAPS heavily with
what the lattice already proves:

- fib hot loop: the accumulators are already carried RAW in the lattice
  (`fixnum_operand_value` returns the SSA value with no load/guard when
  `lattice.active`, `:9806-9810`). The Type chunk adds NOTHING there. The win
  is the ENTRY guard on `x0` before the loop-header PHI is established (item 1),
  and any FIRST-USE operand read outside a lattice-active region. Per node this
  is a handful of instructions against the ~48 budget -> low-single-digit
  percent on fib specifically.

- mutual (`rec_mutual:mf`): more first-use reads across the SCC members and more
  Y-register operand guards (item 1, Y path) that the lattice's recursion-mode
  segment form does not always cover. This is where the 5-10% lands. Still
  secondary to the recursion-row structural items L1a-L1c (in-place cont frame,
  capacity hoist, aggregated charge) which own the bulk of mutual's +28%.

- Overflow-check elision (items 3, 6): the genuinely NEW win is the UPPER bound.
  Add/Sub skip the overflow check today whenever the lattice is inactive; the
  active-path check only exists because accumulators may have grown. A Type
  range proving the accumulator stays within i61 removes that active-path branch
  AND enables an `add_cannot_overflow` the lattice cannot express (it tracks no
  upper bounds). Modest count, but it is instructions the lattice provably
  cannot recover on its own.

- `IsInteger` / integer `select_val` headers (item 5): full elision where the
  operand is proven integer. Frequency depends on the workload's guard density;
  on guard-heavy dispatch code (not the recursion rows) this is the largest
  single item.

Net: treat this as a 5-10% instruction lever on the recursion rows, larger on
guard-dense code, ZERO structural risk, and explicitly SECONDARY to the L1/R1
recursion-row work. It is a "remove guards the lattice can't reach" pass, not a
new engine. Do not sequence it ahead of the items that own the measured gap.

## 5. Implementation plan

Ordered, crate-boundary-respecting. erly is a path dep consumed by dreamvm; per
the erly-pool pattern, erly edits go through an erly agent-pool slot (direct
main edits break in-flight dreamvm builds).

- **Step 0 (erly, structural-parity gate). LANDED (erly `agent-slot-1`,
  unmerged; merge at the next dreamvm integration window).** The entry-0-ANY
  validation in `decode_type_table` (`crates/erly-beam-disasm/src/types.rs`)
  matches `beam_file.c:687-688`: entry 0 must carry the FULL primary-kind set
  for the chunk version (13 kinds in v4/OTP 29, 12 in v3) AND no numeric range;
  missing entry 0 (count 0) rejects, subsuming OTP's `count >= 1`. Errors are
  the existing typed `DisasmError::MalformedTypeChunk` -- no new public API,
  dreamvm compiles unchanged. Two verified design points: (a) VERSION-GATED --
  v2 (OTP 26) chunks are discarded wholesale by OTP's loader
  (`init_fallback_type_table`, `beam_file.c:701-707`) and never structurally
  validated, so the check runs for v3/v4 only (erly must not reject what OTP
  accepts); (b) the canonical entry-0 shape was confirmed against the COMPILER
  (`beam_asm.erl:85` hard-seeds `beam_dict:type(any, _)` at index 0;
  `encode_ext(any)` sets all primary bits with no metadata), so the check never
  false-rejects real toolchain output. Coverage: positive + rejection +
  version-gate unit tests, an end-to-end corrupt-fixture test through
  `disassemble()`, and the real-`.beam` differential oracle still passing.

- **Step 1 (dreamvm-ir side table).** Add `OperandTypeFact` + a sparse
  `operand_type_facts` map on `DreamModule`, populated in the `lower_operand_val`
  TypedReg arm (`lower.rs:3367`) and the DST path (`operand_to_register`,
  `:3611`) for JIT-actionable kinds only. Keep the strip behavior for the
  produced `Operand` (unchanged IR shape); the fact goes to the side table,
  NOT into the operand. Golden-snapshot the factorial IR unchanged (proves the
  operand stream is byte-identical); add a lowering test on a fixture WITH a
  Type chunk asserting the table is populated for the arith operands and empty
  for a `+no_type_opt` build. Verify `instruction_stays_dense` still passes
  (it must -- nothing grew).

  Consumption notes from the Step 0 lane (source shapes are stable erly
  public API): destructure `Operand::TypedReg { reg, type_index, typ }`
  where `typ: BeamType { kinds: Vec<BeamTypeKind>, numeric_range:
  Option<BeamTypeRange>, bitstring_unit: Option<u16> }` and `BeamTypeBound =
  NegInf | Value(i64) | PosInf`. Two projection rules:
  - Do NOT collapse a half-open range to "no range". The JIT consumes the
    LOW bound alone (lattice seed, item 3) and the HIGH bound alone
    (overflow elision, item 6) independently, and half-open ranges (e.g.
    `1..`) are the common case -- `OperandTypeFact` must preserve each
    bound's open/closed state (NegInf/PosInf -> open), not a flat
    `Option<(i64, i64)>`.
  - Version-trust gate: the chunk version is consumed inside erly's
    `decode_type_table` and not surfaced per-operand. To exactly mirror OTP
    (trust v3/v4, ignore v2 -- OTP discards v2 wholesale), Step 1 needs the
    version: either a small additive erly follow-up exposing it, or read the
    raw Type-chunk version word in dreamvm-loader. Low priority: the pinned
    OTP emits v4, and a correctly-decoded v2 fact is still a semantically
    valid value-fact under the single-tenant trust model.

- **Step 2 (jit consumption, incremental, each measured). VERSION GATE + 2a
  LANDED; 2b/2c DEFERRED as a measured null (`../runs/type-chunk-step2-2026-07-11.md`).**
  Wire consumers in ascending risk/win order, one lane each, keep/reject on a
  fresh dump diff + focused counters + interleaved `instructions:u`:
  - 2a: `IsInteger` / integer `select_val` elision (item 5) -- purely additive,
    mirrors the existing literal arm. LANDED (the `IsInteger` half). The
    version-trust gate landed WITH it, at POPULATE time in `lower` (a single
    structural choke point: an untrusted version -> empty table) rather than
    per-consumer.
  - 2b: entry / first-use tag-guard elision in `fixnum_operand_value` +
    `emit_guarded_x_fixnum_value` (items 1, 2). DEFERRED -- measured null: the
    unboxed lattice already elides these on the hot integer paths (fib/mutual
    CLIF byte-identical facts on/off), and where they fire they are cold and
    amortize away. Recipe in the run doc.
  - 2c: lattice seeding from Type ranges -- low bound into `x_lower_bounds`, and
    add `x_upper_bounds` + `add_cannot_overflow` for the active-path Add/Sub
    and Mul narrowing (items 3, 6), plus `emit_store_int` range elision (item 4).
    DEFERRED with 2b -- its overflow branch sits on the same lattice-covered
    recursion rows. Recipe in the run doc.

- **Step 3 (trust-model doc). LANDED.** `docs/stewardship/trust-model.md` carries
  the value-facts-trusted / safety-facts-not line from section 3.

### Test strategy

- Real `.beam` fixtures compiled with the pinned OTP 29 (Type present by default
  since 25). The differential oracle is the `dreamvm-interp` / compile-and-run
  equivalence suite: JIT-with-facts must byte-match interp-without on the same
  inputs. This is the load-bearing correctness gate -- a wrongly-trusted fact
  surfaces as a value divergence there.
- Type-elided control: compile the same source `+no_type_opt` (or strip the
  Type chunk via `beam_lib`) and assert it still runs CORRECTLY (facts absent ->
  the runtime guards do their job) and produces identical results. Proves the
  fast path is a pure optimization, not a correctness dependency.
- Malformed-Type-chunk rejection matching C BEAM: the Step 0 erly test plus a
  dreamvm-loader test asserting a bad-entry-0 / bad-version / bad-count chunk is
  rejected at load, same as `erl` refuses it.
- `equivalence.rs` activation proofs (constructed IR with facts present) and
  `reduction_accounting` / `recursion_fairness` unchanged (guard elision must
  not change reduction charges -- charges are per IR instruction, not per emitted
  machine instruction).

### Measurement gates

- Focused pinned counters (`erl +S 1:1 +sbwt none`, `perf stat -r 3+`) on
  fib(37), rec_mutual:mf(40), and a guard-dense fixture, per
  `ideal/README.md`. Keep a consumer lane only on a clear instruction-count
  drop that shows in the dump AND does not regress cycles or wall.
- Because the estimated win is 5-10% and overlaps the lattice, each lane must
  demonstrate the removed instructions are ones the lattice was NOT already
  removing -- diff the dump with the lattice ON. A lane that only removes
  instructions in lattice-covered regions is a wash; reject it (respect the
  select-fold negative-probe lesson in `ideal/README.md`).
- Macro sample (not a gate): the `dream_elixir_concurrency_diff` battery and a
  `mix compile` of the plug_bandit fixture, recorded in `docs/perf/runs/`, so
  the guard-elision win shows up (or fails to) on real guard-dense code, not
  just the recursion microbench.
