# Type-specializing JIT (Tier 2) -- the dispatch-ratio keystone

- **Lever**: a BeamAsm-shaped Tier 2 over the shipped Tier 1 Cranelift JIT --
  emit type-guarded specialized fast paths over the narrow tagged `Term`, keep
  unboxed immediates (small int, nil, boxed-pointer-by-value) in Cranelift
  registers across an instruction window, deopt to the generic shim on guard
  failure. Not a tracing/optimizing JIT; mirrors BeamAsm's near-zero
  cross-instruction optimization.
- **Branch**: `perf/jit-tier2` (sub-chunks stack off it; nothing merges to main
  until the trigger holds + a re-measure confirms the gap is in template reach)
- **Status**: BUILD WELL UNDERWAY. **DONE 2026-06-30/07-01**: S0 + S0b (leaf
  type-test cohort incl. `IsFunction2`/`TestArity`/`SelectTupleArity`), S1a+S1b
  (data access -- needed NO GC stack map, see below), the map ops
  (`GetMapElements`/`PutMap*`/`HasMapFields`), the native-record guards, AND S7
  (the JIT is now LIVE behind `unsafe-jit`: hotness counter, local + tail +
  cross-module leaf calls, frame-reuse). **The live-path A/B then delivered the
  pivotal verdict: the leaf-JIT-via-seam is a NET LOSS** (~2.4x slower on a
  typical leaf) -- per-leaf-call re-entry overhead (y_stack alloc, call_stack
  Box, HashMap lookups, `function_at_ip` scan, JitFrame setup) is the ceiling,
  and JIT'ing leaves one-call-at-a-time through a re-entrant seam cannot beat it.
  **So `unsafe-jit` stays OUT of CI until a live net win exists.** REMAINING and
  now RE-SEQUENCED: **S3 (XL, inter-function inlining) is THE keystone** -- a hot
  fn + its leaf callees compiled into ONE native body so frame setup is paid once
  per hot region, not per leaf call -- then S4-S6 (Tier-2 specialization, gated
  on S3). S2 (reduction accounting) is NOT owed: `Jump` is unsupported, so every
  JIT-compiled leaf is loop-free by construction -> bounded steps -> the caller's
  interp reduction charge keeps the scheduler fair without per-shim accounting.

## Increment 1 (2026-07-01): fixnum arithmetic specialization -- LANDED + MEASURED

**DELIVERED 2026-07-01 (default + `unsafe-jit`, clippy/fmt clean, differential-green).**
The `GcBif2`/`Bif2` arm now emits an inline fixnum-guarded native `iadd`/`isub`
for `erlang:+`/`erlang:-` with an X-register destination, replacing the
`shim_bif2` BIF dispatch. Each X-register operand's tagged word is loaded straight
from the slab (`load.i64` at `X_REGS_OFFSET`, 8-byte stride -- `Term` is now
`#[repr(transparent)]` so that read is a language-guaranteed ABI), fixnum-guarded
(`band 7 == 0b010`), and extracted (`sshr 3`); a literal fixnum operand folds to a
compile-time `iconst` with no guard. On a guard miss the region DEOPTS (a non-fixnum
operand is a specialization miss -- e.g. bignum/float arithmetic -- NOT a BEAM guard
failure, so it re-runs the whole region in the interp, never the fail label). The
i61+i61 sum can't overflow i64, so the native op is exact; a small drop-safe
`shim_store_int` boxes it back via `Term::int` (fixnum or bignum), byte-identical to
`IntFastOp::eval`'s `Add`/`Sub`. `Mul`/`Div`/`Rem` and comparisons stay shim-based
*in this increment* (`Mul` overflows i64; `Div`/`Rem` raise on a 0 divisor) --
comparisons landed in Increment 2 and `Mul` (overflow-guarded) in Increment 3
below, so the current Tier-2 arithmetic surface is add/sub/mul + comparisons native;
only div/rem remain shim (0-divisor raise).

**Correctness (differential vs the interpreter, `unsafe-jit`, 47/47 suite):**
`tier2_fixnum_add_sub_matches_interpreter_edge_vectors` (13 i61 edge pairs incl.
`FIXNUM_MIN`/`FIXNUM_MAX`, sign mixes, and results that cross out of i61 into
bignum), `tier2_fixnum_add_result_promotes_to_bignum` (asserts `FIXNUM_MAX*2` boxes
to a bignum -- the store-shim promotion path), `tier2_fixnum_guard_miss_deopts_to_interpreter`
(`bignum_arith:big_plus_sq` with bignum operands -> guard miss -> whole-region deopt
== interp), AND the pre-existing `s3b_self_tail_loop_jit_compiles_and_matches_interpreter`
now runs the fast path (its `N-1`/`Acc+...`) over 100k iterations crossing many
reduction-yield boundaries.

**Measured win (`arith_jit` bench, `unsafe-jit`, quiet host):**
- Straight-line fixnum-add leaf (`chain_add`): JIT `n16` 4.6us -> **3.60us** (~22%
  faster than the pre-Tier-2 shim JIT), `n64` 5.8us -> **3.94us** (~32%); the raw
  JIT-vs-interp ratio jumped 5.7-7.2x -> **10-11x**.
- Self-tail loop (`count_loop`, `gc_stress:run/2` = the SAME workload S3b measured):
  interp 13.79ms vs JIT **5.87ms = 2.35x**, up from S3b's shim-based ~28% loop win
  (~1.39x) -- two of the loop's three per-iteration arithmetic ops (`N-1`, `Acc+...`)
  moved shim -> native. Both clear ADR-0009 s5's >=20% bar decisively.

## Increment 2 (2026-07-01): fixnum comparison-guard specialization -- LANDED + MEASURED

The `IsLt`/`IsGe` guard/test instructions (BEAM lowers `<`/`>`/`=<`/`>=` guards to
these two) now specialize the same way: both operands fixnum at runtime -> an
inline signed `icmp` (`SignedLessThan` / `SignedGreaterThanOrEqual`) + branch,
skipping `shim_is_lt`/`shim_is_ge`. For two fixnums BEAM term order IS numeric
order, so the signed compare on the extracted i61 values reproduces the guard
exactly. A non-fixnum operand (float / mixed / general term ordering) DEOPTS the
whole region -- that comparison is valid, not a BEAM failure, so it must NOT branch
to the fail label; the interpreter runs the real numeric-coercing / term-ordering
compare. Reuses the increment-1 machinery (`classify_fixnum_operand`,
`fixnum_operand_value`, the guard chain). `IsEqExact` (`=:=`) stays shim-based -- its
operands are frequently non-numeric (atoms/tuples in pattern matching), so a fixnum
guard there would usually miss.

**Correctness (differential vs interp, `unsafe-jit`):**
`tier2_fixnum_is_lt_matches_interpreter` (`dbg_trace_smoke:step/1`, whose guards are
`is_lt(0,X0)` / `is_lt(X0,0)`, over the i61 range incl. FIXNUM_MIN/MAX -- both taken
and not-taken edges) and `tier2_fixnum_is_lt_deopts_on_a_float_operand`
(`step(2.5)` -> the float guard misses -> whole-region deopt == interp).

**Measured (`arith_jit` `cmp_chain` bench, `unsafe-jit`):** an all-passing `is_lt`
chain -- interp `n64` ~42.5us vs JIT **~3.3us = ~13x** (JIT time flat across n16/n64
while interp scales with per-op shim dispatch), on par with the arithmetic chain.

## Increment 3 (2026-07-01): fixnum `Mul` -- LANDED + MEASURED

`erlang:*` joins `+`/`-` on the fast path. The product of two i61 values CAN exceed
i64, so the emitter computes the low 64 bits (`imul`) plus the high 64 bits
(`smulhi`) and detects overflow as `smulhi(a,b) != sign_extend(imul(a,b))`. On
overflow it DEOPTS -- the interpreter's `IntFastOp::eval` `Mul` then takes its
`checked_mul`-None branch and builds the full bignum. On no overflow the i64 product
goes to `store_int`, which boxes a fixnum or (for an i61 < p <= i64 product) a bignum
-- matching eval's `Some` branch (`Term::from(i64)`). `Div`/`Rem` stay shim-based
(they raise on a 0 divisor).

**Correctness (`unsafe-jit`):** the `arith:mul/2` edge vectors ride the same i61
table (products spanning fixnum, i61 < p <= i64 store-shim bignum, and p > i64
smulhi-overflow deopt) + `tier2_fixnum_mul_overflow_and_promotion` (asserts both the
overflow-deopt bignum and the fits-i64 store-shim bignum).

**Measured:** re-running the `count_loop` bench (`gc_stress:run/2`, whose `N*3` was
the one remaining shim op) -- the loop jumped from **2.35x -> 6.0x** faster than
interp (interp ~14.0ms vs JIT **~2.32ms**): all three per-iteration arithmetic ops
(`N-1`, `N*3`, `Acc+...`) are now native.

**Remaining Tier-2 increments:** the `Bif2` comparison FORM (`X = A < B` writing a
bool, distinct from the guard/test instructions increment 2 handled -- lower value,
rarer in hot code).

## Increment 4 (2026-07-06): cross-op unboxed accumulator lattice -- LANDED

The cross-op unboxed lattice carries a self-tail loop's accumulators as RAW i64
SSA values ACROSS the S3b backedge, so the loop body operates on raw registers
instead of tagged Terms. Before this increment, each Tier-2 fixnum-arith fast
path (`+`/`-`/`*`) computed a raw result, then RE-BOXED it to a tagged Term via
`shim_store_int` at every op boundary; the next op UNBOXED it again
(load + tag-guard + shift-extract). The per-op boxing cost was the remaining
wall S3d identified. The lattice eliminates it for the hot loop body.

What lands:

- **Loop-header PHI.** When a self-tail loop is lattice-eligible (see below),
  one i64 Cranelift block param is created per accumulator (`x[0..arity]`) on
  the loop header block. The ENTRY edge guards each accumulator is fixnum at
  loop entry (deopt otherwise: a non-fixnum accumulator re-runs in the
  interpreter). The BACKEDGE edge supplies the raw value from the lattice. Both
  feed the same block params, so the body sees a uniform raw SSA value for each
  accumulator on every iteration -- no per-iteration load + guard + extract.

- **Intra-iteration chaining.** A fixnum-arith fast path whose operand X-reg is
  in the lattice reads the raw value directly (no load, no guard, no extract).
  Its result is recorded in the lattice and the `shim_store_int` box is DEFERRED
  to the backedge flush (or a non-lattice read). So a chained sequence
  (`N-1 -> temp`, `N*3 -> temp`, `Acc + temp -> Acc`) stays in raw SSA across
  the whole body, paying zero box/unbox at op boundaries.

- **Move propagation.** A `Move X(s) -> X(d)` where `s` is in the lattice
  propagates the raw SSA value to `d` and elides the `shim_move_x_x` shim call.
  A fixnum-literal -> X move becomes an `iconst` in the lattice.

- **Backedge flush.** At the self-tail `CallOnly`, each accumulator's raw lattice
  value is flushed to the X slab via `shim_store_int` (yield coherence: on a
  budget-yield the loop state must be live in the boxed X bank for the
  interpreter resume). The raw values are passed as PHI back-edge args.

- **Lattice coherence.** A catch-all flush runs before any instruction that
  reads or writes the X slab through a shim (NOT through the fixnum fast path /
  Move propagation): `Return`, `IsEqExact`, `Bif1`, data-access ops, etc. The
  GcBif2/Bif2 and IsLt/IsGe arms manage their own flush (only before the
  generic shim path, not the fast path).

- **Eligibility (`lattice_eligible`).** A conservative path-sensitive abstract
  interpretation walks the reachable paths to the self-tail backedge. Every
  accumulator must be known fixnum at the backedge, via fixnum arith or a
  lattice-propagating Move. A non-fixnum accumulator write on a terminal exit
  path is allowed because it cannot feed the loop-header PHI; a non-fixnum
  accumulator write that can still reach the backedge keeps the loop ineligible.
  This prevents regressions: a loop with a non-fixnum accumulator reaching the
  recursive case is NOT deopted at the entry guard (the lattice is simply not
  activated).

**Soundness (deopt paths, each re-runs the whole region in the interpreter,
matching the existing Tier-2 guard discipline):**

- Non-fixnum entry: the loop-header PHI guard deopts immediately.
- Mul overflow: the `smulhi` overflow check (already in the fixnum-arith fast
  path) deopts, unchanged.
- Add/Sub overflow (lattice-active): the lattice carries raw i64 accumulators
  across the backedge, so an operand may have grown beyond i61 over iterations.
  `Add`/`Sub` detect signed i64 overflow via the sign-bit XOR test and deopt
  (the interpreter's `checked_add`/`checked_sub` then builds the bignum). This
  mirrors the existing `Mul` overflow-deopt. When the lattice is INACTIVE the
  two freshly-guarded i61 operands cannot overflow i64, so no check is emitted.
- Bignum-range accumulator mid-loop (single invocation): the lattice carries
  the raw i64 across the backedge WITHOUT deopting (the PHI feeds the raw
  value directly). The result is a correct bignum (the backedge flush's
  `shim_store_int` boxes it).
- Bignum-range accumulator at a yield/resume boundary: the backedge flush
  writes a bignum to the slab; on resume, the entry guard re-checks and deopts.
  The interpreter re-runs from the original args (sound: the function is pure).
- Non-self-tail native tail call (S3e): the lattice is flushed before a
  `CallOnly` that lowers to a native JIT->JIT tail call, so the callee reads a
  coherent X slab (a lattice-propagating Move earlier in the body would
  otherwise leave a stale boxed occupant).

**Correctness (`unsafe-jit`, 5 tests in `tests/compile_and_run.rs` on the
`lattice_loop` fixture, 2 constructed-IR tests in `tests/equivalence.rs`, plus
2 private scanner unit tests):**
the 3 original tests used the `gc_stress` fixture, whose loop-header `is_eq_exact`
triggers the catch-all flush every iteration (the lattice is INERT for gc_stress
because the PHI values are immediately re-boxed, so the raw-across-backedge path was
never exercised). They are replaced by tests on `lattice_loop` (a fixture whose
`is_ge` loop header is in the catch-all EXCLUSION set, so the lattice stays
active): `lattice_activates_for_lattice_loop_run` (activation counter proof),
`unboxed_lattice_carries_bignum_range_accumulator_across_backedge` (Acc exceeds
i61 mid-loop, lattice carries raw i64, result is a bignum),
`unboxed_lattice_overflow_deopts_to_bignum` (Acc grows past `i64::MAX` via 9 adds
of `FIXNUM_MAX`, the Add overflow check deopts, interp builds the bignum -- this
test can ONLY pass if the lattice carried the raw value across the backedge),
`unboxed_lattice_deopts_on_non_fixnum_entry` (float Acc -> entry guard deopt),
`unboxed_lattice_yields_then_deopts_on_resume_with_bignum_acc` (large loop,
yields, bignum-range Acc flush, deopt on resume), and
`lattice_active_self_tail_loop_flushes_before_native_tail_exit` (constructed IR:
an `is_lt` header + lattice-propagating Move before a non-self-tail native tail
call, pinning the flush-before-S3e-CallOnly fix). The base-case exit-write
follow-on adds `lattice_allows_nonfixnum_accumulator_write_on_base_case_exit`
(constructed IR equivalence) plus direct `lattice_eligible` unit tests for both
sides: exit-only non-fixnum writes are allowed, and backedge-reaching
non-fixnum accumulator writes are rejected. A review-fix test also covers the
shared-X-bank call-clobber case.

**Measured (`lattice_loop` bench = `lattice_loop:run/2` N=100k, `unsafe-jit`,
powersave governor, two runs):**
- `lattice_loop` (LATTICE-ACTIVE, `is_ge` header): interp ~12.2-13.1ms vs JIT
  ~0.71-0.76ms = **~17x** faster than interp.
- `count_loop` (LATTICE-INERT, `gc_stress:run/2`, `is_eq_exact` header): interp
  ~14.6ms vs JIT ~2.23ms = **~6.5x** (consistent with the pre-fix 6.0-6.6x; the
  lattice is inert here because `is_eq_exact` triggers the catch-all flush every
  iteration, so the PHI values are immediately re-boxed).
- The ~17x lattice-active win is REAL and reproducible (not noise): the lattice
  eliminates per-op box/unbox for the whole loop body when the header test is
  in the exclusion set. The prior "6.0 -> 6.6x" increment-4 claim was an inert-
  lattice measurement (the gc_stress bench cannot distinguish lattice-active
  from lattice-inert). The `lattice_loop` bench measures the genuine lattice
  delta: JIT 0.76ms (active) vs JIT 2.23ms (inert) = **2.9x** from the lattice
  alone.

**Remaining local Tier-2 breadth from this list:** superseded by the later
recursion and header-broadening increments below. Choose the next JIT item from
fresh profile evidence or the broader perf queue.

## Increment 5 (2026-07-07): path-sensitive lattice eligibility, LANDED

`lattice_eligible` now answers the actual safety question: whether every path
that reaches the self-tail backedge carries fixnum-known accumulators. The
measure-first diagnostic was a constructed self-tail loop whose base case writes
the atom `done` to `x0` and returns, while its recursive case updates `x0` and
`x1` via fixnum arithmetic before the self `CallOnly`. Before the change that
shape stayed lattice-inert. After the path-sensitive walk the private scanner
admits it, and the constructed IR still matches the interpreter.

The scanner remains conservative. A path that writes a non-fixnum accumulator
and can then reach the self-tail backedge keeps the lattice inactive, pinned by
a private `lattice_eligible` unit test. Exit paths (`Return`, non-self tail
calls, and deopt-only labels) may write non-fixnum accumulator values because
those writes cannot feed the loop-header PHI. No fixture update was required:
`lattice_loop` is already active and does not contain this exit-write shape, so
the new coverage uses constructed IR.

Fresh-eyes review caught one conservatism gap before integration: non-tail
native calls run over the caller's shared X bank, so a callee can clobber any
accumulator, not just `x0`. The scanner now clears all known X facts across
`Call` / `CallExt` / apply-like non-tail calls. A loop may regain eligibility by
rewriting every accumulator before the backedge; otherwise the backedge check
rejects the lattice. A private scanner test pins that call-clobbered accumulator
shape.

## Increment 6 (2026-07-07): boolean-returning Bif2 comparisons, LANDED + MEASURED

The `GcBif2`/`Bif2` comparison form now specializes when both operands are
fixnum-classified and the destination is an X register. This is distinct from
Increment 2's guard/test opcodes: it writes the boolean result of `X = A < B`
into an X register. The fast path covers the comparison members of
`IntFastOp`: `<`, `>`, `=<`, `>=`, `==`, `=:=`, `/=`, and `=/=`.

For two fixnums the comparison lowers to a native signed `icmp`. The result
branches to one of two tiny store blocks and calls `shim_store_bool`, which
stores cached `true` or `false` terms drop-safely into the destination. A
non-fixnum operand remains a specialization miss, not a BIF failure: the region
deopts and the interpreter runs the full numeric-coercing or term-ordering BIF.
If the unboxed lattice is active, writing a boolean invalidates any raw i64 fact
for the destination register.

**Correctness (`unsafe-jit` and default-safe builds):**
`tier2_fixnum_bif2_comparisons_return_booleans` constructs focused IR for every
comparison BIF above and checks the JIT result against the interpreter for both
true and false outcomes. `tier2_fixnum_bif2_comparison_deopts_on_float_operand`
uses `1 < 2.5` to pin the non-fixnum deopt path.

**Measured (`arith_jit` `bif_cmp_chain` bench, `unsafe-jit`, Criterion
comparison against the saved generic-shim baseline):**

- `n4`: JIT median **3.46us -> 3.24us** (7.8% faster).
- `n16`: JIT median **4.09us -> 3.35us** (18.7% faster).
- `n64`: JIT median **6.02us -> 4.16us** (29.4% faster).

The interpreter rows were unchanged within noise (`n4` ~29us, `n16` ~46us,
`n64` ~48us). The benefit scales with the number of boolean-returning
comparison BIFs because each specialized op skips the generic `shim_bif2`
dispatch and BIF argument materialization.

## Increment 7 (2026-07-07): straight-line leaf lattice, LANDED + MEASURED

The unboxed lattice now has a conservative leaf mode for straight-line
fixnum-arithmetic chains. The self-tail-loop lattice still owns the loop-header
PHI path. Leaf mode activates only for regions made of labels/prologue,
`Line`/`TestHeap`, lattice-propagating X moves, fixnum-arithmetic `GcBif2` /
`Bif2` writes to X, and `Return`. Branchy regions, data-access ops, calls, Y
writes, and generic BIFs stay on the pre-existing path.

Leaf mode starts with an empty lattice. The first fast arithmetic op still
loads and guards its slab operands, but records the raw i64 result instead of
calling `shim_store_int`. Later ops reading that X register consume the raw SSA
value directly. The existing catch-all lattice flush runs before `Return` or
any slab-observing shim, so the X bank is coherent before control leaves the
native region.

**Correctness (`unsafe-jit` and default-safe builds):**
`leaf_lattice_activates_and_flushes_bignum_range_result` constructs a
straight-line `+/2` chain, proves the leaf lattice activates, and drives a
bignum-range raw result through the return-time flush. The focused Tier-2 tests
and the full `dreamvm-jit-cranelift` test suite pass in both `unsafe-jit` and
default-safe modes.

**Measured (`arith_jit` `chain_add` bench, `unsafe-jit`, Criterion comparison
against the saved post-Increment-6 baseline):**

- `n4`: JIT median **3.05us -> 2.99us**, within noise.
- `n16`: JIT median **3.14us -> 3.12us**, no significant change.
- `n64`: JIT median **3.25us -> 3.07us** (10.1% faster).

This is a narrower win than the loop lattice because the fixed JIT entry cost
dominates short leaf calls, but it removes the remaining per-op box/unbox slope
for long straight-line arithmetic leaves.

## Increment 8 (2026-07-07): recursion-mode segment lattice, LANDED + MEASURED

Recursion-mode bodies now activate the unboxed lattice for straight-line
segments that contain fixnum arithmetic. This is deliberately narrower than the
self-tail loop PHI lattice: recursive calls and unwind points still require a
coherent X slab, so the segment lattice starts empty, records raw fixnum results
inside a basic segment, and flushes before calls or any shim that observes X.

The motivating fixture is `fib:fib/1`. Its recursive-case shape computes the
next argument into `X1`, saves the old `X0` to `Y0`, moves `X1` into `X0`, and
then calls recursively. The old lattice stayed disabled in recursion mode, so
the fast arithmetic wrote boxed `X1` immediately and the subsequent move cloned
that boxed value. The new segment lattice carries the raw `X1` value through the
intervening `Move X0 -> Y0` and writes only the actual call argument when the
native call boundary needs the slab coherent.

Two call-boundary details are load-bearing:

- `Move X -> Y` now flushes only the X source it reads, not every raw X fact.
  This preserves unrelated raw arguments across save-to-Y moves in recursive
  bodies.
- `Allocate` keeps raw X values across the success path because its shim touches
  only the Y stack. Its failure edge emits the lattice stores before deopting, so
  the interpreter resume at the allocate instruction sees the prior X writes.
  Recursion-mode member `CallOnly` flushes before both the budget-unwind check
  and the native tail call.

**Correctness (`unsafe-jit`):**
`recursion_mode_fib_activates_segment_lattice` proves the real `fib` fixture
compiles with the segment lattice active. The full `compile_and_run`,
`equivalence`, recursion-live, recursion-fairness, and reduction-accounting
JIT test slices pass. The equivalence suite specifically caught the missing
recursion-mode `CallOnly` flush for tail cycles before integration.
`recursion_segment_lattice_flushes_before_allocate_deopt` pins the allocate
failure edge: raw X values are stored before the interpreter resumes at the
allocate instruction.

**Measured (`dreamvm` `jit_call_paths` `jit_recursion`, `unsafe-jit`, busy
powersave host, sample size 10):**

- `fib_n30` JIT estimate **72.75ms -> 65.66ms** (about 9.7% faster).
- `fib_n32` JIT estimate **189.78ms -> 176.48ms** (about 7.0% faster).
- `mutual_ev` is effectively neutral: `ev_n1000` **115.89us -> 116.16us**,
  `ev_n4000` **296.46us -> 294.36us**.

The interpreter rows moved a few percent between adjacent runs on this host, so
these are focused local signals, not a quiet-host status-table update. The fib
JIT win is larger than the observed noise and targets the documented recursive
compute cliff directly.

## Increment 9 (2026-07-07): exact small-int branch / select headers, LANDED + MEASURED

The unboxed lattice now stays live across the two header shapes that were still
forcing hot recursive and self-tail loops back through the boxed slab:
`is_eq_exact` and small integer `select_val`.

`IsEqExact` uses the existing fixnum operand classifier. When both operands are
integer-classified, the JIT compares their raw signed i64 values and branches
directly. A non-fixnum slab operand is a specialization miss, so the native
region deopts rather than taking the fail edge. That preserves exact equality
for floats, atoms, and heap terms while allowing headers such as `N =:= 0` to
keep loop-PHI values raw.

`SelectVal` now has a small integer path for tables below
`DreamModule::SELECT_VAL_INDEX_MIN_CASES`. The path emits a direct comparison
chain in source order, preserving first-match behavior for malformed duplicate
cases. Non-integer scrutinees deopt to the interpreter. Large integer tables
remain on the existing shim path for now because the interpreter already has a
separate dense-index policy there, and broad JIT code expansion needs fresh
profile evidence before it earns the size trade.

**Correctness (`unsafe-jit`):**
`lattice_activates_for_gc_stress_is_eq_exact_header` proves the real
`gc_stress:run/2` count loop now activates the loop lattice. The existing
`is_eq_exact_equivalence` differential pins exact integer match, integer
mismatch, and integer-vs-float behavior. A constructed
`lattice_active_self_tail_loop_with_small_int_select_header` pins the native
small integer `select_val` path, including the exit tail-call flush after a
lattice-propagating move.

**Measured (`unsafe-jit`, busy powersave host, sample size 10):**

- `count_loop` JIT: about **2.06ms to 0.82ms** (about 60% faster).
- `jit_recursion` `fib_n30` JIT: about **65.66ms to 41.45ms**.
- `jit_recursion` `fib_n32` JIT: about **176.48ms to 109.10ms**.
- `jit_recursion` `mutual_ev n1000` JIT: about **116.16us to 103.90us**.
- `jit_recursion` `mutual_ev n4000` JIT: about **294.36us to 247.83us**.

The interpreter rows were noisy on the same host. These are focused local
signals, not a quiet-host status-table update. The JIT rows moved far beyond
the observed noise and close the documented header barrier for the recursive
compute fixtures.

**Release-binary parent/current A/B (`perf-ab-interleaved.sh`, 7 rounds):**

- `fib(35)`: median **925ms to 580ms**.
- `rec_mutual:mf(32)`: median **238ms to 154ms**.
- `gc_stress:run(1_000_000, 0)`: median **46ms to 32ms**.

The first A/B also exposed the `cranelift_jit::backend` INFO CLIF dump on
stderr. That measurement hygiene issue is now closed in `dreamvm-logging` by
capping the Cranelift backend target at `warn` for default filters; explicit
`DREAM_LOG` / `RUST_LOG` directives still recover it.

## Increment 10 (2026-07-07): store-int immediate overwrite, LANDED + MEASURED

Fresh release profiling of `jit_tailchain:run/1` after the header work showed
the residual inside `shim_store_int`: the shim itself was 32.93% flat, and the
generic `Term::drop` path under the store was another 18.62% flat. The workload
flushes raw loop values back to the X slab at every tail-cycle call boundary,
so this is the remaining lattice store cost rather than an admission issue.

`shim_store_int` now has a conservative fast path for the immediate-only case.
If the integer result is in the fixnum range and the old X slot is already a
fixnum, the shim writes the tagged word directly and skips `Term::drop`.
If the result must promote to bignum, or if the old slot is heap-owned, the shim
falls back to the existing drop-safe assignment path. This keeps BEAM ownership
and deopt semantics unchanged: only terms with no heap payload bypass `Drop`.

Correctness coverage lives in `shims.rs` unit tests for fixnum-over-fixnum,
heap-slot overwrite, and bignum promotion, plus the existing unsafe-JIT
equivalence, recursion, fairness, and reduction-accounting suites.

**Profile evidence:** after the change, the same amplified tailchain profile
captured 1197 samples and `Term::drop` disappeared from the hot flat profile.
The task-clock sample event count moved from 1.489s to 1.198s. The remaining
top flat symbols are `shim_store_int` and the generated `jit_ping` / `jit_pong`
functions.

**Release-binary parent/current A/B (`perf-ab-interleaved.sh`, 9 rounds):**

- `jit_tailchain:run(100000000)`: median **1539ms to 1210ms**.
- `fib:fib(35)`: median **583ms to 526ms**.
- `rec_mutual:mf(32)`: median **149ms to 144ms**.

Full artifact: `docs/perf/runs/jit-store-int-fastpath-2026-07-07.md`.

### Original plan (superseded by the LANDED note above)

Post-S3a/S3b the JIT forms real regions (loop-free leaves via S3a, self-tail LOOPS
via S3b), and S3d proved the remaining wall is the per-op SHIM: every arithmetic /
comparison op in a region is an `extern "C"` call over boxed `Term`s (BIF dispatch +
>= 3 clones). Tier-2 increment 1 ports the interpreter's existing small-integer fast
path (`op_gc_bif2` -> `BifTable::int_fast_op` -> `IntFastOp::eval`) into Cranelift IR:
a `GcBif2` whose BIF is an integer fast-op, with both operands fixnums at runtime,
becomes a native guard + `iadd`/`isub` instead of a `shim_bif2` call.

**Design (validated, from a Plan-agent investigation this session):**
- **Fixnum representation** (`dreamvm-term`): tag = low 3 bits; a fixnum is
  `w & 0b111 == 0b010`; value = `(w as i64) >> 3` (arithmetic); box = `Term::int(n)`
  (fixnum for the i61 range `[-2^60, 2^60-1]`, else a heap bignum). Exposed this
  session as the public `dreamvm_term::fixnum` module (SMALL_TAG / TAG_MASK /
  TAG_SHIFT / FIXNUM_MIN / FIXNUM_MAX) so the JIT never hardcodes the layout.
- **Recognition**: `BifTable::int_fast_op(bif) -> Option<IntFastOp>` classifies
  `Add`/`Sub`/`Mul`/`Lt`/`Ge`/... at COMPILE time (BifRef indices are inventory-
  deterministic). The `bif_table` is now threaded into `compile_one`/`emit_instrs`
  (was ignored by `JitCompiler::new`).
- **The Add/Sub fast path** (the recommended first landing; Mul/Div/Rem stay
  shim-based -- Mul overflows i64): load both operand words from the X slab
  (`materialize_two` already puts them in X, spilling literals), guard both are
  fixnums (`band 7`, `icmp eq 2`) -> on either miss DEOPT to the whole-region block
  (NOT the guard fail-label -- a specialization miss is not a BEAM guard failure),
  extract (`sshr 3`), native `iadd`/`isub` (two i61 values can't overflow i64, so the
  sum is exact), then a small drop-safe store shim `x_write(dst, Term::int(r))` --
  `Term::int` boxes fixnum-or-bignum EXACTLY like `IntFastOp::eval`, so overflow
  needs no separate handling. This replaces the `shim_bif2` dispatch with one cheap
  store shim; comparisons (`IsLt`/`IsGe`) can get the same guard + `icmp` + `brif`
  with no store (a cheap add).
- **GC-safety**: an unboxed fixnum is never a heap pointer and lives only between
  guard and re-box within one op (no allocation/safepoint between), so the X slab is
  coherent at every op boundary -- increment 1 is GC-safe by construction, and the
  loop-carried values stay boxed-in-X at the S3b backedge so yield/resume is
  unaffected. (The cross-op unboxed lattice -- keeping the accumulator unboxed ACROSS
  the backedge -- is increment (B): it must flush to X before `JITFRAME_YIELD` and is
  deferred precisely because of that.)

**Foundation landed this session (compiles clean, default + unsafe-jit, clippy green):**
`bif_table` stored + threaded to `compile_one`/`emit_instrs`; public
`dreamvm_term::fixnum` surface. **Remaining codegen** (next, fresh budget): the
drop-safe store shim (fn + registration boilerplate); the fixnum guard/extract
emission; the `GcBif2` Add/Sub fast-path branch; tests (the `gc_stress` self-tail
loop still matches interp -- the equivalence harness is the correctness net; plus a
loop that OVERFLOWS i61 into bignum to prove the `Term::int` boxing path; plus a JIT-
vs-`IntFastOp::eval` edge-vector parity test); and the `arith_jit` bench extended
with a count-loop slope to measure the win over the current ~28% (S3b) shim-based loop.

**Risks flagged (heed on implementation):** (1) range must be i61 not i64 -- handled
by delegating the boxing to `Term::int`; (2) the store MUST be drop-safe (a bare
store leaks a boxed previous occupant) -- use the store shim; (3) deopt to the region
block, not the guard fail-label; (4) exclude `Mul` (i64 overflow) from the first
landing.

## Current state

Tier 1 (`crates/dreamvm-jit-cranelift`, doc `dreamvm-jit-cranelift.md:19-58`):
still **shim dispatch, not register specialization** -- it emits `extern "C"`
calls to Rust shims (`shims.rs`) doing the same `Term` ops the interpreter does.
The leaf opcode surface is now WIDE (all the type-tests + data-access + map ops
+ record guards above); `Call`/`CallExt` are handled only as the S7 re-entrant
seam (local/tail/cross-module leaf calls), NOT yet inlined (that is S3). S1b
allocating data access emits no GC stack maps and needs none -- a JIT'd leaf runs
to completion in-slot, allocating into the process arena, so its results are
normal roots the next slot; GC-survival is an S3/live concern, not an S1 gap.
`unsafe-jit` Cargo feature default-OFF (ADR 0009); the JIT IS now referenced from
interp/`dreamvm` at boot (S7), but stays out of CI pending a live net win.

`dreamvm-types` (the flat `Copy` `Type` lattice with `classify`/`meet`/`join`/
`satisfies`) was built explicitly for JIT guard tables and **still has no live
consumer** -- it waits for S4 (the first Tier-2 specialization), which is gated on
S3 delivering the inter-function win first.

## Hypothesis

Narrow-`Term` already banked the immediate-clone win: fib's clones were 100%
small integers, which are now register-resident immediates.
The 2026-06-30 app-latency run still shows **18x reduction density** and a
**2.9-3.9x** isolated dispatch floor on real classes, with **GC ruled out**. A
~2-4x template JIT (ADR 0017's measured BeamAsm ceiling) is *in reach* for a
~3x gap -- the first time the ADR-0018 trigger arithmetic ("gap within
template-JIT reach") actually closes for a real workload class. **Explicit
non-goal**: Tier 2 does NOT close fib (~45x; even 4x leaves ~12x) -- fib is the
documented microbench floor, report-only, never a gate.

## Sub-chunks (ordered; readiness S0-S3 precede specialization S4-S7)

- **S0 (S) DONE 2026-06-30.** Widened the leaf type-test cohort with 5 new
  single-operand predicates -- `IsReference` (incl `Resource`), `IsPort`,
  `IsFunction`, `IsBoolean` (the atom-name `true`/`false` test), `IsBitstring`
  (the `Binary | BitBinary` superset) -- each a shim mirroring the interpreter's
  `dispatch::guards::is_*` exactly, wired through the existing cohort codegen +
  pre-scan (Y-reg-only deopt). 5 equivalence tests pass the REAL JIT-vs-interp
  differential under `--features unsafe-jit` (22/22 suite); default build +
  clippy green both feature states. Behind `unsafe-jit` (default OFF), on
  `perf/jit-tier2` -- cannot regress the shipped build. The `is_function`
  POSITIVE case (a real `FunClosure` -> pass path) is covered too.
- **S0b (partial) DONE 2026-06-30: `IsFunction2`.** The first TWO-operand
  type-test in the JIT: a fun of EXACTLY the required arity. Its own codegen arm
  (both `src` and the literal-`Int` `arity` ride the standard operand encoding,
  decoded in `shim_is_function2`) + pre-scan (deopt if EITHER operand is a Y-reg)
  + a JIT-vs-interp differential (arity-match -> pass, wrong-arity / non-fun ->
  fail; 23/23 suite under `unsafe-jit`, default + clippy green). A non-`Int`
  arity is deopted by the pre-scan, so the interpreter's `badarg` path stays
  faithful. **`TestArity` DONE too** (a tuple of EXACTLY `arity` elements -- a
  view-only length check, NO element access so NO GC safepoint; the `arity` is
  the instruction's literal `u32`, passed straight to `shim_test_arity`;
  JIT-vs-interp differential green). **`SelectTupleArity` DONE -- S0b is
  COMPLETE.** A multi-way branch on tuple arity: the case arities are pinned as
  `Term::int(arity)` to reuse the `SelectVal` `pin_cases` machinery + the dispatch
  chain, with a parallel `shim_select_tuple_arity` that extracts the tuple arity
  and returns the matching label. All JIT-vs-interp differential green (25/25
  suite under `unsafe-jit`); default + clippy green both feature states. The next
  JIT brick is S1.
- **S1a (read-only data access) DONE 2026-06-30.** `GetTupleElement`/`GetHd`/
  `GetTl`/`GetList` -- read one element out of a tuple/cons into an X-register.
  KEY INSIGHT (corrected): these are ALLOC-FREE, so a JIT'd leaf function running
  them can never trigger GC mid-execution -> NO stack map needed (only the
  ALLOCATING `PutList`/`PutTuple` need stack maps -- that is S1b). And the cold
  shape-mismatch path needs NO in-shim exception machinery: the shim returns 1 to
  DEOPT, and the runtime re-runs the whole leaf function in the interpreter from
  the ORIGINAL args. A live call restores the process X registers and returns to
  `op_call`; the standalone runner uses `call_function`. Either path raises the
  faithful badmatch/badarg -- sound because Tier-1 leaf functions are
  side-effect-free.
  Each shim mirrors `dispatch::data::*` exactly; Y src/dst deopted by the
  pre-scan; `GetList` packs `(hd<<32)|tl` into one ABI slot. 5 equivalence tests
  (incl. both `get_list` writes) pass the JIT-vs-interp differential (29/29 suite
  under `unsafe-jit`); default + clippy green both feature states.
- **S1b (allocating data access) DONE 2026-06-30 -- needed NO GC stack map.**
  `PutList`/`PutTuple` allocate a cons/tuple into the arena + write to `dst`.
  KEY INSIGHT (corrected -- the original "needs stack maps + Miri/ASan" framing
  was WRONG on two counts): (1) **DREAM's GC is SLOT-BOUNDARY only, never
  mid-instruction** -- `charge_alloc_words` just counts; the only collector
  trigger is the scheduler's slot-boundary GC. So a JIT'd allocation is IDENTICAL
  to the interpreter's `dispatch::data::put_*` -- it bumps the same
  slot-collected arena, and by the time GC runs (next slot boundary, after the
  leaf function returned) the result lives in the stored X-registers (existing
  rootset). No stack map. (2) At the time, the JIT was standalone (no sched/interp
  caller -- that was S7); the live-VM GC-survival question was deferred to S7 as an
  integration concern, not an S1b blocker. **S7 has since landed** and the live
  leaf composition + full-workspace runs exercised JIT'd allocations under the
  live collector with no GC-survival failure -- the slot-boundary insight held.
  `PutList` is a 2-operand allocating shim (no failure mode -> no branch);
  `PutTuple` pins the element operand encodings as a `&[u64]` slice (new
  `pin_encodings`, mirroring `pin_cases`) + a shim that decodes each + builds the
  tuple (decode-all-THEN-write, so a dst that is also a source element is read
  before overwrite). Y operands deopted by the pre-scan. 2 equivalence tests pass
  the JIT-vs-interp differential (`[7|8]`; `{7,8,99}` with X0 as element+dst);
  31/31 suite under `unsafe-jit`; default + clippy green both feature states.
  **S1 is COMPLETE** (read-only + allocating data access).
- **`IsTaggedTuple` DONE 2026-06-30** (an additional leaf guard, not strictly
  S0/S1): a tuple of `arity` whose element 0 is the atom `tag` -- view-only,
  branches to fail on mismatch like the type-test cohort. The tag atom rides the
  literal-operand encoding (a pinned `Term`), compared to `elems[0]` by `Term`
  equality. 1 equivalence test (right tag/arity -> pass; wrong tag, wrong arity,
  non-tuple, bare atom -> fail); 32/32 suite.
- **`PutMapAssoc` + `PutMapExact` DONE 2026-06-30** -- the map-BUILD ops. The
  GC-discipline concern (the interp's `HamtMap` arm does the C1.6 off-heap
  `copy_into` insert) is AVOIDED, not fought: the JIT handles ONLY the small
  `Map` rep (sorted-Vec merge -> `map_from_sorted_unchecked`, no off-heap) and
  DEOPTS `HamtMap` / non-map / (exact) missing-key to the interp (which does the
  off-heap insert + badmap/fail). `put_map_*` is pure, so the deopt re-run is
  sound. 2 tests; 35/35 suite.
- **`HasMapFields` DONE 2026-06-30** -- a map guard: src is a map with EVERY key
  present (continue) else fail. View-only (no writes), both reps; the cleanest of
  the map ops. 1 test (both present -> pass; missing key / non-map -> fail);
  36/36 suite. **The map-op family is now COMPLETE** (has-fields, get, assoc,
  exact). **The entire COMMON value-transform / guard / data-access / map
  leaf-opcode surface is now JIT'd (~21 ops this turn).** What remains is a
  DIFFERENT CLASS, not the "decode operands -> compute -> write/branch" pattern.
  Every remaining leaf op was VERIFIED (read the interp + the JIT frame/compiler),
  and each has a genuine blocker -- NOT premature fences:
  - **`MakeFun3`**: env-capture is easy, but `op_make_fun3` stamps
    `creator: Some(self.process.pid)` into the `FunClosure` (for
    `term_to_binary`/distribution round-trip), and `JitFrame` carries ONLY
    registers (`x_regs`/`y_regs`/`fcalls`/`status`), NO process pid -- setting
    `creator` correctly needs a frame-layout change (architectural).
  - **`Bif0`**: its IR carries an unresolved `ExtFunc` MFA (not a pre-resolved
    `BifRef`), so compile-time classification needs `bif_table.lookup(m,f,0)`;
    the runtime shim path additionally needs pdict-BIF handling. (The compiler
    DOES hold `bif_table` now -- stored for the Tier-2 `int_fast_op`
    classification -- so the "table not stored" framing below is stale; the
    remaining `Bif0` work is the `ExtFunc`->`BifRef` resolution + the zero-arg
    pdict cases, not table plumbing.)
  - The stateful bit-syntax match machines (`BsStartMatch4`/`BsMatch`/
    `BsGetTail`) are a different kind (in-flight match context, deopt for now).
    (The native-record guards looked like "a different kind" but are NOT --
    they always branch to fail, so they JIT to a bare jump; DONE 2026-06-30,
    see below.)
  - **S3** (inter-function calls) / **S7** (live-VM integration) are structural.
- **`GetMapElements` DONE 2026-06-30** -- the ALL-OR-NOTHING multi-key map read.
  The `(key, dst)` pairs are pinned FLAT (`[key_enc, dst_idx, ...]`, reusing
  `pin_encodings`); `shim_get_map_elements` resolves all keys (replicating BOTH
  the small-`Map` binary-search AND the `HamtMap` direct lookup, no unified
  `Term::map_get`), writes all on success (ret 0 -> continue) or branches to fail
  on any miss / non-map (ret 1). View-only -> no GC safepoint. 1 equivalence test
  with 4 cases incl. a LARGE (>32-entry `HamtMap`) map exercising the second
  lookup arm; 33/33 suite. **Remaining: `Bif0`** -- the ONE genuinely-different
  leaf op (verified, not a pattern-mirror). Its IR carries an unresolved
  `ExtFunc` MFA, not a pre-resolved `BifRef` like `bif1`/`bif2`. Two paths, both
  real work: (a) compile-time resolution via `bif_table.lookup(m,f,0)` (public) +
  `is_pdict_bif` deopt (the compiler now holds `bif_table`, so this is no longer
  a plumbing problem -- see the pdict-BIF correctness fix below); (b) runtime
  resolution
  in the shim (pass the two `AtomIndex`es, `ctx.bif_table.lookup`) -- but the
  pdict zero-arg BIFs (`get/0` etc.) read the process dictionary the `JitFrame`
  cannot reach, so the shim must deopt them, on top of Trap/ApplyFunCall/exception
  handling. Lowest-value leaf op (0-arg BIFs are rare in hot loops); a legitimate
  scoped follow-on, not a turn-tail pattern-mirror. After it, what remains IS
  structural --
  `PutMap*`/`MakeFun3` (allocating + capture), the bit-syntax ops, and S3
  (inter-function calls) / S7 (live-VM integration). (The `is_reference`
  `Resource` arm has no
  dedicated positive case -- building a `ResourceRef` needs a custom
  `ErasedResource` impl; covered transitively by interp-equivalence since both
  the shim and the guard match `Ref | Resource`.)
  (The S0 boolean type-test cohort widening this bullet was originally sizing --
  the 6 predicates `IsReference`/`IsPort`/`IsBinary`/`IsFunction`/`IsBoolean`/
  `IsBitstring` plus the S0b arity ops -- is DONE 2026-06-30; see the S0/S0b
  entries above. Only `Bif0` remains of this cluster, and it is the
  lowest-value leaf op.)
- **pdict-BIF admission fix (2026-07-02, correctness)** -- the `Bif0` analysis
  above was RIGHT that a pdict BIF cannot be served by the shim (only a
  `BifTable` handle, no live process), but it MISSED that the already-compiled
  `Bif1`/`Bif2` forms carry pdict `BifRef`s too: `erlang:get/1`, `erase/1`,
  `get_keys/1` (`Bif1`) and `put/2` (`Bif2`). Those admitted, compiled to a
  `shim_bif1`/`shim_bif2` dispatch, hit the pdict BIF's misroute stub, and
  raised `error:dream_pdict_misroute` -- a JIT-only correctness divergence from
  the interpreter (which serves them via the pdict intercept). Surfaced
  empirically: an escript boot under `--features unsafe-jit` emitted 11
  misroutes for `get/1` (interpreter: 0). FIX: `unsupported_name` now rejects
  any `Bif1`/`Bif2` whose `BifRef` `is_pdict_bif`, threading the compiler's
  stored `bif_table` through the region admission scan
  (`region_inlinable`/`native_callable`/`plan_native_targets`). The region
  stays interpreter-only. Misroute count 11 -> 0; regression test
  `region_gate_rejects_a_pdict_bif`. This is the same "shim has no process
  handle" constraint the `Bif0` follow-on must respect.
- **Native-record guards DONE 2026-06-30** -- the five OTP-29 record ops
  (`is_any_native_record`, `is_native_record`, `get_record_elements`,
  `is_record_accessible`, `get_record_field`) ALL always-branch-to-fail in the
  interp (DREAM has no native-record repr). Tier-1 lowers them to ONE codegen
  arm: an unconditional jump to the fail block (NO_FAIL -> deopt). No shim, no
  operand read (the interp's eval is observationally pure for valid operands),
  no Y-reg deopt. They had been pre-scan-rejected -> any record-syntax-using
  function deopted; now the guards stay JIT'd. `update_record`/`bad_record`
  stay deopt (they raise rather than branch, and are unreachable past the
  always-failing guards). 1 equivalence test (int/nil/tuple/cons all take the
  fail path, JIT == interp); 37/37 suite.
> NOTE: the list below is the ORIGINAL pre-build plan; the annotated bullets
> above carry the actual landed state. Three entries were superseded by what the
> build learned -- corrected inline.
- **S1 (L) DONE** data-access opcodes (GetTupleElement/GetHd/GetTl/PutList/
  PutTuple). The plan expected this to force per-BB GC stack-map emission; S1b
  proved it needs NONE (a JIT'd leaf runs to completion in-slot, results are
  normal roots the next slot -- see the S1b bullet). GC-survival is an S3/live
  concern, not an S1 gap.
- **S2 (M) NOT OWED** reduction accounting in the shims. `Jump` is unsupported ->
  every JIT'd leaf is loop-free -> bounded steps -> the caller's interp reduction
  charge keeps the scheduler fair without per-shim accounting.
- **S3 (XL) -- THE KEYSTONE (re-sequenced after the live A/B)** inter-function
  calls: JIT->JIT call ABI + JIT->interp trampoline + yield-safe suspension. A hot
  fn + its leaf callees compiled into ONE native body so frame setup is paid once
  per hot region, not per leaf call. The structural cliff; must be incremental.
  **Full design: [[jit-s3-inter-function-inlining]].** Its load-bearing call:
  DREAM's shared caller-saved X-register file makes TRUE INLINING (splice the
  callee's blocks into the caller's Cranelift fn -- no call, no ABI) register-
  transparent, so the first increment **S3a** (pure loop-free head + pure inlined
  leaves, whole-region deopt re-run-from-args, NO trampoline / NO S2 / NO new GC
  work -- "a bigger leaf") is small and is where `unsafe-jit` first has a shot at
  ADR-0009's >=20% (gated on a K-swept region-vs-interp bench, K = leaf calls
  folded per region entry). S3b adds back-edges (S2 + GC-visible Y frame-reuse),
  S3c the deopt side-table + interp trampoline (the correctness cliff), S3d the
  Model-B native call for recursion, S3e cross-module.
- **S4 (L)** type-guarded specialization via `dreamvm-types` -- emit a `Type`
  guard + specialized fast path (small-int arith inlined to a tagged-word ALU op
  on the `i61`, skipping the shim) + deopt on `satisfies` failure. The lattice's
  first live consumer; the actual Tier 2 core.
- **S5 (M)** register-allocate guard-proven immediates across the window
  (bounded to the immediate cohort until boxed interiors are unboxed).
- **S6 (M)** guard-failure deopt mid-function (reconstruct interp X/Y, resume in
  interp at the failing IP). No speculative OSR needed for a BeamAsm-shaped tier.
- **S7 (M) DONE (live-wired) -- but NOT the win** scheduler hot-loop integration
  (hotness counter per MFA, compile-on-Nth-call, local/tail/cross-module leaf
  calls, frame-reuse). The JIT now runs live behind `unsafe-jit`, BUT the
  live-path A/B proved the leaf-via-seam is a NET LOSS (re-entry overhead is the
  ceiling), so `unsafe-jit` stays OUT of CI until S3 delivers a live net win --
  the ADR-0009 >=20% gate is not yet clearable on the live seam. See the grounded
  design below + the live A/B verdict in the Status section.

## S7 live-wiring design (settled 2026-06-30; grounded in the seams)

**Why this is the keystone of the JIT lever:** today `dreamvm-jit-cranelift` is
NOT a dependency of `dreamvm-interp` / `-process` / `-sched` / `dreamvm`, and
nothing calls `run_or_interpret`. The ENTIRE Tier-1 leaf surface (S0-S1, maps,
guards, records, 1+2-arg `Bif`/`GcBif`; 37/37 differential) is proven-correct
but EXECUTED BY NOTHING. S7 is what makes any of it run. Until S7 lands, JIT
"progress" is foundation, not perf.

**The integration seam.** `run_or_interpret(cache, compiler, module, fn, arity,
args, bif_table) -> Result<Term>` is a call-level "args -> result" interface
(`compiler.rs:2253`). Hook the interp call path (`op_call` etc.): when the target
is a JIT-compiled leaf, gather `x_regs[0..arity]`, run it, write `x_regs[0]`, and
RETURN without entering the body. A leaf IS a black-box "args -> result" (no
side effects, no calls), so this is faithful. For non-tail `op_call` the return
point is `ip+1`, so the JIT path is exactly `x_regs[0] = result; ip += 1` (no
frame push); for tail `op_call_only` it is `x_regs[0] = result;` then the normal
`op_return` (pop frame, `ip = frame.return_ip`).

**ARCHITECTURAL BLOCKER (found at implementation, corrects the naive design):**
the interp CANNOT call `run_or_interpret` directly -- `dreamvm-jit-cranelift`
already depends on `dreamvm-interp` (the standalone executor uses
`call_function` as its deopt fallback), so an interp->jit dependency is a Cargo
CYCLE. Resolution = inversion of control:
- `dreamvm-interp` defines a `pub trait LeafJitHook { fn try_call(&self, module,
  func, arity, args) -> Option<Result<Term, InterpError>> }` (None => "not JIT'd,
  interp runs it"), a thread-local `Option<Box<dyn LeafJitHook>>`, and a global
  `OnceLock` FACTORY slot (`register_jit_factory(fn() -> Box<dyn LeafJitHook>)`).
  It depends on nothing new. The op_call hook lazily inits the thread-local from
  the factory on first use per scheduler thread.
- `dreamvm-jit-cranelift` impls `LeafJitHook` (it already depends on interp) over
  its `JitCache`+`JitCompiler`, and exposes the factory fn.
- the top-level `dreamvm` crate (depends on both) calls `register_jit_factory`
  at VM startup, behind `unsafe-jit`.
This breaks the cycle AND -- because the thread-local lazy-inits itself inside
the interp -- needs ZERO changes to the RESERVED `dreamvm-sched`/`-process`. The
thread-local also gives per-scheduler-thread cache ownership for free (simpler
than the VM-global shared cache; revisit sharing later).

**Local-call MFA lookup:** `op_call` targets a label, not an MFA, so the hook
needs a `label -> (function atom, arity)` reverse map over `cur_module.functions`
(precompute once per module). `op_call_ext` carries the `ExtFunc` MFA directly
but also needs the target MODULE resolved/loaded -- so `op_call` (local, callee
in `cur_module`) is the simpler FIRST target despite the reverse lookup. NB the
hot recursion spine (fib) is NOT a leaf (it self-calls) so it is never JIT'd;
the JIT'd functions are the LEAF helpers a hot function calls.

**KEY SAFETY RESULT -- no S2 needed for the first increment.** `Jump` (and all
backward control flow) is UNSUPPORTED in the pre-scan, so every JIT-compiled
function is straight-line / forward-only by construction -> it terminates in
bounded steps -> it CANNOT starve the scheduler. Reduction accounting (S2) only
matters for loops, which a JIT'd function has none of. So the minimal live wiring
is reduction-safe WITHOUT S2. (S2 is still owed once S3 admits loops/back-edges.)

**GC safety** holds from the slot-boundary model (S1's premise): a leaf runs to
completion within one slot (no mid-function GC), its shim allocations land in the
process's own `Arena::current()`, and the result sits in `x_regs[0]` as a normal
root at the next slot boundary. Deopt re-runs the whole leaf in the interp from
ORIGINAL args (sound because Tier-1 leaves are side-effect-free).

**The one real open design question: cache ownership.** Compiled code is pure
native, keyed by `(module, fn, arity)` -> SHAREABLE across processes/schedulers;
`JitCompiler` (the Cranelift context) is stateful. So: a VM-global read-mostly
`JitCache` (shared) + a per-scheduler `JitCompiler` + a hotness counter
(compile-on-Nth-call, NOT first, to skip cold functions). All behind the
`unsafe-jit` feature (default OFF -- compilation is always safe, only execution
needs the gate), entering CI only past the ADR-0009 >=20% criterion, which needs
a quiet-host bench.

**Minimal first increment -- THE SEAM LANDED 2026-06-30** (`dreamvm-interp`,
behind the new `unsafe-jit` feature, default OFF): the `LeafJitHook` trait +
`register_leaf_jit_factory` + the per-thread lazily-built hook + the `op_call`
interception (`function_at_ip` -> MFA -> hook; JIT'd leaf runs as
`args -> result`, `x_regs[0]` written, body skipped; fail-safe to interp on any
miss). Proven by `s7_op_call_routes_a_local_leaf_through_the_jit_hook` (a mock
hook supplies 999 where the real body returns 7). Default build untouched (513
tests), unsafe-jit green (514), clippy+fmt clean both states.

**S7 (a) + (b) + live composition LANDED 2026-06-30 -- THE JIT IS NOW LIVE
(behind `unsafe-jit`):**
- (a) `CraneliftLeafJit` impls `LeafJitHook` (`compiler.rs`): per-thread
  `RefCell<JitCache>`+`RefCell<JitCompiler>`; `try_call` resolves to a compiled
  code pointer + `execute_jit`, or returns `None` to let the interp run the
  callee IN-LOOP (NOT `call_function` -- that runs context-free, wrong for a
  non-leaf with side effects). Borrows released before `execute_jit` (deopt
  re-entrancy). + `leaf_jit_factory()`. Test
  `cranelift_leaf_jit_runs_a_leaf_and_declines_a_non_leaf`.
- (b) `Vm::new()` calls `register_leaf_jit_factory(leaf_jit_factory)` behind
  `unsafe-jit` (optional `dep:dreamvm-jit-cranelift`); default build neither
  compiles cranelift nor installs the hook.
- live composition test `s7_live_call_function_runs_a_jitted_leaf`: register the
  real factory, `call_function` a `main/0` that calls a JIT-able `leaf/0` -> 42
  through the full chain (seam -> per-thread hook -> Cranelift). The whole chain
  executes end-to-end. Default builds untouched; all suites green; clippy+fmt
  clean.

**S7 (d) criterion bench LANDED 2026-06-30** (`arith_jit.rs`, the `chain/2`
multi-op leaf): on a quiet host the JIT executes each Tier-1 arithmetic op
**~13x faster** than the interp dispatch loop -- the clean per-op SLOPE (interp
~0.33 us/op, JIT ~0.025 us/op), which removes the `call_function` per-invocation
process-setup confound that inflates the raw 5.7-7.2x. **Clears ADR-0009 §5's
>=20% by a wide margin for multi-op leaves** (the 1-op `add` is ~1x: the per-call
setup must amortise over op count). So the JIT genuinely delivers; the S7 effort
is justified.

**S7 (c) LANDED 2026-06-30:** the tail-call `op_call_only` JIT path (run +
`x_regs[0]` + `op_return` through the caller's frame -- a tail call pushes no
frame so the leaf's result IS the caller's). + a tracing/breakpoint guard on the
shared `try_jit_local_leaf` (fixes `op_call` too): when any breakpoint is set the
JIT STEPS ASIDE so `[local]` traces fire. Test
`s7_op_call_only_routes_a_tail_called_leaf_through_the_jit_hook`.

**Hotness counter LANDED 2026-06-30:** `CraneliftLeafJit` now compiles a leaf on
the Nth call (`JIT_HOTNESS_THRESHOLD = 8`), not the first -- a one-shot/cold leaf
runs in the interpreter and never pays Cranelift compile time; only genuinely hot
code is compiled. Test asserts the first call is interpreted (None) and the leaf
becomes hot within a small bound.

**`op_call_ext` LANDED 2026-06-30:** cross-module `call_ext` into a JIT-able leaf
now routes through the hook at the user-module FallThrough (clone the target Arc
from the module_table, run, write `x_regs[0]`, resume `ip+1`). EXPORT-gated
(`resolve_exported_function` -- the JIT never makes a private function
cross-module-callable), reads both module_table sources (proc_ctx + process),
breakpoint-guarded, fail-safe. The JIT now covers the full common call surface:
LOCAL (`op_call`), TAIL (`op_call_only`), and CROSS-MODULE (`op_call_ext`). Test
`s7_op_call_ext_routes_a_cross_module_leaf`.

**S7 (d') LIVE-PATH A/B LANDED 2026-07-01 (`live_jit` bench) -- the STRATEGIC
verdict: the Tier-1 leaf-JIT-via-seam is NOT a net win, `unsafe-jit` is NOT
CI-ready, and the dispatch win is unreachable this way.** Two rounds:
- ROUND 1 (single call / fresh process): interp ~28us vs JIT ~45us (1.6x slower).
  Root-caused to `execute_jit` allocating a fresh 1024-Term `x_regs` per call.
- FIX LANDED -- frame-reuse: `execute_jit` runs over the CALLER's register bank
  (`LeafJitHook::try_call(... x_regs: &mut [Term] ...)`; the seam grows the bank
  to `X_REG_COUNT` once via `grow_x_regs_for_jit`; deopt re-runs from the args
  saved before the JIT can clobber them). Sound (a BEAM call is caller-saved).
- ROUND 2 (the CORRECT workload -- 50 sequential calls to a 32-op leaf in ONE
  process, so the bank grows once + setup amortises): interp ~55us vs JIT ~131us
  -- **STILL 2.4x SLOWER.** Frame-reuse was a necessary ~2x win but NOT
  sufficient: ~1.5us/call remains -- the irreducible cost of RE-ENTERING native
  code per leaf call: a fresh 256-slot `y_stack` + `call_stack` Box (per call),
  the cache + hotness HashMap lookups, the `function_at_ip` scan, the
  `JitFrame`/`ShimCtx` setup. A 32-op leaf's native saving can't amortise it.

**CONCLUSION (reshapes the JIT roadmap): JIT'ing leaves one-call-at-a-time
through a re-entrant seam cannot deliver the dispatch win -- the per-leaf-call
setup is the ceiling.** The actual win requires:
- **S3 (now the real keystone, not just "remaining"):** JIT inter-function calls
  so a hot function AND its leaf callees compile into ONE native body -- the
  frame setup is paid ONCE per hot region, not per leaf call. This is what makes
  the JIT worthwhile.
- **and/or S4-S6 Tier-2:** inline the leaf into the caller's specialized native
  code -- no per-call re-entry at all.

Further per-call micro-opt (y_stack reuse, lookup caching, scan elimination)
would shave the ~1.5us but the re-entry architecture is the limit. So the
leaf-JIT-via-seam (S0-S7) is a CORRECT, fast-per-op FOUNDATION + the harness
that proved this -- but the net win lives in S3/Tier-2. This is the load-bearing
result of the live-path A/B: per-op speed (the microbench) does NOT imply a live
win.

**Remaining S7/JIT (re-sequenced):** S3 (inter-function calls -- the real
keystone, promoted from "after frame-reuse" to "the thing that delivers"); S4-S6
Tier-2; the call_count/call_time/call_memory profiling gap. `unsafe-jit` stays
out of CI until a live net win exists (i.e. after S3 and/or Tier-2).

## Attribution target

Dispatch microbenches (`perf-throughput.sh`: fib/sieve/ring/gen_server,
re-measured) -- fib is the reported floor, NOT the gate. The real target is the
**app-latency rig** (the four isolated latency classes, currently 2.9-3.9x) and
the **in-VM reduction-density delta** (currently 18x) dropping toward parity on
the specialized hot paths.

## Risks

- **Specialization buys nothing over boxed interiors** -- the register win is
  bounded to immediates; tuple/list/map-heavy code still pays the boxed-pointer +
  shim cost. Profile the app classes' opcode mix before S4/S5; the
  boxed-interior unbox may be a precursor.
- GC-safepoint correctness (S1): first place the JIT meets the C4 collector; a
  missed root is a UAF. High blast radius.
- `unsafe` execution surface grows; Cranelift regalloc may not hold immediates
  across a window under pressure -- measure, don't assume.
- Multi-quarter effort (S3 alone is XL) for a contingent win.

## Dependencies / sequencing -- the explicit trigger (ADR 0017/0018)

Arms iff ALL hold: (1) narrow-`Term` landed -- **SATISFIED** for immediates;
(2) interpreter dispatch levers exhausted -- the **analysis** is exhausted
(superinstructions measured+reverted, threaded dispatch a measured regression --
see [[dispatch-levers]]); (3) re-measured under the multi-scheduler daemon --
**done 2026-06-30**; (4) residual dispatch-attributable AND within ~2-4x template
reach -- **TRUE for app classes (2.9-3.9x)**, FALSE for fib. JIT *correctness*
items (S2 reduction accounting, Trap-shim) are owed regardless.

This is the **keystone dispatch lever for v0.7** (narrow-`Term`, the old
keystone, already shipped and unblocked it). Sequence it alongside the R6
scheduler program (orthogonal lever, different gap).

## Safe/unsafe

JIT codegen is inherently unsafe (emit + execute native code) -- gated by the
`unsafe-jit` feature, default OFF (ADR 0009): **compilation always safe; only
execution needs the gate**, and `unsafe-jit` enters CI only with >=20% criterion
evidence on a realistic workload. Tier 2's specialized paths + guard-deopt are
additional unsafe execution behind the same gate.
