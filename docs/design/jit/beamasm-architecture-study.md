# BeamAsm architecture study: how OTP's JIT solves the Gate-2 problems

Status: point-in-time architecture study (2026-07-10). It is foundational
reading for the gate-2 JIT program, which remains deferred. JIT Tier 2 is
DEFERRED per ADR 0017 (amended by 0018, bar-reframed by 0019); the runtime
JIT work this study informs is not active implementation. The BeamAsm
citations and transfer verdicts are unchanged reference. Treat "DREAM should
adopt", "in-flight", and "#55" language as the study's recommendations at
time of writing, not as a statement that the work has landed.

Design study, 2026-07-10 (lane GD, task #71). Foundation for
`gate2-capability-map.md` and `gate2-jit-program.md`. Every "BeamAsm does X"
claim below is cited relative to the OTP source tree at `file:line`; the load-bearing
GC claim (section 2) was independently re-verified against the source. No
fabrication from memory (stewardship rule).

Scope: BeamAsm is OTP 29's default amd64-Linux JIT (`emu_flavor=jit`,
`emu_type=opt`), the actual reference every DREAM perf ratio is measured
against. This doc reads its register/frame discipline, GC-at-native-code model,
call/return machinery, cross-module dispatch, exception path, reduction
accounting, and fun/apply resolution, then asks for each: what is DREAM's
equivalent seam today, and does BeamAsm's answer TRANSFER to a Cranelift-hosted,
safe-Rust, moving-young-gen VM. The differences are load-bearing and are stated
as verdicts, not asides.

## Bottom line up front

BeamAsm is a **load-time, per-function template compiler** (asmjit, not an
optimizing pipeline: no inlining, no trace specialisation, no PGO; ADR 0017).
Its speed comes from three structural choices, only one of which transfers
cleanly to DREAM:

1. **The Erlang stack IS the native stack** (`E = rsp`), so a hardware `call`
   pushes a return address that doubles as the BEAM continuation pointer, and
     `ret` + the CPU return-address-stack predict it for free. **Does NOT transfer**:
     Cranelift owns the native frame; DREAM cannot repoint `rsp` into
   process-owned memory without a stack switch on every shim call, and the
   safe-Rust posture forbids the asm-level control this needs. This is the
   single biggest does-not-transfer finding (section 4/9).

2. **GC is precise by MATERIALIZATION, not stack maps.** There is literally
   zero stackmap/safepoint metadata in the entire `erts/emulator/beam/` tree
   (verified: a tree-wide grep for `stackmap|safepoint|stack_map|gc_map`
   returns nothing). Every `test_heap`/`allocate` flushes `HTOP`/`E` into `c_p`
   and hands the collector the x-register array plus a `Live` root count; the GC
   scans only x-regs, the Erlang stack, and the heap, never native machine
   registers. **Transfers as a SIMPLIFICATION**, and DREAM needs even less of
   it, because DREAM's young-gen GC is slot-boundary-only and never fires
   mid-region (section 2).

3. **Universal coverage.** Every function in a loaded module is compiled;
   cross-module calls, funs, and apply all resolve through one dispatch-table
   shape (`ErtsDispatchable.addresses[active_code_ix]`); exceptions unwind
   through C off tagged values on the Erlang stack. There is no "admission
   gate" and no interpreter-primary fallback for loaded modules. **This is the
   axis DREAM's JIT is furthest from**: DREAM admits ~2.4% of recursive
   functions and interprets the rest, and closing it is what `gate2-jit-
   program.md` is about. The dispatch-table shape itself transfers (as a
   code-index-versioned per-MFA slot); the "compile everything" posture is a
   DREAM decision, not a mechanism to copy.

The cheap-lever flags (days-not-weeks) are in section 9. The honest headline:
the study found **no unpulled cheap BeamAsm STRUCTURAL trick**; the big wins
(dispatch table, real frames) are weeks-plus, but it did confirm the one
cheap density lever already identified (`sadd_overflow` intrinsic) and that
DREAM's in-flight type-chunk work (#55) is exactly BeamAsm's "skipped test"
mechanism.

---

## 1. Register / frame discipline

**BeamAsm pins the VM core state in machine registers** (x86-64,
`erts/emulator/beam/jit/x86/beam_asm.hpp`):

```
105:    const x86::Gp registers = x86::rbx;        // base of the x_reg_array
110:    const x86::Gp E = x86::rsp;                // Erlang stack top (NATIVE_ERLANG_STACK)
126:    const x86::Gp c_p = x86::r13;              // the Process*
127:    const x86::Gp FCALLS = x86::r14d;          // reduction counter
128:    const x86::Gp HTOP = x86::r15;             // heap top
135:    const x86::Gp active_code_ix = x86::r12;   // active code generation
```

- **X registers live in an in-memory array, not machine registers** (x86). They
  sit in the per-scheduler `ErtsSchedulerRegisters.x_reg_array`
  (`erl_process.h:626-661`), addressed off `rbx` via `getXRef`
  (`beam_asm.hpp:232-258`). The array is scheduler-local and synced to/from the
  owning `Process` at schedule-out/in (`copy_out_registers`/`copy_in_registers`,
  `x86/process_main.cpp:199-200,276-277`). ARM64 caches the first 6 X regs in
  machine registers (`arm/beam_asm.hpp:106-138`) and must spill them before any
  GC (section 2e); the x86 array-resident choice is the simpler model and the
  one relevant to DREAM.
- **Y registers are real Erlang-stack slots** addressed off `E`
  (`getYRef`, `beam_asm.hpp:260-268`); with `NATIVE_ERLANG_STACK`, `E = rsp`, so
  Y slots are genuine machine-stack memory.
- **FCALLS is a register** (r14d), mirrored to `c_p->fcalls` only at runtime
  boundaries.

**DREAM's equivalent.** DREAM's JIT frame is `JitFrame` (a process-/frame-owned
X-register bank shared across an inlined region, plus `fcalls`), materialised
through the native ABI's frame and direct code-context pointers. X-register-analog
values are held in the shared frame's slab; hot loop-carried values are pulled
into **raw untagged SSA values** (Cranelift virtual registers) and re-boxed only
at region exit; DREAM is *more* aggressive here than BeamAsm, which keeps
values tagged and pays `test sil,1` tag-fiddling in every `i_minus`/`i_plus`
in the historical generated shape. That observation alone establishes no
current CPU or latency advantage. Y
registers are top-relative frame slots (a callee's `Allocate`/`Deallocate` nest
above the caller's in an inlined region).

**Transfer verdict.** The *split* (core VM state pinned, X regs in a
process-resident array, hot values lifted to native registers within a body)
transfers and DREAM already does the interesting part (unboxed hot values). What
does NOT transfer is `E = rsp`: BeamAsm's Y-slots are the native stack; DREAM's
frame is Cranelift-owned and its cross-activation continuation lives in a
separate process-owned continuation stack (section 4). DREAM has no register to
"pin" `c_p` into across shim calls either: the current-process identity is
carried in `ProcessBifCtx` (the CurrentProcessSlot substrate,
`current-process-slot-2026-07-09.md`), a safe-Rust `c_p` analog that stores
identity, never a raw `&mut Process` across ops.

---

## 2. GC at native code: the load-bearing question

**Question asked:** does BeamAsm keep GC precise via stack maps / safepoint
tables that describe live pointers at each call site, OR does it materialise all
live Erlang values into the process struct (x/y/heap) before any call that can
GC, so the collector never scans native machine registers?

**Answer: materialisation, categorically. No stack maps exist.** A tree-wide
grep for `stackmap|safepoint|safe_point|stack_map|gc_map` across
`erts/emulator/beam/` returns **zero matches** (re-verified in this lane). The
mechanism, cited:

**(a) The `Live` count is how roots reach the collector.** Every
`test_heap`/`allocate` funnels through `emit_gc_test`, which passes the live
X-register count as `ARG4` (`x86/instr_common.cpp:153-171`):

```
        a.lea(ARG3, x86::qword_ptr(HTOP, bytes_needed));
        a.cmp(ARG3, E);
        a.short_().jbe(after_gc_check);
        mov_imm(ARG4, Live.get());
        fragment_call(ga->get_garbage_collect());
```

`emit_allocate_heap` / `emit_test_heap` both route here (`:229`, `:265`).

**(b) The `garbage_collect` fragment flushes state into `c_p`, then hands the
GC the x-reg array + Live + fcalls** (`x86/beam_asm_global.cpp:102-152`):

```
        emit_enter_runtime<Update::eStack | Update::eHeap>();   // E->c_p->stop, HTOP->c_p->htop
        a.mov(ARG1, c_p);
        load_x_reg_array(ARG3);                                 // ARG3 = &x_reg_array
        a.mov(ARG5d, FCALLS);
        runtime_call<..., erts_garbage_collect_nobump>();       // (Process*, need, Eterm* xregs, live, fcalls)
```

The collector's signature, `erts_garbage_collect_nobump(Process*, Uint need,
Eterm* x_regs, int live, int fcalls)`, proves it scans exactly `c_p`, its
heap/stack, and the passed x-reg array bounded by `live`.

**(c) `emit_enter_runtime` is the materialisation** (`beam_asm.hpp:733-795`): it
writes `HTOP`, `E`, and (on `eReductions`) `FCALLS` back into the `Process`
struct before the C call. On x86 the X array is already in memory, so
`load_x_reg_array` is just `mov reg, registers`.

**(d) ARM proves the invariant explicitly.** Because ARM caches 6 X regs in
machine registers, its `garbage_collect` passes `Update::eXRegs`, which stores
those register-backed X regs into `x_reg_array` before the runtime call
(`arm/beam_asm_global.cpp:99-127`, spill at `arm/beam_asm.hpp:492-530`). This is
the direct confirmation: roots that happen to sit in native registers are
spilled to the array the GC scans; the GC never walks native registers.

**(e) `gc_bif`'s `Live` operand is DISCARDED on BeamAsm**: guard BIFs are
rewritten to plain `i_bif*` and rely on a prior `test_heap` for root/heap
accounting (`x86/ops.tab:1276-1278`, the leading `_Live` marks it unused). So
the authoritative root count reaches the collector through `test_heap`/
`allocate`, not through the BIF.

### Does this transfer to DREAM? It transfers as a SIMPLIFICATION DREAM barely needs.

Two facts change the calculus:

1. **DREAM's young-gen GC is slot-boundary-only. It never fires mid-region.**
   A JIT'd body allocates into the same slot-collected arena the interpreter
   uses and returns (or yields) BEFORE the next slot-boundary collection
   (`dreamvm-jit-cranelift.md`, "GC safepoints", marked SUPERSEDED). BeamAsm's entire
   materialise-before-every-alloc discipline exists to survive a GC that can
   fire at any `test_heap` mid-execution. DREAM has no such GC point inside a
   region, so it needs **none** of the per-allocation Live-count machinery.

2. **DREAM's discipline is "materialise at yield/return boundaries, not at
   allocation points."** At a yield the region writes compact state (target
   label, pending cont id, x0/y0, cont-stack length) into the process and the
   scheduler parks a `NativeRecursionYieldState`; at return it writes x0 back.
   The GC at the next slot boundary then sees the process x-bank, the Y frame,
   and the process-owned continuation stack as an ordinary rootset, exactly
   BeamAsm's "roots are in x/y/heap, never in callee-saved registers", but
   enforced at a *coarser* granularity (once per region suspension, not once per
   allocation).

**The moving-heap caveat is about DATA, and it cuts the SAME way for both VMs.**
The prompt flags "BeamAsm assumes a non-moving heap for code, DREAM has the C4
moving young gen", but BeamAsm's *code* is also fixed-address once emitted
(section 5), and so is DREAM's Cranelift code once finalised. And BeamAsm's
*data* heap ALSO moves (C BEAM's generational copying GC), which is exactly why
it needs the materialisation discipline. So the moving-young-gen is not a
BeamAsm-vs-DREAM difference; the difference is *when* GC can fire (any alloc vs
slot boundary), and DREAM's answer is strictly cheaper. The one place DREAM must
be careful: raw pointers into the young gen held in Cranelift SSA values across
a region are safe ONLY because no GC moves them mid-region; the moment a design
lets a region span a collection (e.g. a very long straight-line body that must
GC to avoid arena exhaustion), DREAM would owe either a yield-before-exhaustion
check (BeamAsm's fused `lea HTOP+N; cmp E; jbe` limit check, but yielding
instead of collecting) or the full materialisation discipline. This is a real
constraint on the module-level end-goal and is carried as a correctness gate in
`gate2-jit-program.md`, not a blocker.

**Verdict: TRANSFERS, and DREAM's slot-boundary GC makes it a non-problem for
the current region model.** The "GC safepoints" step in the crate doc's old
Gate-2 list is correctly marked SUPERSEDED. Stack maps are NOT the way; DREAM
should never add them.

---

## 3. Reduction / time-slice accounting

**BeamAsm holds FCALLS in r14d, decrements it at function entry, yields on
underflow** (`x86/instr_common.cpp:3233-3234`):

```
        a.dec(FCALLS);
        a.long_().jle(resolve_fragment(ga->get_i_test_yield_shared()));
```

The shared yield stub records the MFA into `c_p->current` and jumps to the
context switch (`:3203-3211`); the suspend saves the continuation into `c_p->i`,
`copy_out_registers`, computes `reds_used = REDS_IN - FCALLS`, calls
`erts_schedule`, and the resume reloads FCALLS from `c_p->fcalls`, restores
HTOP/E, and `jmp c_p->i` (`x86/process_main.cpp:140-251,274-313`). The charge is
coarse (~1 reduction per call-ish unit, yield at 4000), and OTP explicitly
does NOT correct weights for the emulator-vs-asm flavor asymmetry
in the cited historical implementation.

**DREAM's reduction contract.** Current execution must match pinned OTP's
observable reductions and fairness. Matching DREAM's own interpreter alone
cannot establish that contract. Generated checks and cold-yield handling must
preserve the same required count; exact behavior takes precedence over a
historical instruction-budget model. The
[JIT scope](../../crates/dreamvm-core-jit.md) owns the current execution
boundary and its differential coverage.

**Where DREAM pays and BeamAsm does not.** BeamAsm's yield is O(1): the Erlang
stack persists in process memory, so the context switch saves `c_p->i`, copies
live x-regs out. DREAM's yield historically saved a
`NativeRecursionYieldState` that heap-cloned the live continuation-stack Vec and
round-tripped the scheduler (HashMap task lookup, teardown/setup) at
~2500 cycles/yield. The fair native-resume seam
(`native-resume-fair-2026-07-10.md`) closed most of this: it yields at the
budget WITHOUT unwinding and re-enters the same process directly when it is
still the best runnable candidate (R2), turning the measured
`DREAM_JIT_FAST_RESUME` 0.74x ceiling into default behavior (callext -7.5% /
fib -17.2% / mutual -14.0%). What remains is the process-row switch-to-receiver
(the message-passing analog of R2), owned by the sibling process-row lane.

**Transfer verdict.** BeamAsm's "reductions in a register, spill at boundary"
was tried for DREAM's GENERIC bodies and REJECTED (`plan.md` graveyard: shims
mutate `frame.fcalls` in memory across every call, so a register-resident
counter must spill before each shim call anyway; callext ceiling <1%). DREAM's
per-block SSA accumulator (`HotBudget`, flushed at region exits) already banks
the register-resident win for the ONE place it pays: typed hot loops with no
intervening shim call. So the reduction MODEL transfers and is done; the yield
PATH is where the remaining gap lives, and it is a scheduler-seam problem, not a
codegen one.

---

## 4. Call / return between native fragments and the emulator

**Local calls are a direct native `call` to the callee's label**; no dispatch
table intra-module (`x86/instr_call.cpp:80`):

```
    void BeamModuleAssembler::emit_i_call(const ArgLabel &CallDest) {
        erlang_call(resolve_beam_label(CallDest), RET);
    }
```

**The Erlang stack is the native stack, so a hardware return address IS the BEAM
CP** (`beam_asm.hpp:327`, `erlang_call` under `NATIVE_ERLANG_STACK` is a real
`call`; `aligned_call` pads so the return address is 4-byte aligned and thus a
valid tagged CP, `beam_asm.hpp:419`). `return` is a native `ret` after the
reduction check (`instr_call.cpp:43-70`). Tail calls are a bare `jmp`
(`emit_i_call_only`, `:90`). The hardware return-address-stack predicts every
`ret`.

**Shared fragments** keep common sequences out of every module: the
`BeamGlobalAssembler` emits them once, and each module reaches them through a
per-module absolute-`jmp` trampoline (`resolve_fragment` +
`beam_asm_module.cpp:532`, `a.jmp(imm(pair.first))`), deliberately avoiding
rel32 reach limits.

**DREAM's equivalent.** DREAM has three call shapes, all over a SHARED frame
(the S3 ABI, `declare_func_in_func` + `frame_ptr`/`ctx_ptr`):
- **Inline** (S3a): the callee's body is spliced into the caller's one native
  region. This is DREAM's default and it BEATS a native call by ~10% (S3d
  measured native-call as a null-to-slight-loss vs inline) because it pays frame
  setup once per region.
- **Native JIT->JIT call** (S3d/S3e): a `call` to the callee's native entry over
  the shared frame; used for tail calls and the over-budget inline valve.
- **Cont-stack for non-tail recursion**: a defunctionalised-CPS
  `(cont_id, raw_payload)` pair pushed onto a **process-owned continuation
  stack**, with a serial `cmp/je` chain to dispatch the resume block on return.

That last shape is **DREAM's Erlang-stack analog**: a process-owned stack that
survives yield, is GC-walkable as an ordinary rootset, and needs no `rsp`
repointing. It is the safe-Rust answer to BeamAsm's native-stack trick.

**Transfer verdict, the biggest does-not-transfer.** BeamAsm's model (native
`call`/`ret` on a process-owned stack, RAS-predicted, O(1) yield) would delete
DREAM's cont-stack push/pop traffic and serial `cmp/je` dispatch wholesale
(recursion-rows items 1-4, ~10-14 ins/node). It does NOT transfer:
- Cranelift owns the native frame and stack; DREAM cannot make `rsp` point into
  process-owned memory the way `E = rsp` does. Adopting it means an
  enter/leave stack switch (BeamAsm's own runtime-stack dance) on **every shim
  call**, and DREAM's Tier-1 model is shim-heavy.
- The safe-Rust posture (ADR 0009/0023) forbids the asm-level stack control
  BeamAsm hand-writes.
- Deopt would have to reconstruct interpreter frames from a real native stack
  rather than from the explicit `(cont_id, payload)` records DREAM reconstructs
  today.

The recursion-rows doc analyses exactly this fork and **defers it**: with the
boot-subtracted re-baseline the recursion rows PASS the 1.5x bar (mutual 1.35x,
fib 1.29x wall) but sit ~1.2x on counters; the ~10-14 ins/node the fork would
recover is not worth its cost until (a) the scheduler-seam and type-chunk levers
are exhausted AND (b) the process-op native program independently wants real
frames. DREAM's answer stays the process-owned continuation stack. **The one
piece of BeamAsm's call model that DOES transfer is the shared-fragment pattern**
(emit cold/common sequences once, reach them via a trampoline); DREAM's
cold-exit outliner already does this for materialisation code; generalising it
would trim the uniform icache/layout cost ADR 0024 measured (~1.9% task-clock).

---

## 5. Cross-module calls, export entries, code purge / reload

**A remote call resolves through the export entry's dispatch table**
(`x86/instr_call.cpp:120`, `emit_setup_dispatchable_call`, `beam_asm.hpp:582`):
the code loads `Export*`, then indexes `Export->dispatch.addresses[active_code_ix]`
, a `mem(RET, CodeIndex, 3, offsetof(addresses))` i.e. `addresses[code_ix]`
scaled by 8. `Export` leads with the dispatchable (`export.h:40`), and
`ErtsDispatchable` is just the per-code-index native-address array
(`code_ix.h:83`).

**The active-code-index selects old vs new module code.** It is a pinned
register (r12), loaded from the global `the_active_code_index`
(`process_main.cpp:294`) and refreshed on runtime-exit (`beam_asm.hpp:854`).
`ERTS_ADDRESSV_SIZE = ERTS_NUM_CODE_IX + 1 = 4` slots (`code_ix.h:72`) let up to
three code generations plus a save-calls slot coexist. Loading a new module
version installs its native addresses in a different code-index slot; flipping
`the_active_code_index` atomically re-points ALL callers at once.

**Code is fixed-address for its lifetime.** asmjit emits into a `JitAllocator`
(W^X dual-mapped, `beam_jit_main.cpp:77,206`); label fixups and relocation are
resolved ONCE against the final executable base (`relocate_to_base` /
`resolve_cross_section_fixups`, `beam_jit_common.cpp:87`), then the bytes never
move. Purge simply releases the allocation (`beamasm_purge_module`,
`beam_jit_main.cpp:581`); a reload installs a SEPARATE allocation in a new
code-index slot and purge frees the retired one. Absolute pointers into the
pinned region (`Export.addresses[]`, `BeamCodeHeader.functions[]`) are why the
code must stay put.

**DREAM's equivalent.** DREAM has NO per-MFA dispatch table with code-index
slots. Instead:
- A global `code_load_epoch` (AtomicU64, bumped Release-ordered after every
  module_table mutation) plus a per-thread `CraneliftLeafJit` hook that
  **clears its whole JitCache** when the epoch moves (P0). Coarser than OTP:
  whole-cache-clear, not per-module, not per-code-index.
- Cross-module native calls (P1/P2) bake the callee's Cranelift `FuncId` into
  the caller's machine code, guarded by a **per-`CallExt`-site epoch check**
  (`emit_ext_epoch_guard`): if the epoch moved, deopt and re-resolve via the
  interpreter's `module_table`. The callee must be co-resident in the caller's
  per-thread hook cache at compile time AND `ext_callable` (non-recursive, makes
  no cross-module call itself, module-agnostic).
- A `JitCache::retire` graveyard keeps a deopt-evicted callee alive until the
  next epoch clear so a baked literal reference never dangles (the UAF guard).

**Transfer verdict: the shape TRANSFERS and DREAM should adopt it.** OTP's
code-index-versioned per-MFA dispatch slot is strictly better than DREAM's
global epoch + baked-FuncId + whole-cache-clear:
- It makes cross-module calls resolve through a stable slot instead of a baked
  `FuncId`, so the caller does NOT need a per-site epoch guard (the slot itself
  carries the current target; a reload rewrites the slot, exactly like
  `addresses[code_ix]`).
- It lets old and new code coexist per code-index instead of clearing the whole
  cache on every reload.
- It removes the co-residence restriction: any MFA has a slot; a not-yet-compiled
  target's slot points at a JIT->interpreter trampoline (BeamAsm's `not_loaded`
  arm routes to `error_handler` the same way, `export.h:88`).

This dispatch-table adoption is the FOUNDATION increment in
`gate2-jit-program.md`, because the corpus data (section below and the capability
map) says cross-module is 71.6% of what DREAM's JIT cannot admit.

---

## 6. Exceptions and stack traces from native frames

**BeamAsm does not unwind in native code.** A raise stores reason/value/trace
into `c_p->freason/fvalue/ftrace` and tail-calls the C `handle_error` via the
`raise_exception_shared` fragment, which returns the native handler address to
`jmp` to (or NULL to reschedule) (`x86/instr_common.cpp:104`,
`x86/beam_asm_global.cpp:334-379`).

**Catch frames are tagged immediate values on the Erlang stack**, guarded by a
counter. `emit_catch` bumps `c_p->catches` and writes a `make_catch(index)`
immediate into a Y slot (`instr_common.cpp:2986`, `erl_term.h:1385`); the happy
path only inc/decs the counter. Unwinding is a **linear scan of the Erlang
stack** for `is_catch` slots (`next_catch`, `beam_common.c:594`), driven from C,
which then bumps `c_p->stop += CP_SIZE` to fake a native return before jumping to
the handler.

**Stack traces are rebuilt from the CP chain on the Erlang stack**, not the
native call stack: `gather_stacktrace` walks `p->stop -> STACK_START`, records
each `is_CP` return address (`beam_common.c:804`), and `build_stacktrace`
symbolises them via `erts_lookup_function_info`.

**DREAM's equivalent: exceptions DEOPT.** DREAM has no Erlang stack of tagged
CPs and no `c_p->catches` scan. A raise, a `try`/`catch` body, or any op that can
throw currently forces the whole region to the interpreter, which owns exception
shape, stacktrace construction, and catch semantics (this is by design and
correct: the region is pure up to the deopt point, so the interpreter re-run
reproduces the exact `badmatch`/`badarg`/stacktrace). The static-`erlang:++/2`
and `GetRecordField` lowerings explicitly "deopt instead of constructing a native
exception" for this reason. W3b's never-returning-error call-out lowers a
`call_ext erlang:error/1` to an unconditional jump to the deopt/unwind block,
no native exception, no leak on the cold path.

**Transfer verdict: PARTIAL, and DREAM's answer is deliberately different.**
BeamAsm's stack-scan-for-catch and CP-chain stacktrace assume the native stack
IS the Erlang stack (section 4), which DREAM rejected. So DREAM cannot copy the
mechanism. But DREAM does NOT need to for the common case: most exceptions in hot
code are COLD (error paths), and deopt-on-raise is correct and adequate there.
The corpus's 8.6%-primary "exception" blocker is functions whose BODY contains a
`try`/`catch` or a raise, forcing deopt even when the exception never fires on
the hot path. The DREAM increment (A3 in the program doc) is therefore **split
the catch handler to a cold deopt block**: run the body native, and on a raise
(or on entering the catch handler) deopt into the interpreter that owns the
catch, rather than a native `handle_error` analog. A full native catch is a much larger
build (materialise + a Rust `handle_error` + interpreter-frame reconstruction of
the catch target) and is only justified if profiling ever shows a HOT try/catch
body, which OTP-idiomatic code rarely has.

---

## 7. Funs / closures / apply

**A fun is called through the same dispatchable.** `emit_call_fun`
(`x86/instr_fun.cpp:397`) header-tests the `ErlFunThing` (thing_word carries
`FUN_SUBTAG | arity`), loads `entry`, and resolves the native address via
`emit_setup_dispatchable_call`, i.e. `entry.disp->addresses[active_code_ix]`,
the SAME table shape as exports (`erl_fun.h:65`, `beam_asm.hpp:582`). Local funs
spill their free vars into X regs via a per-lambda trampoline before entry
(`instr_fun.cpp:174`). The loader supplies fast paths that elide the box/arity
tests when the tag is known (`instr_fun.cpp:415`).

**`apply` (dynamic M:F/A) resolves to an `Export*` in C**, then dispatches
identically: `fixed_apply`/`apply` read `module`/`function`/`arity` from the X
regs, call `erts_export_get_or_make_stub` (creating a stub that routes to the
error handler if unknown), and the returned `Export*` is indexed
`addresses[code_ix]` (`x86/instr_call.cpp:196-218`, `beam_common.c:1518-1528`).

**DREAM's equivalent: fun calls REJECT / interpret.** The corpus lists
`fun_call` as a 4.3%-primary admission blocker; DREAM's JIT does not lower a fun
call. `MakeFun` builds the closure term but calling it crosses back to the
interpreter.

**Transfer verdict: TRANSFERS, and it is a clean increment ON TOP of the
dispatch table.** Once DREAM has a per-MFA (or per-FuncId) dispatch slot
(section 5), a fun call is: header-test the closure term, resolve its target
FuncId, dispatch through the slot (with the free-var spill DREAM's `MakeFun`
already knows). It depends on the dispatch-table foundation and is sequenced
after it (A2 in the program doc). Apply is the same resolution with a runtime
MFA lookup, lower-frequency, later.

---

## 8. Dispatch-table shape

**Per-module metadata is `BeamCodeHeader.functions[]`**, a flexible array of
`ErtsCodeInfo*`, one per function, filled at codegen with each function's native
entry (`beam_code.h:60,129`, `beam_jit_common.cpp:238`). `ErtsCodeInfo` carries
the MFA and a breakpoint flag; the native entry is the code immediately after it
(`code_ix.h:106`, `erts_codeinfo_to_code`). MFA -> native address: at load the
loader writes each exported function's native entry into
`Export.dispatch.addresses[code_ix]`; local calls hit the callee's asmjit label
directly; remote/fun/apply calls index `addresses[active_code_ix]`.

**DREAM's equivalent.** `JitCache` keyed by `(module, function, arity)` in a
per-thread `JITModule`, storing a Cranelift `FuncId` per compiled function. There
is no process-visible, code-index-versioned dispatch array; resolution is either
a same-`JITModule` `FuncId` (baked) or a deopt.

**Transfer verdict: TRANSFERS as the program's foundation.** DREAM should grow
a persistent, code-index-versioned, per-MFA dispatch slot table (native entry OR
interpreter-trampoline per generation), the direct analog of
`ErtsDispatchable.addresses[code_ix]`. This is the single structure that
universalises cross-module calls, funs, and apply, and it is what the program
doc's first increment builds.

---

## 9. Synthesis: transfer table, biggest finding, cheap levers

| BeamAsm mechanism | DREAM equivalent today | Transfers? |
| --- | --- | --- |
| Core state in pinned regs (c_p/HTOP/E/FCALLS/code_ix) | JitFrame + CurrentProcessSlot + code_load_epoch | Partial: DREAM lifts hot values to native regs (better); has no `c_p` register (safe-Rust identity slot instead) |
| X regs in process-resident array | Shared-frame X slab | Yes (already so) |
| Y regs = native stack slots (`E=rsp`) | Cranelift-owned frame + process-owned cont stack | **NO**: the biggest fork |
| GC precise by materialisation + Live count, no stack maps | Slot-boundary GC, materialise at yield/return | Yes, as a SIMPLIFICATION DREAM barely needs |
| Reductions in a register, dec at entry, spill at boundary | Per-block CFG-exact charge + HotBudget SSA | Yes: DREAM is more precise; register-resident for generic bodies rejected with cause |
| Native call/ret on process stack, RAS-predicted, O(1) yield | Inline / native JIT->JIT call / cont-stack CPS | **NO** for the native-stack half; cont-stack is DREAM's answer |
| Cross-module via `Export.addresses[active_code_ix]` | epoch + baked FuncId + whole-cache-clear + co-residence | Shape transfers; DREAM should ADOPT the code-index slot |
| Exceptions via c_p->freason + tagged-catch stack scan + C handle_error | Deopt to interpreter | Partial: DREAM keeps deopt; adds cold-catch-split, not native handle_error |
| Funs/apply via the fun's dispatchable | Reject / interpret | Yes: clean increment on top of the dispatch table |
| Per-function metadata `functions[]` / dispatch array | JitCache `(m,f,a) -> FuncId` | Transfers as the persistent per-MFA slot table |

**Biggest does-not-transfer finding:** the Erlang-stack-as-native-stack
(`E = rsp`, return address = CP, native call/ret + RAS). It is the source of
BeamAsm's cheap calls and O(1) yields, and it is unreachable for a Cranelift-
hosted safe-Rust VM without a stack switch on every shim call. DREAM's
process-owned continuation stack is the deliberate, already-built substitute; the
residual cost (cont-stack traffic + serial cont-id dispatch, ~10-14 ins/node) is
real but the recursion rows already PASS the bar, so the fork stays deferred.

**Second-biggest finding (a SIMPLIFICATION, not a gap):** BeamAsm's entire
GC-at-native-code discipline (materialise-before-every-alloc, Live counts) exists
to survive mid-execution GC that DREAM's slot-boundary collector does not do.
DREAM needs no stack maps and no per-alloc Live machinery; it materialises once
per region suspension. Do not add stack maps.

**Cheap-lever flags (days, not weeks), with an honest caveat.** The study did
NOT find an unpulled cheap STRUCTURAL BeamAsm trick; the structural wins
(dispatch table, real frames) are all weeks-plus. The genuinely cheap items are
DENSITY levers, and both are already identified rather than newly discovered:
1. **`sadd_overflow`/`ssub_overflow` Cranelift intrinsics** to replace DREAM's
   manual ~4-op xor-sign overflow check per lattice-active Add/Sub
   (a historical code-generation proposal). Cranelift 0.131 has x64 lowering for these;
   hardware flags do it in ~1 extra op. Hits fib's cont-2 add, tailchain's
   per-iteration `Acc+1`, mutual's adds. Days-scale, self-contained, measured on
   the recursion counters. This is NOT how BeamAsm does it (BeamAsm SKIPS the
   check via the type chunk); it is the safe-Rust way to cheapen the check DREAM
   cannot always skip.
2. **Type-chunk guard/overflow elision** is a BeamAsm technique, but DREAM's
   broader July experiment measured inside noise because erlc and the existing
   lattice already removed the hot guards (historical negative lesson retained
   in Git history). A new consumer needs a current guard-dense workload and
   complete measurement.

Everything else BeamAsm does that DREAM lacks (universal coverage, cross-module
dispatch, native funs/exceptions) is tracked in the
[`dreamvm-core-jit` scope](../../crates/dreamvm-core-jit.md) and the
[inside-out optimization map](../../perf/inside-out-optimization-map.md).
