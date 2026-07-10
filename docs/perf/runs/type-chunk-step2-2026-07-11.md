# Type-chunk plumbing Step 2: JIT consumers -- version-trust gate + IsInteger
elision, and a measured NULL on the guard-elision program

2026-07-11, lane TC (slot-3). Implements Step 2 of `docs/perf/ideal/type-chunk-
plumbing.md`: the JIT consumers of the Step-1 operand-fact side table, plus the
version-trust gate the design names as the load-bearing safety. The headline is
a HONEST NULL: the guard-elision consumers are a measured wash on every admitted
DREAM workload, because DREAM's own machinery (the compiler's guard removal + the
unboxed lattice) already captures the win. We ship the version gate + the
minimal, additive `IsInteger` consumer (2a) and DEFER the tag-guard (2b) and
overflow (2c) consumers with recipes.

## Bottom line

- SHIPPED: the version-trust gate (erly surfaces the Type-chunk version ->
  `dreamvm-loader::ModuleRepr` -> `dreamvm-ir::lower` gates population), and JIT
  consumer 2a (`IsInteger` elision: a proven-integer operand makes the runtime
  test statically true, mirroring the existing `Operand::Literal(t).is_integer()`
  arm).
- DEFERRED (recipes below): 2b (tag-guard elision on `GcBif2`/`Bif2` arith
  operands) and 2c (overflow-check elision + lattice range seeding + store-range
  elision).
- MEASURED: facts-on vs facts-off (same binary, `DREAM_JIT_NO_TYPE_FACTS`
  kill-switch), interleaved `instructions:u`:

  | workload             |   facts-off ins |    facts-on ins |    delta | note                    |
  |----------------------|----------------:|----------------:|---------:|-------------------------|
  | fib(37)              |   2,900,408,869 |   2,900,397,467 |  -0.0004% | CLIF byte-identical     |
  | rec_mutual:mf(40)    |  12,421,792,133 |  12,421,637,690 |  -0.0012% | CLIF byte-identical     |
  | subsys_binparse(64k,200) | 2,870,028,114 |   2,869,941,142 |  -0.0030% | facts fire, net null    |
  | jit_tailchain(2e7)   |     454,624,117 |     454,647,503 |  +0.0051% | facts fire, net null    |

  Every delta is inside `instructions:u` noise (~0.02%). This holds with the FULL
  2a+2b consumer set AND with 2a alone.

## Why it is a wash (the finding that reframes the program)

The design (`type-chunk-plumbing.md` section 4) was explicit that the win
"OVERLAPS heavily with what the lattice already proves" and is "SECONDARY to the
L1/R1 recursion-row work." The measurement is even more null than its 5-10%
ceiling, for two reasons that together cover every admitted workload:

1. **The compiler already removes provably-true type guards.** `beam_ssa_type`
   deletes redundant `is_integer`/etc. before it ever reaches the `.beam`. On the
   whole admitted micro corpus the JIT emits ZERO `shim_is_integer` calls
   (`grep -c is_integer` on the CLIF dump = 0 for factorial). So 2a has almost
   nothing to elide -- it fires only on the residual `IsInteger` IR instructions
   the compiler left in over a proven-integer operand, and eliding those is
   codegen-NEUTRAL (it takes the same "continue without a lattice flush" path the
   lattice fast-path already takes for lattice-resident integer operands).

2. **The unboxed lattice already elides the operand tag guards on the hot integer
   paths.** In a lattice-active region `fixnum_operand_value` returns the raw SSA
   value with NO guard (the lattice hit early-returns), so 2b's fact-driven
   elision is never even reached. On the pure recursion rows this is total:
   fib and rec_mutual emit CLIF that is BYTE-IDENTICAL with facts on vs off
   (`diff` of the `.clif` dump = empty). Where the facts DO fire (binparse's
   32-bit field walk, tailchain's entry), the elided guards are cold / entry-once
   and amortize to ~0.00% over the iteration count.

Net: DREAM's compiler-side guard removal + the unboxed lattice are the SAME
optimization the BEAM `Type` chunk enables, done a different way. The type chunk
is redundant with them on the admitted rows. Its residual value is on guard-dense
COLD code (dispatch, the `mix compile`/Elixir macro samples the design names),
which the current recursion micro corpus does not represent -- and even there
BeamAsm's own win is a "simplified test," not a structural lever.

Per the measurement gate ("a lane that only removes instructions in
lattice-covered regions is a wash; reject it") this is a clean reject for the
perf mechanisms (2b/2c). We keep only what carries independent value: the trust
gate (a correctness mechanism) and the minimal additive `IsInteger` consumer.

## What shipped

### Version-trust gate (the design's "load-bearing safety")

The JIT TRUSTS these facts to elide guards, so DREAM must only trust facts from
Type-chunk versions whose semantics it knows -- OTP structurally validates and
trusts v3 (OTP 27/28) and v4 (OTP 29) but discards v2 (OTP 26) wholesale
(`init_fallback_type_table`, `beam_file.c`). The plumbing:

- **erly (merged to erly main):** `Disassembly::type_chunk_version: Option<u32>`,
  read from the chunk's 4-byte header via a new `types::type_chunk_version`.
  Purely additive; only `disassemble()` constructs `Disassembly`. Unit tests
  cover v29/v27/v26 -> 4/3/2, absent -> None, truncated -> None; the OTP 28 smoke
  fixture asserts `Some(3)`.
- **`dreamvm-loader`:** `ModuleRepr::type_chunk_version`, passed verbatim from
  `Disassembly` (and `None` at the ~8 hand-built construction sites -- they carry
  no `Type` chunk).
- **`dreamvm-ir::lower`:** the gate. `type_chunk_version_trusted(version)` returns
  true only for `Some(3) | Some(4)`; when false the whole `operand_type_facts`
  table is dropped before the `DreamModule` is built. This makes "trusted" a
  STRUCTURAL invariant at the table's SOLE producer: every downstream consumer
  sees only facts it may trust, with no per-consumer version check, and an
  untrusted module is byte-identical to one with no `Type` chunk.

  Design note (a deliberate deviation from the Step-1 doc's "populate stays fine;
  TRUST is the gated action"): gating at POPULATE time rather than per-consumer is
  a single structural choke point -- strictly safer (one gate vs N consumer
  sites) and makes the team's DoD ("unknown version -> IDENTICAL codegen to
  no-facts") true by construction (an untrusted table is genuinely empty). The
  team-lead's own framing ("an unknown version degrades to no-facts") favours
  this reading.

- **`DREAM_JIT_NO_TYPE_FACTS` kill-switch:** forces the untrusted path regardless
  of version. Doubles as (a) a runtime escape hatch for this trust-based
  optimization and (b) the A/B lever these measurements used (one binary, facts
  toggled). Read once per module load (cold path).

### Consumer 2a: `IsInteger` elision

In the `IsInteger` arm of `emit_instrs`, a version-trusted fact proving the
source is an integer makes the whole runtime test statically true -- elide it via
`continue`, exactly generalising the existing `Operand::Literal(t) if
t.is_integer()` arm from a compile-time literal to a compiler-proven fact. It is
the fact twin of the lattice fast-path just below (proven-integer `IsInteger` ->
continue without a lattice flush), so it inherits that path's validated
semantics. `OperandTypeFact::proves_integer()` is the predicate.

## Tests

- `dreamvm-ir` `type_facts_dropped_for_untrusted_chunk_version` (new): the real
  factorial.beam whose v4 chunk populates facts, re-lowered with the version
  forced to v2, drops every fact (empty table) AND keeps a byte-identical
  instruction stream -- the "untrusted version == no-facts" DoD at the IR
  boundary. With the gate at the producer, that transitively gives the JIT DoD:
  an untrusted table is empty, so the JIT emits identical codegen.
- `dreamvm-jit-cranelift` `is_integer_proven_fact_elides_and_matches_interp`
  (new): a constructed `IsInteger` module with a trusted proven-integer fact
  runs through JIT-with-facts and matches the interpreter (which ignores facts) --
  the equivalence activation proof the design's test strategy calls for.
- erly `type_chunk_version_*` unit tests + the OTP 28 smoke assertion.
- Full JIT equivalence suite (69) + compile_and_run (fib/mutual/sieve/tier2) green
  both configs; full workspace green; `just gate` (fmt + clippy `-D warnings` both
  the default and `unsafe-jit` configs + check-layers) green.

## Recipes for the deferred consumers (2b / 2c)

Revive these ONLY behind a guard-dense measurement target (the design names the
`dream_elixir_concurrency_diff` battery and a `mix compile` of plug_bandit) where
the lattice is absent and the per-entry elisions do not amortize away. Both were
implemented and green here before the null measurement moved them to deferral.

- **2b (tag-guard elision on arith operands):** thread the per-operand fact into
  `emit_fixnum_arith` (from the `GcBif2`/`Bif2` arm: `let a_fact =
  module.operand_type_facts.get(ip, OperandRole::A)`, likewise `B`), which passes
  each to `fixnum_operand_value(.., fact)`. There, add
  `let proven_fixnum = fact.is_some_and(|f| f.proves_fixnum())` (re-add
  `OperandTypeFact::proves_fixnum` = `kind == SmallInteger`), and for X/Y regs
  that miss the lattice, when `proven_fixnum`, `sshr` the loaded word with NO
  `is_fix` predicate and return `(val, None)`. KEEP the Y bounds fence (a
  memory-safety guard, not a value guard). When both operands are proven the
  guard chain is empty and the all-fixnum path is the fall-through. Pass `None`
  at the callext raw-fixnum fold and at the cmp/select emitters (Step 1 records
  no facts for those operands). Only `SmallInteger` is safe here -- a wide
  `Integer` may be a bignum that fails the tag test.
- **2c (overflow + lattice seeding + store-range):** add `x_upper_bounds` to
  `UnboxedLattice`; seed `x_lower_bounds`/`x_upper_bounds` from a fact's finite
  range at region entry; add an `add_cannot_overflow` predicate (symmetric to
  `sub_literal_cannot_overflow`) that fires when the proven high bounds keep the
  sum within i61, eliding the active-path Add/Sub overflow branch; narrow the Mul
  overflow check when the product provably fits; and in `emit_store_int`, when a
  `dst` fact's range is inside `[FIXNUM_MIN, FIXNUM_MAX]`, drop both range `icmp`s
  and the slow block. This is the only genuinely-new-over-lattice capability (the
  lattice tracks no upper bounds) -- but the overflow branch it removes sits on
  the recursion rows the lattice already owns, so it too measured null here.

## Follow-ups / leads

- **Reframe the type-chunk program (NORTHSTAR/OUT candidate).** The finding is
  that the `Type` chunk is redundant with DREAM's compiler-side guard removal +
  unboxed lattice on the admitted rows. Before investing further, a guard-dense
  macro measurement (Elixir/mix) should decide whether the residual cold-code win
  is real; if it is not, the type-chunk consumer program should be closed and the
  version gate kept only as trust hygiene for the Step-1 side table.
- The version gate is a general trust foundation: any FUTURE fact consumer
  (single-kind `is_tuple`/`is_atom` elision, `bitstring_unit` bs-alignment
  elision) inherits "trusted-only" facts for free.

## Provenance / deviations

- erly change went through an isolated worktree off erly main, built + tested
  green (`cargo test -p erly-beam-disasm`), merged ff-only; dreamvm consumes it
  via the `../erly` path-dep symlink and builds clean against it.
- Deviation from the brief's projection: the brief cited the design's 5-10%
  combined recursion-row lever; the measured reality is ~0.00% because the lattice
  already owns those rows. Reported here rather than forcing a mechanism to hit a
  number that is not there.
- 2c's `x_upper_bounds` was NOT added (deferred with 2b).
