# Gate-2 JIT program -- end-goal architecture and the staged path

Program doc, 2026-07-10 (lane GD, task #71). The end-goal for making DREAM's JIT
eat general OTP code, and the ordered increments to it. Reads on top of
`beamasm-architecture-study.md` (the reference model, cited to OTP source) and
`gate2-capability-map.md` (what DREAM has today, what the corpus wall is). This
is the live map; the crate doc's "Current state -> Gate-2" seven-step list is a
completed history superseded here (capability map section 4).

This doc owns the entire remaining distance to real-world parity -- mix-compile
7.35x, dialyzer, Phoenix `handle_in` at saturation, the gen_server / pingpong
per-hop machinery (~18.7% dispatch share), erl_scan / erl_parse. It sequences
task #69 (the match-context lattice), the general tail-call, GC-at-native,
CallExt inlining, the process-op JIT, and the scheduler hot-loop as INCREMENTS OF
ONE PROGRAM, not independent lanes.

## The end-goal architecture, in three sentences

**DREAM's JIT moves from an admission-gated REGION compiler (a hot function plus
its inlinable closure fused into one native body, interpreter-primary with the
JIT opportunistic) to a whole-module COVERAGE compiler where every reachable BEAM
function has a native fragment and fragments call each other through a
code-index-versioned per-MFA dispatch slot table -- DREAM's safe-Rust analog of
BeamAsm's `Export.addresses[active_code_ix]` -- with the interpreter demoted to
the cold deopt / not-yet-compiled tier.** The process-owned continuation stack
stays the frame substrate (it is already the yield-safe, GC-walkable Erlang-stack
analog); DREAM does NOT adopt BeamAsm's native-stack-as-Erlang-stack trick, which
does not transfer to a Cranelift-hosted, moving-young-gen, safe-Rust VM (study
section 4). Universal coverage -- cross-module calls, funs / apply, native-body
exceptions, the match-context and Tier-2 unboxing lattices, and the process-op
native slot -- is then layered onto that dispatch table, each increment closing a
named slice of the corpus rejection set (cross-module 71.6%, exception 8.6%, fun
4.3%, bit-syntax 1.3%, Y-register 79.4%-presence).

**Named target:** *module-level coverage over a code-index dispatch table, with
the process-owned continuation stack as the frame and the interpreter as the
deopt tier.* Shorthand in this doc: the **dispatch-table coverage model**.

## Why coverage is the axis (not density)

The capability map establishes it and it governs the whole sequence: real hot OTP
code is cross-module, fun-carrying, and exception-carrying, so DREAM's JIT admits
only ~2.4% of recursive functions and INTERPRETS the rest
(`admission-corpus-sizing-2026-07-10.md`). mix-compile 7.35x, gen_server 8.89x,
and the parser/compiler pipeline are slow because the hot code never reaches
native execution -- not because the native code that DOES run is slow (the
recursion rows already PASS 1.5x; fib IPC beats OTP). ADR 0023 gates v0.7 on the
application classes (pingpong / fanout / presence / http), which are exactly the
cross-module / message / fun-heavy shapes coverage unlocks; the fib / saturation
microbenches the density levers move are report-only diagnostics at the
interpreter floor. **So the program's primary axis is COVERAGE (Track A); density
(Track B) is the necessary-but-secondary partner that keeps the newly-covered
code from paying the boxed-Term shim tax.**

The honest coupling: universal coverage without density can measure NULL. Turning
"interpreted cross-module call" into "native cross-module call through shims"
still pays per-op boxed-`Term` cost, and S3d already proved a native inter-
fragment call can be a wash vs the alternative when re-entry dominates. The
resolution is that coverage keeps the CALLER's hot loop native ACROSS the call
(no full-region deopt at every cross-module site), and the hot callees get their
own density treatment. The two tracks compose -- but because the composition can
null, **the foundation increment is measurement-gated before it scales** (the
first increment, below).

---

## The three tracks

**Track A -- Coverage.** Build the dispatch-table coverage model. This is the
program's spine and owns the corpus wall. A0 (the dispatch slot table) is the
foundation; A1 (universal cross-module), A2 (general tail-call), A3 (funs/apply),
A4 (native-body exceptions) layer on it.

**Track B -- Density.** Kill the per-op boxed-`Term` / shim-call cost on
already-native code. B0 (match-context lattice, #69), B1 (type-chunk guard /
overflow elision #55 + the `sadd_overflow` cheap lever), B2 (general Term
unboxing, coupled to the term-model program). Independent of A's ordering; run in
parallel where reviewer bandwidth allows.

**Track C -- Process.** The message-row native slot (process-op JIT over
CurrentProcessSlot + switch-to-receiver). **Owned by the sibling lane, task #72
(process-row end-state design).** Referenced here as a peer track and sequenced
independently; NOT designed in this doc. Its dependency on Track A is only that a
process-op region wanting to call across modules needs A0 -- otherwise it is
self-contained on the CurrentProcessSlot substrate.

Cross-cutting correctness gate (all tracks): **GC-yield bound.** Every compiled
body must yield before it can exhaust the young-gen arena (slot-boundary GC never
fires mid-region). Today the burst clamp + `TestHeap` provide this for the region
shapes; A1's longer native runs across cross-module calls must preserve it (a
heap-limit-check-and-yield if a body's allocation between yields is unbounded).
This is a gate on each increment, not a standalone lane. Do NOT add stack maps
(study section 2).

---

## Staged increments

Each: what it SHIPS (row movement), CORRECTNESS GATES, DEPENDENCY EDGES, SIZE
class, and DELEGATE-vs-DEEP-DESIGN. Sizes: S (one focused lane), M (a few lanes),
L (multi-lane structural), XL (multi-session, needs its own design doc first).

### A0 -- the JIT dispatch slot table (FOUNDATION, measurement-gated)

**Ships (as a foundation, not a row yet):** a persistent, process-visible,
code-index-versioned per-MFA dispatch slot -- DREAM's analog of
`ErtsDispatchable.addresses[active_code_ix]`. Each slot holds, per code
generation, EITHER a compiled native entry OR a JIT->interpreter trampoline for a
not-yet-compiled / deopted / purged target. A compiled caller resolves a
cross-module (or fun, or apply) target by reading its slot, not by baking a
`FuncId`. A reload rewrites the slot's new-generation entry and flips the active
code index (the existing `code_load_epoch` becomes the generation source), so the
per-`CallExt`-site epoch guard is no longer needed and old/new code coexist per
generation instead of a whole-cache clear.

**The measurement gate (this is why A0 is FIRST and bounded):** before scaling to
universal coverage, the first dispatched lane builds A0 minimally AND the
measurement that settles the S3d-null risk -- a compiled HOT caller that stays
native across a call to a callee running its OWN frame (recursive or itself
cross-module-calling, i.e. NOT inlinable and NOT `ext_callable`), A/B'd against
the current behavior (deopt the caller's region to the interpreter at that call
site). Rig: extend `crates/dreamvm/benches/jit_call_paths.rs` `callext_native`
to a hot-caller-over-a-real-callee shape at realistic K, plus a mix-compile
coverage delta (how many corpus functions flip from interpreted to native).
**Go:** the hot caller staying native beats region-deopt on wall + counters ->
proceed to A1. **No-go:** it nulls -> the program pivots to Track B first and A0
is parked (branch retained per ADR 0023), with the null root-caused (re-entry
cost, shim tax, or callee-cold).

**Correctness gates:** hot-swap reload rewrites the slot and the next call hits
the new generation (the existing `jit_callext_reload.rs` generalises); a deopted
/ purged target's slot reverts to the trampoline with no dangling baked
reference (the retire graveyard covers the transition); differential
interp-equivalence on every routed call; the GC-yield bound preserved.

**Dependency edges:** builds on the landed epoch substrate (P0), the shared-frame
S3 ABI (S3d/S3e), the retire graveyard, the deopt-reinterpret path. Nothing
external blocks it.

**Size:** L. **Deep design (mine + a follow-on design pass on the slot layout,
the trampoline ABI, and the code-index generation model).** The slot-table shape
and the trampoline ABI are the load-bearing design; the wiring is delegable once
they are pinned.

### A1 -- universal cross-module calls over the dispatch slot

**Ships:** drop the co-residence and `ext_callable` restrictions. A compiled
caller stays native across a call to ANY target (recursive, itself
cross-module-calling, any module), resolving through its slot; the caller's hot
loop no longer deopts at cross-module sites. **Row movement:** the primary lever
for the 71.6% ext_call wall and the mix-compile 7.35x / gen_server dispatch
share -- the caller-hot slice of the corpus's 231 sole-ext_call-blocked +
much of the multiply-blocked cross-module set.

**Correctness gates:** the callee runs its own frame / continuation stack over
the shared context (no aliasing of the caller's Y frame); a callee deopt
propagates through the caller correctly (reuse the Shape-1 unwind /
reconstruct-and-resume for the native path, deopt-reinterpret for the boundary);
reductions stay CFG-exact across the boundary (the caller charges the call op,
the callee charges its own body -- the #207 discipline already handles this);
GC-yield bound across the longer native run.

**Dependency edges:** A0. Composes with B (a hot callee wants density).

**Size:** L. **Deep design** for the frame/continuation-sharing discipline across
a non-inlined callee; the per-target admission is delegable.

### A2 -- general tail-call over the dispatch slot

**Ships:** a general tail call (`CallOnly`/`CallExtOnly`) to ANY target lowers to
a slot-resolved native tail call (return the callee status directly, no
continuation), generalising S3e (currently acyclic same-module only) and the
tail-cycle SCC. **Row movement:** the universal OTP tail-call idiom
(state-machine loops, `gen_*` dispatch loops) stays native across module
boundaries -- the tailchain shape at cross-module scope.

**Correctness gates:** the acyclicity / budget-charge reasoning that keeps the
scheduler fair on tail cycles extends to cross-module tail cycles (each hop
charges >= 1, burst-clamped); no unbounded native tail recursion without a yield
point.

**Dependency edges:** A0 (the slot), A1 (the call discipline).

**Size:** M. **Delegable** against A0/A1's ABI once pinned.

### A3 -- funs / apply dispatch

**Ships:** a fun call and `apply` resolve the closure's / MFA's target through
the dispatch slot (BeamAsm resolves both through the fun's dispatchable /
`erts_export_get_or_make_stub`, study section 7). **Row movement:** the 4.3%
`fun_call` blocker -- the higher-order slice (`lists:foldl` / comprehension
helpers / `cerl_trees:mapfold`) stays native.

**Correctness gates:** free-var spill matches `MakeFun` / the interpreter;
arity/tag mismatch raises the exact `badfun`/`badarity` (deopt, not a native
exception); apply's unknown-MFA routes to the trampoline / error handler.

**Dependency edges:** A0 (slot), A1 (call discipline). `MakeFun` free-var
handling exists.

**Size:** M. **Delegable** once A0/A1 land; the free-var + tag-test lowering is
mechanical against the existing shims.

### A4 -- native-body exceptions via cold-catch-split

**Ships:** a body that CONTAINS a `try`/`catch` or a raise on a path admits --
the hot body runs native, and the raise site / catch-handler entry is a COLD
deopt block into the interpreter that owns catch semantics, stacktrace shape, and
`c_p->catches`. **Row movement:** the 8.6% `exception` blocker -- the parser /
compiler pipeline functions (`erl_eval:expr/6`, `v3_core:expr/2`) that carry a
try/catch in an otherwise-hot body.

**Correctness gates:** the cold split is pure up to the raise (whole-region /
Shape-1 re-run reproduces the exact exception + stacktrace, as the static
`erlang:++/2` and `GetRecordField` lowerings already do); the catch counter /
stack state is never touched natively; a fired exception matches C BEAM's class /
value / trace via the interpreter oracle.

**Dependency edges:** the deopt/unwind machinery (exists); independent of A0 in
principle, but the top-20 functions carry BOTH exception AND ext_call, so A4's
row value is only realised once A1 lands (a body that deopts on its cross-module
call anyway gains nothing from a native catch). Sequence AFTER A1.

**Size:** M. **Deep design** on the cold-split admission (which raise/catch
shapes are pure-up-to-deopt); a full native `handle_error` is explicitly OUT
(study section 6 -- does not transfer, not needed absent a hot try/catch body).

### B0 -- unboxed match-context lattice (task #69)

**Ships:** the per-field `shim_bs_match` C-ABI call is eliminated -- borrow the
context's `(base_ptr, bit_len)` ONCE at the S3b loop header, thread `bit_pos` as
a loop-carried SSA value, decode each field natively, re-box `bit_pos` only at
yield / deopt / loop-exit. **Row movement:** binary_parse 18.6x -> single digits;
the bit-syntax slice of protocol / parser code.

**Correctness gates:** the same delicacy as the fixnum lattice -- yield/deopt
materialisation of `bit_pos` back into the boxed context Term, GC-safepoint
correctness at the borrow, byte-identical decode vs the interpreter's
`run_bs_match_commands`. Does NOT hardcode the `Arc<[u8]>` `ArcInner` offset (the
borrow stays a safe call at the loop header only; ADR 0009 -- unsafe needs a
feature gate + evidence).

**Dependency edges:** the fixnum `UnboxedLattice` (the structural twin); the S3b
loop shape. Independent of Track A.

**Size:** L. **Deep design** (feature-sized, per `jit-bs-decode-inline-2026-07-
11.md`). This is the Density-track head and the template B2 generalises.

### B1 -- type-chunk guard / overflow elision (#55, in flight) + the `sadd_overflow` cheap lever

**Ships:** BeamAsm's "skipped overflow test" / "simplified test for small
operands" -- elide entry/first-use tag guards and Add/Sub/Mul overflow checks
where the `.beam` Type chunk proves the operand kind / range (#55). PLUS the
`sadd_overflow`/`ssub_overflow` Cranelift intrinsic to cheapen the checks that
CANNOT be elided (recursion-rows item 7). **Row movement:** 5-10% instruction on
the recursion rows, larger on guard-dense dispatch code.

**Correctness gates:** value-fact trust (not safety-fact); the differential
oracle (JIT-with-facts byte-matches interp-without); each consumer lane keeps
only on a dump-verified instruction drop the lattice was not already removing
(`type-chunk-plumbing.md` measurement gates).

**Dependency edges:** the type-chunk side table (#55 Step 1). Independent of
Track A. The `sadd_overflow` sub-lever is standalone (days-scale) and can land
first.

**Size:** M (the elision consumers) + S (the `sadd_overflow` sub-lever).
**Delegable** -- #55 already has a Step 2 lane plan.

### B2 -- general Term unboxing beyond fixnum

**Ships:** carry more Term shapes (cons cells, small tuples) unboxed through hot
regions, killing the boxed-`Term` clone/drop that is ~18.3% of the gen_server hop
and the shim-per-op tax. **Row movement:** the density half of the message /
compiler rows.

**Correctness gates:** GC-root correctness for unboxed heap references across
yield/deopt; interp-equivalence.

**Dependency edges:** **coupled to the term-model program** (#59 term-build
arena, #40 immediate atoms, #58 copy tax). B2 cannot land ahead of the term
representation it unboxes against -- same sequencing lesson ADR 0017/0013 drew
(do not specialise on top of the wrong substrate). Sequence AFTER the term-model
program's arena/atoms land.

**Size:** XL. **Deep design**, and gated on the term-model program -- not a near
-term lane.

---

## The FIRST increment (dispatchable now)

**A0, scoped to its measurement gate.** Precisely: build the minimal
code-index-versioned per-MFA dispatch slot + the JIT->interpreter trampoline for
ONE non-`ext_callable` callee shape (a same-arity recursive callee that runs its
own frame), route a compiled hot caller's cross-module call through the slot
instead of deopting its region, and A/B it against the current
deopt-at-the-call-site behavior on:
1. `crates/dreamvm/benches/jit_call_paths.rs` extended with a hot-caller-over-a-
   real-callee `callext_native_hot` leg at a realistic K sweep (interleaved wall
   + boot-subtracted `instructions:u`, per the `ideal/README.md` discipline); and
2. a mix-compile coverage delta (count corpus functions that flip interpreted ->
   native with the co-residence + `ext_callable` restrictions relaxed for this
   one shape).

**Deliverable of the first lane:** the go/no-go verdict plus the slot-layout /
trampoline-ABI / code-index-generation design pinned (or the null root-caused and
A0 parked with Track B promoted to lead). This is the single decision the whole
Track A sequence hangs on, and it is cheap to settle before the L-sized build.

Everything downstream (A1-A4) is dispatchable against A0's pinned ABI; B0/B1 are
dispatchable in parallel now (independent of A); Track C is the sibling lane
(#72).

---

## Honesty ledger

**Where BeamAsm does not transfer, and DREAM's own answer (study section 9):**
- *Native-stack-as-Erlang-stack (`E = rsp`, return address = CP, RAS-predicted
  call/ret, O(1) yield).* The biggest fork. DREAM's answer: the process-owned
  continuation stack (defunctionalised CPS) -- yield-safe, GC-walkable, no `rsp`
  repointing. Residual cost ~10-14 ins/node (cont-stack traffic + serial cont-id
  dispatch); the recursion rows PASS the bar with it, so the fork stays DEFERRED
  (re-enters only if the scheduler-seam + type-chunk levers are exhausted AND the
  process-op program independently wants real frames). Safe-Rust / ADR-0009
  posture: the native-stack fork would need asm-level stack control the posture
  forbids.
- *GC-at-native-code (materialise-before-every-alloc + Live counts).* Does not
  transfer AND is not needed -- slot-boundary GC means no mid-region collection;
  DREAM materialises at yield/return only. Do NOT add stack maps.
- *Native exceptions (tagged-catch stack scan + C `handle_error`).* Does not
  transfer (no Erlang stack of tagged CPs). DREAM's answer: deopt to the
  interpreter, with A4's cold-catch-split admitting try/catch BODIES while
  keeping the exceptional path on deopt. A full native `handle_error` is out
  unless a hot try/catch body ever profiles.

**Where payoff is uncertain -- name the cheap measurement BEFORE building:**
- *A0 / universal cross-module (the S3d-null risk).* Cheap measurement = the
  `callext_native_hot` bench leg + mix-compile coverage delta (the first
  increment's gate). Settle go/no-go before the L build.
- *A4 / native-body exceptions.* Uncertain because the top-20 exception-carrying
  functions ALSO carry ext_call -- a cold-catch-split gains nothing while the body
  still deopts on its cross-module call. Cheap measurement = re-run the corpus
  admission model with exception-only relaxed (the corpus doc's tooling) and
  count sole-blocked functions; if ~0 (as W3b Part 2 found for is_tuple-Y),
  sequence A4 strictly after A1.
- *B2 / general unboxing.* Uncertain until the term-model substrate lands;
  measure against the arena/atoms build, not before (the specialise-on-the-right-
  substrate lesson).

**Where the program collides with in-flight work -- sequencing constraints:**
- *Type-chunk consumers (#55).* B1 IS the #55 Step 2 lane; do not duplicate. B1
  and Track A are independent -- run in parallel.
- *The term-model program (#59 arena, #40 immediate atoms, #58 copy tax).* B2 is
  gated on it; A0-A4 are NOT (coverage moves the caller-native boundary
  regardless of term representation, and the density payoff of the newly-covered
  code arrives when the term-model program lands). Do not sequence B2 ahead of
  the arena/atoms.
- *The process-row end-state (#72).* Track C. Shares the CurrentProcessSlot
  substrate; depends on A0 only if a process-op region calls across modules.
  Coordinate the dispatch-slot ABI with #72 so a process-op native region can
  resolve a cross-module send/call target through the same slot.
- *The recursion-row residual (regalloc / cont-id dispatch / `sadd_overflow`).*
  Not on the coverage critical path; the `sadd_overflow` sub-lever (B1) is the
  only cheap piece and is standalone.

**The graveyard this program must not re-enter** (plan.md + the negative-probe
docs): packed continuation words; isolated process-row probes (candidate
ownership, borrowed send, ambient split, alias fast-check); frequency-reordered
cont-id dispatch (select-fold anti-pattern); growth-push capacity-check removal;
SSA reduction charging for generic bodies; register-resident FCALLS for generic
bodies; FxHash on ErlRef-keyed tables (instruction-neutral); the C-ABI process-op
shims (ring +36% cycles). Track A's coverage direction is orthogonal to all of
these -- it moves the caller-native boundary, not the per-op interpreter seam
those probes touched.

---

## v0.8 interop reservations

Flagged by the v0.8 interop scout (the Rust<->BEAM interop lane). These are
downstream consumers and interface constraints the Gate-2 increments must serve
or not regress; they do not change any decision above, but the increments must be
designed with them in view.

1. **A0/A1 have a SECOND consumer: the interop `#[import(inline)]` path.** An
   inline import runs its BEAM callee today by recursive dispatch re-entry on the
   caller's native stack -- the exact per-call re-entry cost measured as a **2.4x
   net LOSS** for leaf-JIT-via-seam (`jit-tier2.md`; the same seam this program's
   A0/A1 exists to replace). The flagship interop example calls a small imported
   BEAM function thousands of times per operation through that path, so the
   mechanism A0/A1 designs to make native->native calls cheap (resolve the callee
   through the per-MFA dispatch slot -- native entry when compiled, interp
   trampoline otherwise -- instead of re-entering dispatch) is ALSO what makes hot
   inline imports viable. **Requirement:** A0's native call entry / calling
   convention must be reachable from interop-generated native code, not only from
   JIT-generated fragments -- i.e. the slot-dispatch entry is a shared public seam,
   not a JIT-internal one. Design A0 so an inline import calls a compiled BEAM
   callee through the same slot the JIT uses.

2. **B1's guard elision constrains the shape of NIF-2 generated decoders.** The
   interop's future typed-conversion derive macros (NIF-2) intend to emit decode
   code the Tier-2 / type-chunk pass can elide guards from. That only works if the
   generated decoder expresses its type checks as **guard-shaped tests** -- the
   recognizable `is_integer` / `is_tuple` / `test_arity` type-test opcodes the JIT
   already lowers and the Type-chunk facts can prove through -- NOT as an opaque
   `match view() { ... }` blob that lowers to a shim call the JIT treats as an
   optimization barrier. **Requirement (on the generated-decoder side):** NIF-2
   derive output must decode via guard-shaped IR tests so B1's specialization can
   see through them; a decoder that hides its discrimination behind an opaque
   view-match forecloses the elision. This paragraph reserves the interface; the
   derive-macro contract is the interop lane's to write against it.

3. **Do not regress the bare-Term BIF fast entry.** The interop boundary
   deliberately keeps a fast bare-Term BIF entry OFF the multi-variant
   `NativeOutcome` discriminant (the NIF-1 `BifReturn` -> `NativeOutcome` fold), so
   a simple BIF does not pay the multi-variant match cost; it is bench-gated as
   **B1 in the interop perf plan** (distinct from this doc's Track-B B1). **Any
   Gate-2 change to BIF call LOWERING -- how the JIT emits `shim_bif1`/`shim_bif2`
   dispatch, or any future re-shaping of the BIF shim ABI -- must not force that
   fast entry through the discriminant.** Treat the bare-Term BIF entry shape as a
   fixed constraint on B1/B2 codegen and check it against the interop B1 bench when
   BIF lowering changes.

## Report-back handle for the next agent

- **End-goal:** the dispatch-table coverage model -- every reachable BEAM
  function native, fragments calling through a code-index per-MFA dispatch slot,
  the process-owned continuation stack as the frame, the interpreter as the deopt
  tier. Three sentences at the top of this doc.
- **First increment:** A0 scoped to its measurement gate -- the minimal dispatch
  slot + trampoline + the `callext_native_hot` / mix-compile-coverage A/B that
  settles the S3d-null risk before the L build.
- **Biggest does-not-transfer:** the native-stack-as-Erlang-stack trick; DREAM
  keeps the continuation stack (deferred fork).
- **Cheap lever:** `sadd_overflow`/`ssub_overflow` (B1 sub-lever, days-scale);
  the study found no unpulled cheap STRUCTURAL BeamAsm trick.
- **This supersedes** the crate doc's "Current state -> Gate-2" step list
  (capability map section 4); when A0 lands, replace that crate-doc section with a
  pointer here rather than re-editing the stale seven steps.
