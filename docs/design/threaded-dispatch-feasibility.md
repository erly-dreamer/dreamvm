# Switch -> threaded dispatch feasibility for DREAM's interpreter

Status: research + design (decision input for Daniel)
Date: 2026-06-14
Amends/extends: ADR 0018 (the threaded-dispatch lever it named as the one
remaining dispatch candidate)

## Why this doc exists

ADR 0018 named switch -> threaded dispatch (`become` / guaranteed tail
calls) as the ONE remaining interpreter-side dispatch lever after the
gating-bookkeeping arc, operand pre-resolution, and superinstructions were
exhausted (superinstructions were measured and REVERTED -- adding match
arms perturbs LLVM's layout of the inlined ~592-variant `Dispatcher::run`
match and regressed fib; the documented C12-C16 codegen ceiling). ADR 0018
flagged threaded dispatch as "a candidate, not a shovel-ready win,"
nightly-gated, with an empirically uncertain payoff.

This session's perf measurements made the question load-bearing for Gate 2:
the v0.6 perf bar fails on the **throughput-bound application path**, not
just compute microbenches. Phoenix LiveView under *saturation* (a pipeline
of in-flight requests) is ~52-70x slower than C BEAM -- the SAME order as
the fib/sieve dispatch microbenches -- and PubSub fan-out is ~2-3x over the
1.5x bar (`docs/process/perf-phoenix-liveview-load-2026-06-14.md`,
`perf-bar-current-2026-06-14.md` Gate-2 verdict). The earlier "the dispatch
cliff does not carry into the app path" reading held only for the
latency-bound synchronous floor. Once the workload is throughput-bound, the
dispatch cliff carries straight through. So "can a threaded-dispatch rewrite
close the app-workload gate?" is now THE question, not an academic one.

This doc answers it with measured evidence: a `become` toolchain probe and a
three-way dispatch microbench (inlined match vs stable function-pointer table
vs nightly `become` threaded code), plus a read of DREAM's actual
`Dispatcher::run` structure and the OTP threaded-code source.

## TL;DR -- the answer

**NO-GO on a `become`/threaded-dispatch rewrite for v0.6. Two
independent, each-sufficient grounds:**

1. **Toolchain.** `become` (RFC 3407, the `explicit_tail_calls` feature) is
   nightly-only, unstable, and explicitly marked "incomplete and may not be
   safe to use and/or cause compiler crashes" (rust-lang/rust#112788). DREAM
   ships on **stable 1.92.0** (`rust-toolchain.toml`). There is no stable
   form of guaranteed tail calls. Adopting threaded dispatch means moving the
   VM's hottest, most correctness-critical loop onto an unstable nightly
   feature with a compiler-crash warning -- a posture incompatible with a
   "production-grade drop-in BEAM replacement" v0.6.

2. **Measured payoff is NEGATIVE on DREAM's actual code shape.** A `become`
   threaded-code rewrite on a 256-variant dispatch proxy that mirrors DREAM's
   structure (wide enum, `Result<Step, Err>` ABI, mutable state threaded
   through a `&mut self`-equivalent struct pointer) ran **~1.4-1.8x SLOWER**
   than the inlined match it would replace -- the OPPOSITE of the literature's
   ~2x switch->threaded win. The classic win assumes interpreter state lives
   in CPU registers across handlers (C globals/locals the compiler pins to
   regs); DREAM's `&mut Dispatcher` puts every state field behind a pointer,
   so each function-boundary handler must reload `ip`/`prog`/registers from
   memory, and the per-handler indirect tail jumps all index the same wide
   jump table -- the prediction benefit never materializes while the
   function-boundary and reload costs are paid in full. The stable
   function-pointer-table alternative is even worse: **~3.2-3.6x slower**.

So threaded dispatch cannot close the app-workload gate, because on DREAM's
representation it does not even beat the current switch. The honest
recommendation is to **reframe the bar to match what is achievable** (below)
and pour the dispatch effort into the levers that DO move on stable Rust:
the per-message mailbox/copy path (the saturation + fan-out residual is
dispatch AND per-message heap copy, per `perf-bar-current` section 1) and
the encoding/IR-count attack ADR 0018 already prioritised.

The rest of this doc is the evidence and the design that grounds the verdict.

## 1. Toolchain reality (measured in this environment)

### `become` / `explicit_tail_calls` status

- **Stable (the project pin, rustc 1.92.0):** `#![feature(explicit_tail_calls)]`
  is rejected outright -- `error[E0554]: #![feature] may not be used on the
  stable release channel`. There is no stable path to `become`.
- **Nightly (1.94.0, also installed on this box):** `become` compiles AND
  works. A 100-million-deep mutual-recursion spike
  (`ping`/`pong` each `become`-ing the other) ran in **constant stack** and
  returned the correct result -- proving the tail call is genuinely
  guaranteed (a non-TCO call would overflow the 8 MB stack after a few
  hundred thousand frames). So the feature is real and functional on nightly,
  not a parse-only stub.
- The feature carries the warning: *"the feature `explicit_tail_calls` is
  incomplete and may not be safe to use and/or cause compiler crashes"*
  (tracking issue rust-lang/rust#112788). It is not on a stabilisation track
  with a committed release as of the 2026-01 knowledge cutoff.
- `#[musttail]` as a standalone *attribute* form (the LLVM-`musttail`-direct
  spelling) does not exist as a stable Rust surface; the Rust-level surface
  for guaranteed tail calls IS `become`, gated behind `explicit_tail_calls`.

### A critical `become` constraint discovered (shapes any design)

`become` requires the **caller and callee to have IDENTICAL signatures**
(`error: become requires caller and callee to have matching signatures`).
Concretely:

- Every opcode handler must be `fn(/* uniform state */) -> /* uniform Ret */`.
  You CANNOT pass operands as handler arguments (`become op_load(s, v)` is
  rejected when the dispatcher's own signature is `fn(s) -> R`). Operands must
  be **fetched from the instruction stream inside the handler** -- exactly how
  OTP threaded code works (operands are read relative to the instruction
  pointer, never passed). This is a fundamental shape constraint, not a
  nuisance: it dictates that a DREAM threaded rewrite reads operands via
  `self.process.ip` inside each handler.

### DREAM's toolchain discipline

- `rust-toolchain.toml` pins `channel = "1.92.0"` (stable). The file's own
  comment frames a bump as "a one-line PR that should be reviewed alongside
  the clippy fallout it surfaces" -- i.e. the project pins a *stable* release
  deliberately and treats toolchain moves as reviewed events.
- CLAUDE.md / ADR 0009: safe Rust is the default; `unsafe` is allowed only
  behind a per-crate feature gate with criterion evidence showing >=20% on a
  realistic workload. There is no provision for a nightly-channel feature
  gate, and a nightly *channel* (not just a feature) is a strictly larger
  commitment than gated `unsafe` -- it moves the whole compiler off the
  reviewed stable pin.

**Verdict on toolchain:** guaranteed tail calls are NOT available on DREAM's
required (stable) toolchain. The canonical threaded-code approach is OFF the
table for a shippable v0.6 unless the project adopts a nightly channel for
the entire VM -- which contradicts both the `rust-toolchain.toml` posture and
the production-grade v0.6 goal. This alone is a NO-GO for v0.6; the payoff
measurement below shows it would be a NO-GO even if nightly were acceptable.

## 2. The threaded-code design, mapped onto DREAM specifically

For completeness (and so a future revisit does not re-derive it), here is
what the rewrite would actually look like against DREAM's real code.

### Current shape (`crates/dreamvm-interp/src/lib.rs`)

- `Dispatcher<'a, 'ctx, P: SchedulingPolicy>` (struct at ~line 6617) holds
  `process: &'a mut ProcessImpl<P>`, `cur_module: Arc<DreamModule>`,
  `bif_table`, `proc_ctx: Option<&'a mut ProcessBifCtx>`, `preemptible`, and
  a trace-pid RAII guard. ALL interpreter state lives behind these
  references / in the process struct -- nothing is a loop-local register.
- `Dispatcher::run` (~line 6718) is the trampoline:
  `loop { fetch instr at process.ip; cost = CostModel::cost(instr);
  charge fcalls; if preemptible && should_yield { save dispatch_module;
  return Yielded }; match dispatch_instr(instr, module) { Continue => ...
  Exception(e) => raise_exception(...); terminal => finalize_step } }`.
- `dispatch_instr` (~line 7157) is a `match instr` over ~19 HOT opcodes
  (`Move`, `Call`, `Return`, `GcBif2`, `SelectVal`, ...), each calling an
  existing `op_*(&mut self, ..., module) -> Result<DispatchStep, InterpError>`
  method; everything else falls to `dispatch_cold` (~line 7246, `#[cold]
  #[inline(never)]`, the ~105 rare arms -- the C14 hot/cold split).
- The ABI is `Result<DispatchStep, InterpError>` where
  `DispatchStep::{Continue, Halt, Yield, Wait, WaitTimeout, Hibernate,
  ModuleNotLoaded}` and `InterpError::{Exception, Yielded, WaitingFor*,
  Hibernate, ...}` (enums at ~line 1269 / ~line 942).

**Favorable for a rewrite:** the per-opcode handlers ALREADY exist as
separate `op_*` methods. The hot/cold split is already there.

### What the threaded rewrite would require

1. **Uniform handler signature.** Every `op_*` becomes
   `fn(&mut Dispatcher) -> DispatchOutcome` with NO `instr` / `module`
   parameter (the `become` identical-signature rule). Each handler re-derives
   its operands from `self.process.ip` against `self.cur_module.instructions`
   -- a structural change to all ~140 opcode bodies, each currently destructures
   the `&Instruction` it is handed.
2. **Dispatch tail in every handler.** Each handler ends with: advance `ip`,
   fetch the next `Instruction`, and `become next_handler(self)` -- where
   `next_handler` is selected by a `match` on the next instruction's
   discriminant (or a handler-pointer cached on the instruction). This `match`
   is duplicated (inlined) into every handler -- the threaded-code shape -- so
   each handler has its OWN dispatch branch site.
3. **The per-instruction overhead must move INTO the handlers.** Today the
   loop body does, once per instruction: bounds-check `instructions.get(ip)`,
   `CostModel::cost`, `fcalls` charge, the `should_yield` + `young_alloc_pressure`
   preemption check, and the post-step `pending_self_gc` check. In a threaded
   loop there is no central loop body, so all of this is duplicated into the
   per-handler dispatch tail (or into the `next` selector). This is a large
   correctness surface: reduction accounting, preemption/yield, and the
   self-GC immediate-yield must fire on the SAME boundaries they do now or
   BEAM semantics (preemption fairness, GC rootset soundness) break.
4. **Yield / park / exception escape from the tail-call chain.** Today
   `run`'s `loop` returns `Err(Yielded { resume_ip })` etc. to the scheduler.
   In a tail-call chain there is no loop to `return` from cheaply; the
   terminal outcomes (`Yield`, `Wait`, `Halt`, exception that escapes all
   catch frames) must unwind the chain. Because every `become` is a true tail
   call (the chain IS NOT on the stack -- that is the point), the outcome must
   be threaded as the RETURN VALUE of the uniform handler signature
   (`DispatchOutcome`), and the entry function returns it to the scheduler.
   This works (the proxy does exactly this -- `Halt` returns the value up the
   become-chain), but it means the `Result<DispatchStep, InterpError>` ABI
   must collapse into a single uniform return type carried by `become`.
5. **GC safepoints.** Slot-boundary GC relies on `dispatch_module` being saved
   and the rootset (live X-regs, Y-stack) being consistent at the yield point.
   The threaded rewrite must preserve the exact save points; the
   `pending_self_gc` immediate-yield (which must fire BEFORE the following
   `deallocate`/`return` tears down the frame) is especially delicate in a
   tail-call chain where there is no "after dispatch_instr returns" hook.

None of this is impossible -- it is the standard threaded-interpreter
restructure -- but it is a **deep, whole-loop rewrite of the most
correctness-critical code in the VM** (reduction accounting, preemption, GC
safepoints, exception unwinding all thread through it), on an unstable nightly
feature, for a payoff the next section shows is negative on DREAM's shape.

## 3. The measured payoff -- three dispatch strategies

A synthetic dispatch microbench (throwaway, reverted -- lived in `/tmp`)
modelled DREAM's structure: a wide opcode enum, a `Result`-style step ABI,
mutable interpreter state threaded through a struct pointer (DREAM's `&mut
self` shape), a hot/cold opcode split, and a fib-shaped hot loop (a tight
decrement-and-branch -- the pure-dispatch workload). It is NOT DREAM's real
opcodes; it is a structural proxy to isolate which dispatch MECHANISM LLVM
codegens best. All compiled `-O`. Ratios are strategy / inlined-match
(lower is better; > 1 means the alternative is SLOWER than the current switch).

### Strategy A -- inlined `match` (DREAM's current shape): the baseline.

### Strategy B -- stable function-pointer handler table

`[fn(&mut State, &[Op]) -> Result<Step,()>; N]` indexed by opcode, dispatched
in a loop. The stable-Rust "approximation" ADR 0018 named.

- **7-variant proxy: ~3.2-3.6x SLOWER** than the match.
- The indirect call per opcode + loss of cross-op optimization dominates. On
  stable Rust this is not a contender -- it is far worse than the switch.

### Strategy C -- `become` threaded code (nightly)

Two forms were tested: (a) a naive shared `next()` trampoline each handler
`become`s back into, and (b) TRUE threaded code -- the dispatch fetch+`match`
duplicated (via a macro) into the tail of every handler, so each handler has
its own `jmpq *%reg` dispatch site (confirmed in the emitted asm: `become`
lowers to indirect tail jumps through the jump table, not calls).

- **7-variant proxy: ~PARITY** with the match (0.92-1.13x, noise). At 7
  variants the match is a tiny jump table LLVM already handles perfectly, so
  there is no layout problem to escape and threading buys nothing.
- **256-variant proxy (approaching DREAM's 592): ~1.4-1.8x SLOWER** than the
  match, BOTH forms, stable across runs. This is the decisive number.

### Why threaded code LOSES on DREAM's shape (the load-bearing analysis)

The literature's ~2x switch->threaded win (Ertl & Gregg 2003) and OTP's
computed-goto interpreter both assume the interpreter's hot state -- `pc`,
the operand stack top, key registers -- lives in **CPU registers** that
persist across handlers (in C: file-scope/`register` locals the compiler pins,
or computed-goto keeping everything in one function's register allocation).
The threading win is branch-prediction: each handler's own indirect branch
learns its successor distribution.

On DREAM's shape that assumption breaks two ways, and the asm confirms both:

1. **State is behind a pointer (`&mut Dispatcher`).** `ip`, the instruction
   slice base, X-registers, `fcalls` -- all are struct fields reached through
   `&mut self`. Across a function-boundary handler (which `become` enforces --
   each handler is a separate `fn`), the compiler must RELOAD these from memory
   at the top of every handler; it cannot keep them in registers across the
   tail call the way computed-goto-in-one-function does. The inlined `match`,
   by contrast, is ONE function: LLVM keeps the hot loop's `ip`/state in
   registers across the back-edge. The proxy reproduces exactly this: the
   match's hot loop is register-tight; the threaded handlers reload through the
   `&mut State` pointer.
2. **The indirect jumps still index ONE shared jump table.** Every handler's
   `jmpq *%reg` computes its target via the same `match` over the opcode
   discriminant -- so the branch predictor sees many *sites* but they all
   resolve through the same table; the "distinct successor distribution per
   site" benefit that makes C threaded code fast does not materialize for a
   tagged-enum `match`-based next-selector. (OTP gets it because the handler
   ADDRESS is stored IN the instruction word -- `goto *BeamCodeAddr(Rel)` --
   so there is no shared table lookup at all. Replicating that in Rust would
   require storing `fn` pointers in the loaded instruction stream, which is
   Strategy B's handler-table -- already measured ~3.5x slower.)

The net: the per-handler memory reloads and function-boundary overhead
EXCEED whatever branch-prediction benefit the threading provides, on a
pointer-indirect, tagged-enum interpreter. **DREAM is structurally the wrong
shape for the classic threaded-code win**, and no amount of `become` polish
changes that without also moving all hot state out of `&mut self` into a
register-resident form -- a far larger rewrite than the dispatch mechanism
itself, and one safe Rust does not cleanly express.

### Caveat on the proxy (stated honestly)

The proxy is a structural model, not DREAM's real loop. It does NOT reproduce
the *exact* C12-C16 pathology (where the inlined 592-variant match perturbs
LLVM's codegen of the hot loop itself) -- DREAM already mitigated that with
the C14 hot/cold split (`dispatch_cold` is `#[cold] #[inline(never)]`), and
the proxy's hot path is similarly isolated. What the proxy DOES establish, and
what transfers, is the **direction and rough magnitude**: on a wide-enum,
pointer-indirect, `Result`-ABI interpreter, `become` threading does not beat
the inlined match and the stable handler-table is far worse. A full
in-DREAM threaded rewrite to chase a possibly-different number would be a
multi-week deep rewrite of the VM's most critical loop on an unstable
toolchain -- and the proxy says the expected result is a regression, not a
win. That risk/reward does not justify the build.

## 4. The honest ceiling -- could threaded dispatch close the APP gate?

ADR 0018's math: a BeamAsm-class template JIT buys ~2x (up to ~4x on the most
compute-bound); threaded code buys "some fraction" -- the literature's ~1.3-2x
on dispatch-bound C interpreters. The app-workload argument for GO is: the
application path has MORE non-dispatch work than fib (mailbox, copy, serialize,
socket), so the dispatch FRACTION is smaller and a dispatch win helps
proportionally more -- so even if threaded dispatch can't close fib, maybe it
closes the app workloads.

That argument FAILS here, for a compounding reason:

1. **The measured threaded-dispatch "win" on DREAM's shape is NEGATIVE
   (~1.4-1.8x slower).** There is no fraction to apply -- the lever does not
   improve dispatch on this representation; it regresses it. The premise
   "threaded code buys some fraction of dispatch" assumes the C-style win
   transfers, and the measurement says it does not transfer to a
   pointer-indirect tagged-enum Rust interpreter.
2. **Even granting the optimistic literature ~1.5-2x on dispatch alone**, the
   saturation gap is ~52-70x and is NOT pure dispatch -- it is dispatch PLUS
   per-message mailbox round-trip PLUS per-message heap copy (`perf-bar-current`
   localises ring/gen_server/saturation to "dispatch + copy" and "mailbox +
   dispatch", not dispatch alone). A ~1.5-2x dispatch improvement against a
   ~52-70x gap with a large non-dispatch component does not approach 1.5x. The
   app-fraction argument cuts the OTHER way for the hard case: because so much
   of the saturation gap is mailbox/copy, the dispatch lever -- even a working
   one -- is not the dominant term.
3. **The within-reach part (fan-out, ~2-3x) is the per-message
   amplification path** -- N mailbox deliveries + N copies + N serializations
   per publish. That is mailbox/copy-bound, not dispatch-bound; the lever is
   the per-message heap-copy + mailbox path, not the dispatch mechanism.

**So "threaded dispatch closes the app-workload gate even though it can't
close fib" is NOT plausible.** It can't close fib (ADR 0018 Ground 2,
unchanged), and on DREAM's shape it doesn't even produce a dispatch win to
apply to the app path; the app gate's dominant residual under saturation is
dispatch + per-message mailbox/copy, where the copy/mailbox term is the one a
working dispatch lever would not touch.

## 5. Recommendation

### NO-GO on a `become` / threaded-dispatch rewrite for v0.6.

Grounds (either sufficient): (1) `become` is nightly-only/unstable with a
compiler-crash warning, and DREAM ships stable -- adopting it moves the VM's
hottest loop onto an unstable channel, incompatible with production-grade
v0.6; (2) measured payoff on DREAM's representation is a ~1.4-1.8x
*regression*, not a win, because `&mut self`-indirect state defeats the
classic register-resident threaded-code advantage. The stable function-table
alternative is ~3.5x slower -- also a NO.

This confirms and tightens ADR 0018's "candidate, not shovel-ready":
the candidate, when actually measured against DREAM's shape, is a regression.
ADR 0018 left the door open pending "`become` stabilisation OR a measured
handler-table that beats the switch." **This doc measures both and closes the
door for v0.6:** the handler-table loses (~3.5x), and `become` -- even when it
works (nightly) -- loses (~1.4-1.8x) on the pointer-indirect representation.
The door can reopen ONLY if BOTH (a) `become` stabilises on a release DREAM is
willing to pin AND (b) the interpreter's hot state is first refactored to a
register-resident form (a separate, large change) -- a contingency far enough
out that it is not a v0.6 lever.

### Reframe the bar (the part Daniel must ratify)

ADR 0018 already reframed fib (the pure-dispatch microbench) as "gated at
best-achievable-by-the-interpreter, not 1.5x." This session's saturation
finding extends the same honesty to the application path. The reframed bar:

- **Application workloads (Phoenix LiveView, dist throughput, cold start) on
  the LATENCY-bound / realistic-mix shapes: gated at 1.5x** (unchanged --
  DREAM PASSES the synchronous floor, cold start, RSS, and is on-the-bar for
  dist).
- **Application workloads under SATURATION / message-amplification: gated at
  best-achievable-by-the-in-scope-substrate-levers, NOT 1.5x for v0.6**, with
  the residual documented as the safe-Rust switch-interpreter dispatch floor
  PLUS the per-message mailbox/copy cost -- the same structural floor ADR 0018
  named for fib, now shown to surface in the app path once it is
  throughput-bound. This is the saturation analogue of ADR 0018's fib
  microbench-floor note: name the deviation loud, do not silently drop the
  workload.
- **Pure-dispatch compute microbenches (fib): unchanged from ADR 0018** --
  best-achievable, not 1.5x.

The in-scope levers that DO move on stable Rust and SHOULD absorb the
dispatch budget instead of a threaded rewrite (priority order, from ADR 0018 +
`perf-bar-current`): (1) the **per-message mailbox round-trip + heap-copy
path** (the dominant non-dispatch term in saturation/fan-out/gen_server/ring);
(2) **instruction encoding** -- operand pre-resolution to flat indices, and
*selective* superinstruction fusion done WITHOUT growing the inlined hot match
(e.g. fused arms routed through `dispatch_cold` or a separate pre-pass so they
do not perturb the hot-loop layout that C12-C16 showed is fragile); (3) **IR
instruction-count reduction** (register allocation / `Move` elimination). None
need nightly or `unsafe`.

### Effort / risk if a future revisit ever goes GO (for the record)

- Effort: multi-week. It is a whole-loop rewrite touching reduction
  accounting, preemption/yield, GC safepoints, and exception unwinding (all
  thread through `Dispatcher::run`), plus rewriting ~140 `op_*` bodies to the
  uniform no-arg signature with self-fetched operands.
- Risk: HIGH. Nightly channel for the whole VM; an "incomplete, may crash the
  compiler" feature on the hottest loop; correctness surface = the entire
  preemption + GC-safepoint contract.
- Expected payoff per the measurement: NEGATIVE on the current representation.
- Therefore: not a v0.6 lever, and not authorised by this doc.

## Would an ADR be needed for GO? (sketch, since the recommendation is NO-GO)

If a future revisit ever flips to GO it would need a fresh ADR
("switch -> threaded dispatch adoption") that must, at minimum:

1. Cite a `become`/`explicit_tail_calls` STABILISATION on a release DREAM
   will pin (the `rust-toolchain.toml` bump reviewed per its own comment), OR
   justify a nightly channel for the whole VM against the production-grade
   v0.6 / ADR 0009 stable-default posture.
2. Show, with a criterion benchmark IN DREAM (not a proxy), a measured win
   over the inlined match on a realistic instruction stream -- the ADR 0009
   >=20%-on-a-realistic-workload bar applied to dispatch -- which REQUIRES
   first refactoring hot state out of `&mut self` into a register-resident
   form (a prerequisite this doc identifies as the actual blocker).
3. Specify how reduction accounting, preemption fairness, GC-safepoint
   rootset soundness, the `pending_self_gc` immediate-yield, and exception
   unwinding survive the tail-call restructure -- with differential-oracle
   evidence (ADR 0008) that BEAM semantics are unchanged.

Until all three hold, the lever stays DEFERRED -- now with a measured
regression on record, not just "empirically uncertain."

## Cross-references

- ADR 0018 (`docs/decisions/0018-jit-tier2-trigger-re-evaluation.md`) -- named
  threaded dispatch as the one remaining dispatch candidate, nightly-gated,
  payoff uncertain; this doc measures it and closes the door for v0.6.
- ADR 0017 (`0017-jit-tier2-scope.md`) -- the BeamAsm ~2x ceiling Ground 2
  rests on (a JIT cannot close fib either).
- ADR 0009 (`0009-...`) -- the unsafe/feature-gate + >=20%-realistic-workload
  bar a future GO would have to clear (and the nightly-channel question it
  does not even cover).
- `docs/process/perf-phoenix-liveview-load-2026-06-14.md` -- the saturation
  (~52-70x) + fan-out (~2-3x) measurement that made this question
  load-bearing.
- `docs/process/perf-bar-current-2026-06-14.md` -- Gate-2 verdict; the
  per-workload residual localisation (dispatch + mailbox/copy, NOT dispatch
  alone) that defeats the app-fraction GO argument.
- `crates/dreamvm-interp/src/lib.rs` -- `Dispatcher` (~6617), `run` (~6718,
  the trampoline + reduction/yield/self-GC boundaries), `dispatch_instr`
  (~7157, the hot match), `dispatch_cold` (~7246, the C14 split), the
  `op_*` handler methods, `DispatchStep` (~1269) / `InterpError` (~942).
- OTP threaded-code dispatch: `~/github/erlang/otp/erts/emulator/beam/emu/
  beam_emu.c:70` -- `#define Goto(Rel) goto *((void *)BeamCodeAddr(Rel))`
  (the handler address is stored IN the instruction word; no shared table
  lookup -- the property DREAM's tagged-enum `match` next-selector cannot
  replicate without storing `fn` pointers in the stream, i.e. the
  already-slower handler table). Note the same file's comment that OTP does
  NOT even align the OpCase labels because forcing alignment cost ~5% -- a
  measure of how codegen-fragile threaded interpreters are.
- `rust-toolchain.toml` -- the stable 1.92.0 pin; rust-lang/rust#112788 --
  the `explicit_tail_calls` tracking issue (incomplete, unstable).
