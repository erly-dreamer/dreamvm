# 0018: JIT Tier 2 trigger re-evaluation after the dispatch-arc audits

Status: Accepted
Date: 2026-06-13

Amends ADR 0017 (still in effect; both apply).

Further adjudicated by ADR 0019 (bar-level reframe + Phase-0.5 aggregate gate).

## Context

ADR 0017 DEFERRED JIT Tier 2 out of the v0.6 critical path with a
pre-specified trigger: Tier 2 arms iff, after the substrate program
lands and the bar is re-measured, *a named workload still misses 1.5x
AND a profile attributes the residual to interpreter dispatch* (not GC,
allocation, messaging, or scheduling). The DEFER reasoning rested on the
boxed-`Term` representation being the measured root cause -- a cost below
the JIT that a ~2x BeamAsm-class template JIT cannot recover.

Two findings since ADR 0017 and the post-N3 re-measurement
(`docs/process/substrate-progress-post-n3.md`) change the calculus
enough to warrant re-adjudicating the trigger explicitly rather than
leaving it to the next ad-hoc reading:

1. **The representation lever has largely fired.** N3 step 4 flipped
   `Term` to a tagged 8-byte word (`size_of::<Term>() == 8`,
   compile-asserted). The post-N3 re-measurement is the cleanest run of
   the arc and still shows four of five compute workloads missing 1.5x:
   fib ~69x (post-A4 ~61x), sieve ~1043x, ring ~95x, gen_server ~19x.
   factorial PASSES (~0.49x, DREAM faster). The boxed-`Term` cost ADR
   0017 named as the dominant gap is no longer the residual on fib --
   small ints are immediate, drop glue is gone for the immediate case.

2. **The gating-bookkeeping dispatch arc is EXHAUSTED.** The A4-audit
   (every hot opcode's trace/call-count/profile-only work is now gated
   behind a cheap "is any tracing active?" probe -- `op_call`'s A4 gate
   was the last unguarded one) and the A5 audit (the per-frame
   `call_stack` `Arc` clone is not a measurable bottleneck) jointly
   conclude that fib's residual is no longer *gateable bookkeeping*. It
   is **genuine per-instruction interpreter dispatch cost** -- a
   PURE-DISPATCH residual. On the *letter* of ADR 0017's trigger, fib
   now qualifies: it misses 1.5x AND the residual is dispatch-attributable.

This ADR answers: does fib's now-pure-dispatch residual ARM the trigger?
And -- the question ADR 0017 did not ask -- is there an INTERPRETER-side
dispatch lever short of the JIT that ADR 0017 implicitly treated as
absent when it equated "dispatch residual" with "JIT territory"?

## The decisive research finding: switch dispatch vs threaded dispatch

ADR 0017's trigger reads "the residual is dispatch-attributable" as a
synonym for "Tier 2 (type-specialised native dispatch) is the lever."
That equivalence is **false**, and finding out why is the load-bearing
result of this re-evaluation.

**DREAM's interpreter dispatches by a `match` over a 592-variant
`Instruction` enum.** The driver loop (`crates/dreamvm-interp/src/lib.rs`,
the `dispatch_loop` around line 6298) is:

```text
loop {
    let instr = module_arc.instructions.get(self.process.ip);   // bounds-checked slice index
    let cost  = P::CostModel::cost(instr);                       // reduction charge
    if should_yield(...) { return Yielded; }                    // preemption check
    match self.dispatch_instr(instr, module) { ... }            // match instr { Move => .., Call => .., ... }
}
```

`dispatch_instr` is a `match instr { Instruction::Move {..} =>
self.op_move(..), Instruction::Call {..} => self.op_call(..), ... }`. The
`Instruction` is a *pre-decoded* loaded form (a Rust enum value in a
`Vec<Instruction>`), not a byte re-decode -- so DREAM is already a
"decoded-threaded" interpreter in the loose sense. But the dispatch
*mechanism* is a compiler-lowered switch: bounds-check, compute a jump
into a jump table, branch, and -- critically -- return through the `match`
to the top of the loop after every opcode. There is one central
mispredict-prone indirect branch per instruction.

**OTP's interpreter dispatches by computed-goto threaded code.** Built
with `-DUSE_THREADED_INTERPRETER`, each loaded instruction word carries
the *address* of its handler label (`&&lb_##OpCode`), and the dispatch
primitive is (`~/github/erlang/otp/erts/emulator/beam/emu/beam_emu.c:70`):

```c
#  define Goto(Rel)   goto *((void *)BeamCodeAddr(Rel))
```

Each opcode handler ends by computing the *next* instruction's handler
address and jumping straight to it -- no return to a central loop, no
re-dispatch through one shared switch. The branch predictor sees a
*distinct* indirect branch site per opcode, which on real bytecode
streams predicts far better than a single shared switch (each opcode's
successor distribution is learnable independently). This is a documented,
decades-old interpreter speedup (the "threaded code" / "context
threading" literature; Ertl & Gregg, "The Structure and Performance of
Efficient Interpreters", 2003, measure ~2x switch->threaded on real
interpreters).

The decisive inference: **the layer BeamAsm gives its ~2x amplification
*on top of* is the threaded-code interpreter, not a switch interpreter.**
ADR 0017 correctly established that BeamAsm buys ~2x over the *OTP
interpreter*; what it did not surface is that the OTP interpreter is
*already* a threaded-code interpreter, and that threading is part of how
OTP's *interpreter baseline* is fast before the JIT ever runs. DREAM's
interpreter is a switch interpreter. So there is a genuine
interpreter-side dispatch lever -- switch -> threaded -- that sits
*between* "the A-series gating wins" (exhausted) and "the JIT" (a ~2x
amplifier ADR 0017 already showed cannot close 61x alone).

### Is a threaded-code rewrite actually available in Rust?

This is where the lever is real but **caveated**, and the caveat matters
for the verdict.

- **Computed-goto (`goto *ptr`) does not exist in Rust.** There is no
  stable `&&label` / `goto *` in the language. The C technique is not
  directly portable.
- **The Rust-idiomatic equivalent is tail-call threading**: each opcode
  handler is a function that *tail-calls* the next opcode's handler
  (`become next_handler(state)` under the proposed `explicit_tail_calls`
  feature, RFC 3407), giving the same per-opcode distinct-branch-site
  dispatch without a central switch. `become` is **nightly-only and
  unstable** as of the pinned toolchain (1.92); DREAM ships on stable.
  Without guaranteed tail calls, a function-per-opcode threading scheme
  risks unbounded stack growth (the dispatch chain is the call stack),
  which is unacceptable for an interpreter that must run arbitrarily long
  reduction slices.
- **The portable-stable approximations** (a `[fn(&mut State) -> Next;
  N]` handler-pointer table indexed by opcode, hand-written to encourage
  the optimizer to keep each call site distinct; or LLVM's
  `musttail`-via-`become` once stabilised) buy *some* of the prediction
  win but not the full computed-goto behaviour, and their realized gain
  on Rust/LLVM is empirically uncertain -- LLVM has historically
  *merged* the tail dispatches back into a shared branch, defeating the
  point (the well-known "LLVM defeats threaded interpreters" problem;
  it is exactly why `musttail`/`become` was pursued).

So the honest finding is: **a switch->threaded dispatch rewrite is a
REAL interpreter-side lever that ADR 0017 did not consider, its OTP
analog is load-bearing for the OTP interpreter baseline, and its
plausible ceiling is ~1.3x-2x on dispatch-bound code -- but on *stable
Rust today* it is not cleanly expressible, and its realized payoff is
uncertain pending either `become` stabilisation or a measured
hand-rolled handler-table experiment.** It is a candidate, not a
shovel-ready win.

Two adjacent, *more* shovel-ready interpreter-side dispatch levers exist
and are stable-Rust-available, which ADR 0017 also did not enumerate:

- **Tighter instruction encoding / operand pre-resolution.** The 592-way
  `Instruction` enum is wide; superinstructions (fusing common opcode
  pairs the way OTP's loader fuses, e.g. `move`+`call`, `is_eq_exact`+
  conditional) and pre-resolving register operands to flat indices at
  load time cut per-instruction work without any unsafe or nightly
  feature. This is the same *class* of win the A-series chased, but on
  the *opcode-stream* axis rather than the per-opcode-bookkeeping axis.
- **A register-allocation / SSA pass in `dreamvm-ir`** that reduces the
  number of `Move`/spill opcodes fib executes per recursion -- fewer
  instructions dispatched is strictly fewer dispatches, independent of
  per-dispatch cost. fib's measured ~10.5 term operations per non-leaf
  call (ADR 0013) is an instruction-*count* the IR layer can attack.

These three (superinstructions, operand pre-resolution, IR-level
instruction-count reduction) are interpreter/IR-side, stable-Rust,
no-new-unsafe levers that the A-series did not cover and that come
*before* either a threaded-dispatch rewrite or the JIT in the priority
order.

## Decision

**JIT Tier 2 stays DEFERRED. The trigger does NOT arm, despite fib's
residual now being dispatch-attributable on the letter of ADR 0017.**
Two independent grounds, either sufficient:

### Ground 1 -- the dispatch *arc* is not exhausted; the dispatch *bookkeeping* is

ADR 0017's trigger fires when the residual is dispatch-attributable AND
the implied lever is Tier 2. The A4/A5 audits prove the residual is
dispatch-attributable; they do **not** prove the JIT is the only or the
next dispatch lever. They prove one *sub-arc* -- removing
ungated-per-opcode bookkeeping -- is exhausted. The dispatch *mechanism*
itself (switch -> threaded), the *encoding* (superinstructions, operand
pre-resolution), and the *instruction count* (IR register allocation)
are three further interpreter/IR-side dispatch levers, none touched, all
ahead of the JIT in the priority order, and at least two of them
(encoding, count) shovel-ready on stable Rust. The trigger's spirit --
"reach for Tier 2 only when the interpreter path is genuinely out of
dispatch levers" -- is not met: the interpreter path has un-pulled
dispatch levers that are cheaper, lower-risk, and do not require the
non-leaf JIT call ABI that is Tier 2's single biggest coverage gap.

### Ground 2 -- even fully armed, Tier 2 cannot reach fib's bar; the math forecloses GO-as-mechanism

This is the harder constraint and it is dispositive. fib's residual is
~61x (post-A4). A BeamAsm-class template JIT's measured ceiling is ~2x
(ADR 0017's own evidence; ~4x on the most compute-bound). Even granting
fib the optimistic ~4x, ~61x / ~4x = ~15x -- still an order of magnitude
past the 1.5x bar. **Tier 2 alone does not get fib to the bar regardless
of when it lands.** Arming the trigger would commit a large, multi-quarter
effort (the non-leaf JIT->JIT / JIT->interpreter call ABI, the
type-guard-tree specialisation, per-call-site stack maps) that, by ADR
0017's own measured BeamAsm number, closes less than a tenth of fib's
gap. That is the definition of optimizing the wrong layer at the wrong
time. The remaining ~15x-after-an-optimistic-JIT must come from the
interpreter (encoding, instruction count, threaded dispatch) regardless;
so the interpreter levers are on the critical path whether or not the JIT
ever lands, and the JIT is at best a final ~2x amplifier *after* they do.

### The trigger, refined (the part ADR 0017 under-specified)

ADR 0017's trigger conflated "dispatch-attributable residual" with "Tier
2 is the lever." This ADR refines it: **a dispatch-attributable residual
arms Tier 2 only when the interpreter-side dispatch levers are ALSO
exhausted -- specifically the instruction encoding (superinstructions,
operand pre-resolution), the IR instruction count (register allocation /
Move elimination), AND the dispatch mechanism (switch -> threaded, if and
when `become`/`musttail` is stable or a measured handler-table beats the
switch).** Tier 2 arms iff, after those land and re-measurement, a
workload *still* misses 1.5x, the residual *still* profiles as
per-instruction dispatch, AND the gap is within the ~2x-4x a template
JIT can plausibly close (so the JIT is the lever that finishes the job,
not a token contribution to a gap the interpreter must mostly close
anyway).

The JIT *correctness* items (reduction accounting / anti-spin, Trap-shim
correctness) remain v0.6-IN independent of this DEFER, unchanged from ADR
0017.

## The perf-bar reframing (the honest verdict ADR 0017 stopped short of)

ADR 0017 declined to change the 1.5x number, adding only an "honesty
note" that the bar is vs BeamAsm-C-BEAM reached via the interpreter. With
the representation lever now fired and fib *still* at ~61x with the
residual being genuine per-instruction dispatch, the question ADR 0017
deferred is now answerable: **is fib-at-61x the interpreter's floor, and
is "comparable to C BEAM on a compute microbenchmark" the right v0.6
gate?**

The reframing, decided here:

1. **fib ~61x is NOT yet the interpreter floor, but the floor is well
   above 1.5x.** The un-pulled interpreter levers (encoding, instruction
   count, threaded dispatch) plausibly contribute another ~2x-4x
   *combined* on a pure-dispatch workload (literature + OTP-analog
   evidence), taking fib from ~61x toward ~15x-30x. That is a real
   improvement and worth pursuing. But it does **not** credibly reach
   1.5x on fib by the interpreter alone, and -- per Ground 2 -- the JIT
   does not close the remainder either. **The honest position is that
   ~1.5x on fib specifically is not reachable by any v0.6-scoped lever.**
   fib is a near-pure dispatch microbenchmark: it isolates exactly the
   one thing a tagged-word switch interpreter in safe Rust pays that a
   threaded-code interpreter feeding a copy-patch JIT (C BEAM) does not.
   Closing it to 1.5x would require *both* a threaded/JIT dispatch tier
   *and* the kind of cross-instruction work ADR 0017 explicitly rules
   out of scope.

2. **Therefore the v0.6 compute-microbench gate is reframed, not the
   1.5x number.** The 1.5x bar stays the *aggregate* commitment across
   the named workload classes and stays correct for the application
   workloads (Phoenix LiveView, distribution throughput, cold start) and
   for the realistic compute mix. But the *pure-dispatch microbenchmark
   floor* is acknowledged: **fib-class pure-call-recursion microbenches
   are gated at "best-achievable by the in-scope interpreter levers,"
   not at 1.5x**, with the residual documented as the structural cost of
   a safe-Rust switch interpreter vs a threaded-code-interpreter-plus-
   copy-patch-JIT reference. This is not loosening the bar to flatter
   DREAM; it is naming the one workload where the bar as literally stated
   is unreachable by v0.6-scoped means and saying so loudly, per the
   beam-compatibility "flag deviations, never silent" discipline applied
   to perf.

3. **The realistic v0.6 perf gate is the named *application* workloads
   under the C4 collector + the scheduler, plus the compute mix, not the
   fib microbench in isolation.** Phoenix LiveView under load,
   distribution throughput, and cold start are message/IO/boot-bound --
   exactly where BeamAsm itself contributes ~1x (ADR 0017's own
   evidence) and where DREAM's gap is GC/allocation/messaging/scheduling,
   addressed by C4 (the cons-arena copying collector), the scheduler
   levers, and the mailbox path -- none of which is the JIT. The
   microbenches (sieve, ring, gen_server) likewise miss for
   GC/allocation (sieve ~1043x -> C4), spawn/scheduling (ring ~95x ->
   scheduler), and messaging (gen_server ~19x -> mailbox) -- confirmed,
   none dispatch-dominated, none Tier 2 territory. **Of the five named
   compute workloads, only fib is dispatch-dominated, and fib is the one
   the bar-as-stated cannot reach. That asymmetry is the finding: the
   perf bar's risk is concentrated in GC/messaging/scheduling substrate
   levers, not in the JIT, and the single dispatch-dominated workload is
   a microbench artifact, not a representative production path.**

## Consequences

- **Tier 2 stays CONTINGENT/DEFERRED** -- classification unchanged from
  ADR 0017; this ADR adds the refined trigger (dispatch-attributable AND
  interpreter dispatch levers exhausted AND gap within template-JIT
  reach) and the foreclosing arithmetic (even armed, ~2x-4x cannot close
  fib's ~61x).
- **A new interpreter/IR dispatch lever class is named and prioritised
  ahead of the JIT**: (a) instruction encoding -- superinstructions +
  operand pre-resolution (stable Rust, no unsafe); (b) IR instruction
  count -- register allocation / `Move` elimination (stable Rust); (c)
  dispatch mechanism -- switch -> threaded via `become`/`musttail` when
  stable, or a measured handler-table (nightly-gated / experimental).
  These slot into the priority order from `substrate-progress-post-n3.md`
  *above* the JIT and *after* C4 / scheduler / mailbox (which dominate the
  non-fib residuals). They are candidates for a follow-on design doc, not
  decided-to-build here.
- **The perf bar gets a microbenchmark-floor note**, not a number change:
  `performance-bar.md` and `02-roadmap.md` acknowledge that fib-class
  pure-dispatch microbenches are gated at best-achievable-by-interpreter,
  with the ~1.5x-unreachable residual documented as the safe-Rust-switch-
  interpreter structural cost. The aggregate 1.5x commitment across the
  application + compute-mix workloads is unchanged.
- **ADR 0017 remains in effect**; this ADR amends its trigger definition
  and supplies the perf-bar reframing ADR 0017 explicitly deferred ("the
  bar's framing needs one honesty note rather than a number change" ->
  now: the honesty note is the named microbench floor).
- **No code lands from this ADR.** It is an adjudication. The interpreter
  dispatch-lever experiments (a) and (b) are shovel-ready candidates for
  a future chunk; (c) waits on `become`/`musttail` or a measured probe.

## Alternatives considered

### A. GO -- arm Tier 2 now (fib's residual is dispatch-attributable on the letter of the trigger)

Rejected on Ground 2: even fully armed, a ~2x-4x template JIT cannot
close fib's ~61x to 1.5x (it closes <1/10th of the gap), so GO-as-the-
mechanism is foreclosed by ADR 0017's own measured BeamAsm number. And
on Ground 1: the interpreter still has un-pulled, cheaper, lower-risk
dispatch levers (encoding, instruction count, threaded dispatch) that
must come first. Arming Tier 2 would commit the multi-quarter non-leaf
call-ABI + specialisation effort for a token contribution to a gap the
interpreter must mostly close regardless.

### B. Loosen the 1.5x number (e.g. "within 5x on compute microbenches")

Rejected. The 1.5x bar is correct for the application workloads and the
realistic compute mix, where the residuals are GC/messaging/scheduling
(substrate levers, trending) not dispatch. Loosening the headline number
would forgive the sieve/ring/gen_server gaps that C4 + scheduler + mailbox
*can* close. The right adjustment is the targeted microbench-floor note
on the one dispatch-dominated workload (fib), not a blanket loosening.

### C. Commit to a threaded-dispatch rewrite as a v0.6 lever now

Rejected as a *commitment*, kept as a *candidate*. Computed-goto is not
in Rust; the tail-call equivalent (`become`) is nightly/unstable and
DREAM ships on stable; a hand-rolled handler-table's realized gain on
LLVM is empirically uncertain (LLVM has historically merged the
dispatches). The cheaper encoding/instruction-count levers come first and
may move fib enough to make the threaded-dispatch question moot for v0.6.
Revisit when `become`/`musttail` stabilises or after a measured
handler-table probe beats the switch on a realistic stream.

### D. Declare fib out-of-scope for the perf bar entirely

Rejected. fib is a named workload (`performance-bar.md` class 2) and a
real call-hot-path signal; dropping it would hide the dispatch-floor
finding rather than document it. The microbench-floor note keeps fib
measured and the deviation flagged loud, per the beam-compatibility
discipline applied to perf -- the opposite of a silent scope cut.

## Cross-references

- ADR 0017 (`0017-jit-tier2-scope.md`) -- the DEFER this ADR amends; the
  pre-specified trigger this ADR refines; the BeamAsm ~2x evidence Ground
  2 rests on.
- ADR 0013 (`0013-narrow-term-representation.md`) -- the representation
  lever that has now largely fired (N3 step 4, 8-byte `Term`); the C4
  cons-arena follow-on that dominates the sieve residual.
- ADR 0014 (multi-scheduler) -- the scheduler levers for the ring /
  gen_server residuals.
- ADR 0009 (feature-gated unsafe) -- governs a `become`/handler-table
  threaded-dispatch experiment if it ever needs `unsafe` or a feature
  gate (the `unsafe-threaded-dispatch` gate named in `performance-bar.md`).
- `docs/process/substrate-progress-post-n3.md` -- the re-measurement this
  ADR re-adjudicates; gets the trigger-refinement + microbench-floor note.
- `docs/stewardship/performance-bar.md`, `docs/design/02-roadmap.md` --
  get the fib microbench-floor note.
- `crates/dreamvm-interp/src/lib.rs` (`dispatch_loop`, `dispatch_instr`)
  -- the switch-over-enum dispatch this ADR identifies as the un-pulled
  threaded-dispatch lever.
- `~/github/erlang/otp/erts/emulator/beam/emu/beam_emu.c:64-70` -- the
  computed-goto `Goto(Rel)` threaded-code dispatch the OTP *interpreter*
  baseline uses (the decisive research fact: the layer BeamAsm amplifies
  is already threaded).
