# Type-chunk plumbing Step 1: the dreamvm-ir operand-type-fact side table

2026-07-10, lane T. Implements Step 1 of `docs/perf/ideal/type-chunk-
plumbing.md`: carry the compiler-proven operand types decoded by erly from the
`Type` chunk into a sparse per-module side table on `DreamModule`, ready for a
future JIT consumer (Step 2). No consumer is wired here -- the facts are a pure
overlay and the lowered instruction stream is byte-identical. Step 0 (erly
entry-0-ANY structural validation) is merged to erly main (`af4258b1`), which
this build consumes.

## What shipped

- `crates/dreamvm-ir/src/type_facts.rs` (new): the fact types, the side table,
  and the `BeamType -> OperandTypeFact` projection, with unit tests.
- `crates/dreamvm-ir/src/lib.rs`: `pub operand_type_facts: OperandTypeFacts`
  field on `DreamModule` (next to `line_map`); re-exports; `with_defaults`
  initialiser.
- `crates/dreamvm-ir/src/lower.rs`: the `record_operand_fact` helper and
  population calls in the arithmetic / integer-guard / move arms; the fact sink
  threaded through `lower_instruction_into`. The `TypedReg` STRIP is untouched.
- `crates/dreamvm-ir/tests/lower_tests.rs`: populated / empty-control / filter
  integration tests.
- `crates/dreamvm-test-fixtures/`: `factorial_no_type_opt.erl` source +
  generated `.beam` + registry rows -- the `+no_type_opt` control fixture.
- `crates/dreamvm-interp/tests/type_facts_no_type_opt_runs.rs`: the execution
  half of the pure-overlay proof (the `+no_type_opt` module runs correctly).

## The consumer-facing API (what Step 2 calls)

```rust
// On DreamModule:
pub operand_type_facts: OperandTypeFacts,

impl OperandTypeFacts {
    pub fn get(&self, ip: usize, role: OperandRole) -> Option<OperandTypeFact>;
    pub fn is_empty(&self) -> bool;
    pub fn len(&self) -> usize;
}

pub struct OperandTypeFact { pub kind: TypeFactKind, pub low: FactBound, pub high: FactBound }
pub enum TypeFactKind { SmallInteger, Integer, Float }
pub enum FactBound   { Open, Finite(i64) }          // Open = NegInf (low) / PosInf (high)
pub enum OperandRole { A, B, C, Src, Dst }
```

The JIT holds the absolute `ip` into `module.instructions[s..e]` while emitting,
and knows per opcode which register is `a`/`b`/`c`/`src`/`dst`; a fact lookup is
`module.operand_type_facts.get(ip, role)`. `project_fact(&BeamType)` is also
public so a future erly-side or test path can reuse the projection.

## Key-shape choice: `(absolute ip, role)`

The design doc proposed keying by `(instruction offset, operand role)`; I
confirmed that is the shape that matches how the JIT walks instructions, and
pinned "instruction offset" to the ABSOLUTE index into
`DreamModule::instructions` (not a per-function local offset).

Why absolute works cleanly: `lower_instruction_into` receives the module-wide
`out: &mut Vec<Instruction>`, so `out.len()` captured immediately before the
`out.push(...)` IS the absolute offset the instruction will occupy -- the same
value a Step-2 consumer holds when iterating `module.instructions[s..e]`
(`emit_instrs` at `compiler.rs`). No new parameter threads through the emitter;
no per-function base to add.

The alternative -- threading `ip` + `role` down into the shared operand-lowering
helpers (`lower_operand_val`, `operand_to_register`) -- was rejected: those
helpers are context-free and called from ~everywhere, and the disasm-operand ->
IR-instruction mapping is 0/1/2 (a single bytecode op can emit two IR
instructions), so they cannot know the final offset or role. Recording in the
opcode ARM instead is where both the raw `TypedReg` operand (with its `typ`) and
the about-to-be-pushed IR offset + role are simultaneously in scope. This keeps
the strip untouched and the operand stream byte-identical.

Offset stability: the only post-lowering rewrite is `fuse_call_fun_last`, which
is length-preserving and in-place, so absolute offsets keyed into the fact table
stay valid (same invariant `label_offsets` / `line_map` already rely on).

Storage: `FxHashMap<OperandFactKey, OperandTypeFact>` where
`OperandFactKey { ip: u32, role }`. Point lookups by `(ip, role)`, sparse, no
DoS concern (single-tenant, own toolchain). `u32` ip is ample (biggest module
measured: 31k instructions).

## Fact-projection rules implemented

`project_fact(&BeamType) -> Option<OperandTypeFact>`:

- Actionable iff EXACTLY ONE primary kind. A union (`t_number` = integer|float)
  is not fixnum- nor float-specialisable, and the 13-kind `any` sentinel is
  never actionable -> both project to `None`.
- `Integer` kind: carry the numeric range as two INDEPENDENT bounds (the
  half-open rule -- see below). Derive `SmallInteger` iff BOTH bounds are finite
  AND inside the fixnum window `[-2^60, 2^60-1]`
  (`dreamvm_term::fixnum::FIXNUM_MIN/MAX`); otherwise `Integer` (still statically
  satisfies `is_integer`, but not provably small).
- `Float` kind: `TypeFactKind::Float`, both bounds `Open` (the external Type
  chunk's numeric range is integer-valued).
- Any single NON-numeric kind (tuple / atom / map / nil / cons / ...): `None`
  today. Single-kind type-test elision (`is_tuple` etc.) is a documented future
  lever with no Step-1/Step-2a consumer; the projection has the obvious spot to
  add it. Per the simplicity discipline, not carried until a consumer reads it.

Half-open-range rule (load-bearing): `FactBound::{Open, Finite(i64)}` preserves
each bound's open/closed state SEPARATELY, never flattened to
`Option<(i64,i64)>`. The JIT consumes them asymmetrically -- the LOW bound alone
seeds the unboxed lattice (item 6a), the HIGH bound alone enables overflow-check
elision (item 6b) -- and half-open ranges (`1..`) are the common case
(factorial's accumulator is exactly `{t_integer, {1, '+inf'}}` ->
`low=Finite(1), high=Open`).

### Which arms are populated

Population sites are the JIT consumers named in section 2 of the design doc:
arithmetic BIFs (`gc_bif1/2/3`, `bif1/2/3`) on their `a`/`b`/`c`/`dst`,
`is_integer` on `src`, and `move` on `src`/`dst` (item 4 store-range +
first-use). Comparison guards (`is_lt`/`is_ge`/`is_eq_exact`) carry typed
operands too (factorial's `is_ge` does) but are NOT named consumers in section 2
-- the lattice establishes those bounds from the arith site, not the cmp site --
so they are left for a trivial future addition rather than populated
speculatively. Recording only fires when the operand is a `TypedReg` whose type
projects to `Some`, so non-actionable operands add nothing.

## Version-trust gate: adjudication

The design doc flagged the need for the Type-chunk VERSION to exactly mirror
OTP's trust posture (OTP trusts v3/v4, discards v2 wholesale). Two options: a
small additive erly follow-up exposing the decoded version, or a dreamvm-loader
raw-read of the version word.

Decision: **document the erly follow-up; add NO version plumbing in Step 1.**
Reasoning:

1. In Step 1 the facts are a pure overlay with NO consumer, so the version gate
   has ZERO behavioural effect. The gate's only job is to decide which facts a
   TRUSTING consumer may rely on -- it therefore belongs WITH that consumer
   (Step 2's trust-wiring lane, which the design doc already sequences alongside
   the `trust-model.md` amendment).
2. The version is an erly-format concern; erly already decodes it
   (`types.rs:153`). A dreamvm-loader raw re-read duplicates erly's parse AND
   adds a field across ~18 `ModuleRepr` construction sites -- speculative
   plumbing for a gate that is a no-op on the pinned OTP (which emits v4).
3. erly's structural decode already gates what reaches the table: unknown
   versions are rejected (`UnsupportedTypeChunkVersion`), v2/v3/v4 decode to the
   same `BeamType` shape, and entry-0-ANY is validated for v3/v4 (Step 0). So no
   garbage flows in regardless of the trust gate.
4. Under the single-tenant trust model a correctly-decoded v2 fact is still a
   semantically valid value-fact, so populating it is harmless even before the
   gate exists.

Precise follow-up for Step 2: erly exposes the decoded Type-chunk version from
`decode_type_table` (already computed) -- e.g. on the `Disassembly` / surfaced
onto `ModuleRepr` -- and Step 2's trust-wiring declines to TRUST facts from a v2
chunk (populate stays fine; TRUST is the gated action). This keeps all
Type-chunk parsing in erly (right tier) and makes the gate real exactly when a
consumer needs it.

## Test coverage

- `type_facts.rs` unit tests (12): the projection -- integer no-range ->
  open-ended Integer; half-open low (`1..`) and high (`..=255`) preserved
  independently; finite in-window -> SmallInteger; over-window and fixnum-edge
  cases; Float -> open Float; union / any-sentinel / empty-kinds / non-numeric
  single kind -> None; side-table record/read by `(ip, role)`.
- `lower_tests.rs`:
  - `factorial_ir_matches_golden_snapshot` (pre-existing, unchanged and still
    green): proves the operand stream is BYTE-IDENTICAL -- the snapshot renders
    only instructions, so an unchanged snapshot IS the byte-identity proof.
  - `type_facts_populated_from_real_beam_with_type_chunk`: lowers `factorial.beam`
    (real `.beam`, Type chunk present) and asserts the table carries the
    accumulator's `Integer` fact with `low=Finite(1), high=Open`.
  - `type_facts_empty_for_no_type_opt_build`: lowers `factorial_no_type_opt.beam`
    and asserts the table is EMPTY while the `*`/`-` arithmetic still lowers.
  - `type_facts_skips_non_actionable_typed_reg`: a `TypedReg` with a
    non-actionable type records no fact (projection is a filter).
  - `instruction_stays_dense` (pre-existing): still green -- the field is on
    `DreamModule`, not `Instruction`, so the 72-byte invariant holds.
- `dreamvm-interp/tests/type_facts_no_type_opt_runs.rs`: the `+no_type_opt`
  module RUNS correctly (`fact(0)=1`, `fact(5)=120`, `fact(10)=3628800`, OTP
  29.0.1 oracle) -- the execution half of the pure-overlay proof, placed above
  dreamvm-ir because the interpreter depends on it (a dev-dep back would cycle).

New fixture provenance: `factorial_no_type_opt.erl` compiled via the standard
`cargo xtask gen-fixtures` pipeline (erlc `+deterministic`, OTP 29.0.1); the
`-compile([no_type_opt])` attribute in the SOURCE disables `beam_ssa_type`, so
the pipeline needs no per-file flag hook. `git add -f` (fixtures are gitignored).

## Side-table memory footprint (for Step 2)

`OperandFactKey` = 8 B, `OperandTypeFact` = 40 B -> 48 B/entry payload; with
FxHashMap control bytes ~1.4x. Measured over the largest embedded OTP `.beam`s
(lowered, fact count counted):

| module           | .beam size | instrs | facts | est. table |
|------------------|-----------:|-------:|------:|-----------:|
| unicode_util     |   1.18 MB  | 31076  |    42 |   ~2.8 KiB |
| lists            |    124 KB  |  8483  |   119 |   ~7.8 KiB |
| string           |    107 KB  |  9244  |   168 |  ~11.0 KiB |
| gen_statem       |    106 KB  |  5383  |     0 |        0 B |

The table is very sparse: even the largest module is ~11 KiB, and fact density
is ~1-2% of instructions at most (`unicode_util`, despite being the biggest
`.beam`, is Unicode lookup tables with almost no narrowed arithmetic; control-
flow-heavy `gen_statem` has zero facts). No packing needed at this scale; if a
future large arithmetic-dense module changes that, `OperandTypeFact` can drop to
~16 B (bounds as `Option<i64>` niche or sentinel-encoded) -- noted, not done.

## Not done / out of scope

- Any `compiler.rs` / JIT consumer wiring (Step 2, sibling lane owns
  `compiler.rs`).
- The version-trust gate (adjudicated above -> Step 2 + erly follow-up).
- `trust-model.md` amendment (design-doc Step 3, lands with 2a-2c).
- Comparison-guard and single-kind non-numeric fact population (documented
  future levers, no current consumer).

## Integration risks

- Low. Additive: one new field on `DreamModule` (initialised in the two literal
  sites -- `lower()` and `with_defaults` -- the latter feeding ~50 hand-built
  test modules), a new module, and additive re-exports. No existing signature
  or behaviour changed; the operand stream is byte-identical (golden snapshot).
- The new `dreamvm-test-fixtures` registry rows must stay sorted / in sync
  (enforced by the crate's own `list_fixtures` sorted-order + completeness
  tests, which pass). New module name `factorial_no_type_opt` is unique, so the
  loader registry-completeness test does not collide.
- Regenerating fixtures rebuilds all `.beam`s; with `+deterministic` + unchanged
  sources they are byte-identical, so `git status` shows only the new fixture +
  provenance (verified).

## Leads observed (report, not implement)

- While walking `lower.rs` with type facts in hand, no existing lowering
  decision is currently made heuristically where a fact could do better -- the
  operand-shape special cases (`is_float_reg`, `require_freg`) key off the
  register CLASS (`fr` vs `x`/`y`), which the disasm operand already states
  unambiguously; they do not guess a type. So there is no Step-1 lowering
  decision to upgrade with a fact; the wins are all Step-2 (guard/overflow
  elision), matching the design doc.
- `bitstring_unit` is decoded by erly and carried on `BeamType` but has no
  projection here (no numeric/kind consumer). A future `bs_*` alignment/size
  elision lever would add a bitstring arm to `project_fact` -- flagged in the
  design doc's future-levers section, not pursued.
