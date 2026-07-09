# Recursion rows: fib / rec_mutual / tailchain -- actual vs ideal codegen

Snapshot 2026-07-09, main at the post-perf-batch tip. Dumps under
`DREAM_JIT_DUMP_DIR`; OTP via `erl +JDdump true` on the pinned 29.0.1.

## Measured anchor (this box, quiet-enough, r>=3)

DREAM = `dreamvm run` (default scheduler config; idle workers park).
OTP = `erl +S 1:1 +sbwt none -noshell -eval '<expr>, erlang:halt(0).'`.
Both include their own boot (~0.25B ins for OTP; small for DREAM).

| workload | metric | DREAM | OTP | DREAM/OTP |
| --- | --- | ---: | ---: | ---: |
| fib:fib(37) | cycles | 0.892B | 1.037B | 0.86 |
| fib:fib(37) | instructions | 3.769B | 3.570B | 1.06 |
| fib:fib(37) | IPC | 4.2 | 3.4 | -- |
| rec_mutual:mf(40) | cycles | 3.539B | 3.010B | 1.18 |
| rec_mutual:mf(40) | instructions | 16.368B | 12.743B | 1.28 |
| jit_tailchain:run(100M) | cycles | 0.515B | (not re-run) | -- |

Per-activation budgets (fib(37) ~= 78.2M calls; mf(40) ~= 331M activations):

| workload | DREAM ins/activation | OTP ins/activation (boot-adjusted) |
| --- | ---: | ---: |
| fib | ~48 | ~42 |
| mutual | ~49 | ~38 |

fib is ALREADY past OTP on cycles; the whole remaining recursion-row gap is
mutual's +28% instructions, partially masked by DREAM's higher IPC. Branch
misses are equal and low on both sides (~0.3%); this is an instruction-count
problem, not a stall problem.

## The two designs

OTP BeamAsm (from `fib.asm` / `rec_mutual.asm`, `+JDdump true`):

- The BEAM stack IS the native stack: `E = rsp` points into process-owned
  stack memory (`beam_asm.hpp` line ~110). Calls are 1-instruction native
  `call`; returns are `dec FCALLS; jl <yield-fragment>; ret` -- the return
  address doubles as the continuation, predicted by the hardware RAS.
- One fused limit check per body covers heap AND stack:
  `lea rdx,[HTOP+40]; cmp rdx,rsp; jbe ok` (stack grows toward heap).
- Y frame allocated once per activation (`sub rsp,8`), reused across both
  child calls, deallocated once.
- Yield is O(1): the stack persists in process memory, so context switch
  saves the resume pointer into `p->i`, copies live x-regs out, done
  (`process_main.cpp` context_switch_simplified).
- Type-driven simplification annotates the dump: "skipped overflow test
  because the result is always small", "simplified test for small operands".

Per non-base fib node OTP executes ~59 instructions (both child calls,
select_val, guard, two i_minus, allocate, moves, i_plus, dealloc, return).

DREAM (fused typed-continuation body, `jit_fib_fib_1_f0.bin`):

- Defunctionalized CPS: the body is a loop; a non-tail call pushes a
  (cont_id, raw_payload) pair -- two 8-byte stores -- onto a process-owned
  continuation stack and jumps to the head; a return pops two words and
  serially compares cont_id (cmp/je chain) to dispatch the resume block.
- Payloads are raw untagged fixnums (tag stripped once at entry, re-boxed
  once at exit or in the cold spill path). All arithmetic runs untagged.
  This is BETTER than OTP, which keeps tagged values and pays tag-fiddling
  in every i_minus/i_plus (see the fat list below).
- Yield does not unwind: it saves compact state (target label, pending id,
  x0/y0, cont len) into the frame and returns JITFRAME_YIELD; the scheduler
  parks a NativeRecursionYieldState including a HEAP COPY of the live
  continuation stack (Vec clone per yield; the pool is a known cost).
- Deopt/unwind walks the continuation stack in a COLD second dispatch loop
  (offsets 0x292..0x52a in the fib dump) re-boxing payloads via host calls.
  The hot path never touches it. This cold-outlining already landed
  (2026-07-08) and is the right shape.

Hot-path instruction budget from the fib dump (descend + two resumes = one
node): descend iteration ~19, cont-1 resume ~15, cont-2 resume (the add)
~14: ~48 per node, matching the measured ~48.

## Where DREAM's +12 ins/node vs OTP goes (mutual)

Named, counted against the dump:

1. Double push/pop per node -- SMALLER THAN ESTIMATED (L1 lane,
   2026-07-09): Cranelift already folds the pop+push into in-place slot
   reuse (cont_len stays stable across cont-1 -> cont-2); the removable
   residue was only the RE-DESCEND capacity check. LANDED as L1a/b: a
   re-descend writes over the slot the pop just read, provably
   in-bounds, check dropped (fib 2 -> 1 checks, mutual 4 -> 2).
   Measured: mutual instructions -2.67%, cycles -3.90%; fib ins -2.07%,
   cycles flat.
2. Capacity check on the GROWTH push -- REJECTED (L1 lane): provably
   dead on the production driver path (fcalls clamped <= burst yields
   before depth can reach capacity), but removing it safely needs a
   two-body split or an entry gate that trusts every caller's clamp --
   an overflow footgun for a never-reached check. Narrow future lever
   only if measurement ever justifies codegen duplication.
3. Split reduction charges -- WRONG, NO FAT (L1 lane): the resume
   charges are already FUSED into the register-move leas that thread
   the budget between the CPS forward edge (esi) and return edge (r12);
   consolidating removes zero instructions and would perturb the
   CFG-exact charge contract. Residual: the descend charge lowers as
   `mov eax,-7; lea esi,[rsi+rax-2]` (2 ins) where `sub esi,9` (1 ins,
   flags reused by the jle) would do -- a Cranelift charge/flag
   separation artifact, ~1 ins/node, not addressable at the emit layer
   (item 5 territory).
4. Serial cont-id dispatch (~1-3 ins/node hot, grows with SCC size).
   fib has 2 ids (1 cmp + fallthrough/je); mf/mg 4 ids (up to 3 cmps).
   The 2026-07-08 hot-offset run put pop+dispatch at 39% of mutual body
   samples. Packing id into the payload word is REJECTED (measured +6.5%
   ins). Dense br_table needs block-param marshalling (a wash at 4 sites).
   IDEAL at the design level: the continuation payload IS the resume
   address (call/ret analog) -- but Cranelift has no indirect-jump-to-
   -block, so within the current one-function-per-SCC shape the compare
   chain is near-floor. Frequency-order the chain (self-edge first) and
   stop; revisit only if a multi-function shape (below) lands.
5. Regalloc shuffles (~3-4 ins/node): mov r9,rdx / mov r8,r9 / mov r9,r8
   pairs around the loop latch (dump offsets 0x51..0x63, 0x1bc..0x1e5).
   Cranelift 0.131 artifacts; a custom latch block layout or explicit
   same-reg constraints can shave some. Low certainty, measure first.
6. Entry-dispatch on SCC member label (mutual only, ~2 ins/activation):
   cmp rax,0x11 / cmp rax,0x15 at entry. Fine at 2 members; the entry is
   hit once per native ENTRY, not per internal edge -- already cheap.

Sum of 1-5 at realistic yields: ~10-14 ins/node -- the whole measured gap.
Items 1+2+3 are the keepers: mechanical, provable, no design change.

Two later additions from the 2026-07-09 architecture survey (both broader
than the fused bodies):

7. Manual xor-sign overflow checks (~4 ops per lattice-active Add/Sub,
   `emit_fixnum_arith`): Cranelift 0.131 has sadd_overflow/ssub_overflow
   with x64 lowering; hardware flags do it in ~1 extra op. Hits fib's
   cont-2 add, tailchain's per-iteration Acc+1, mutual's adds.
8. Per-op in-memory reduction RMW in GENERIC bodies: `charge_reductions`
   emits load/iadd/store against FCALLS_OFFSET per charge site; the
   `HotBudget` SSA accumulator (flush at region exits) exists but only
   covers typed hot loops. Generalizing it removes memory traffic from
   every non-hot-typed compiled body (callext rows are the clean signal).

## What DREAM already does BETTER than OTP (do not regress)

- Untagged loop-carried fixnums: OTP pays `test sil,1` + tag adjust in
  every arith op; DREAM sar's once at entry. This is why fib IPC is 4.2
  vs 3.4 and fib already wins cycles.
- No per-call breakpoint trampoline: OTP executes a `short jmp` per entry
  for the breakpoint pad; DREAM handles breakpoints at admission.
- Cold unwind fully outlined; OTP's equivalent (context switch) is also
  out of line, parity.

## The native-stack question (the big structural fork)

OTP's model (native call/ret on a process-owned stack, O(1) yield) would
delete items 1-4 wholesale and replace them with `call`/`ret` + RAS. The
cost: rsp must point into process-owned memory while JIT code runs
(enter/leave swap, like OTP's runtime-stack dance), GC must walk that
region precisely, deopt must reconstruct interpreter frames, and every
shim call needs a stack switch. Cost correction (2026-07-09 survey): OTP
uses NO stack maps -- the rootset is just the Erlang stack + live X regs,
CPs are recognized BY TAG (return addresses forced 4-byte-aligned,
`is_CP`), and the discipline is that at every GC-safe point all live
terms sit in X or on the stack, never in callee-saved registers. DREAM
could adopt the same Y-slot + tagged-CP discipline, so the GC half is
cheaper than first estimated; the genuinely hard parts are deopt frame
reconstruction and the shim stack switches. That is still a large
program. GIVEN the measured state -- fib at 0.86x cycles WITHOUT it, and
mutual's gap fully explained by items 1-5 above -- the native-stack fork
is NOT justified by the recursion rows alone. It would be justified only
if (a) items 1-3 land and mutual still fails the bar, or (b) the process
rows' fix (process-ops in native code) independently wants real frames.
Decision: defer; re-evaluate after items 1-3 + the process-row program.

## Tailchain

Self-tail loops already compile to a straight native loop (no continuation
traffic) and sit at 0.41-1.12x. The only recurring cost is the scheduler
slot boundary (run_one 18.8% of the 300M-iteration profile) -- that is the
process-rows seam, not a codegen problem. No codegen action.

## Action list feeding the implementation lanes

- L1a: in-place cont frame update across sibling calls (item 1).
- L1b: capacity-check hoist to region entry via the burst bound (item 2).
- L1c: aggregated per-node reduction charge (item 3), weights per
  `reduction-model.md`.
- L1d (measure-only): frequency-ordered dispatch chain; keep only on a
  clear counter+wall win (respect the select-fold lesson).
- Keep/reject each on: fresh dump diff (the removed instructions are GONE
  hot), focused counters, interleaved wall, `compile_and_run` +
  `equivalence` + `reduction_accounting` + `recursion_fairness` suites.
