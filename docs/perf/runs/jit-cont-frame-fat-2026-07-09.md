# JIT continuation-frame codegen fat, 2026-07-09

## Question

The fused typed-continuation recursion bodies (`fib`, `rec_mutual`) carry named
codegen fat around the continuation-stack push/pop/dispatch (recursion-rows.md
items 1-5). Can we remove it -- in-place sibling-call frame update (L1a),
per-push capacity-check hoist (L1b), aggregated reduction charge (L1c),
frequency-ordered dispatch (L1d) -- each kept or rejected on measurement?

Measured against a stashed baseline binary built from the branch base
(`baseline-dreamvm`). Box was busy (load 7-10, concurrent lane builds), so
`instructions:u` (deterministic) is the primary signal and `cycles:u` (`-r 5`,
variance noted per row) the secondary; interleaved wall is corroborating and
flagged where contaminated.

## What the emitted body already does (L1a finding)

The 2026-07-08 typed-continuation body ALREADY reuses the continuation slot in
place across sibling calls. In the baseline `fib` dump the pop-dispatch peeks
the top continuation at `[base + (cont_len-2)*8]` WITHOUT persisting a
decrement (cont_len lives in `rbx` across the whole body, stored to the frame
only at yield/return), and the cont-1 resume writes cont-2's id+payload back
over that SAME slot, keeping cont_len stable (Cranelift folded the `+2`/`-2`
into a no-op `lea`). So there is no pop-then-push slot churn to remove: the
"4 stores + 4 loads" per node are the irreducible save/restore of the two
distinct (id, payload) pairs (cont-1's `N` -> cont-2's `fib(N-1)`), and both
id and payload change, so no store is redundant.

What remained was the per-push **capacity check** on that in-place re-descend
(item 2, the "no capacity re-check" half of item 1) -- so L1a's remaining value
IS L1b's re-descend hoist. They are the same instruction removal and are kept
together.

## Change kept: re-descend capacity-check hoist (L1a in-place + L1b re-descend)

A fused push whose length was just POPPED off the continuation stack (a resume
site block's carried length) writes to a slot the pop already READ -- proven
in-bounds by that read -- so it cannot overflow and needs no capacity check.
This is a purely LOCAL safety argument (no capacity constant change, no entry
gate, no `execute_jit` change): `new_len = cont_len_at_pop - 2 >= 0` and
`new_len + 1 = cont_len_at_pop - 1 <= cap - 1 < cap`.

`emit_typed_cont_push` gains a `skip_capacity_check` flag; the emitter tracks
`typed_cont_len_popped` (true only when `typed_cont_len` is a resume-block
param, reset on any growth/loop-head length). The GROWTH push (call-1, reached
from the entry/loop-head) keeps its check -- it advances into a fresh slot and
must still bail a too-deep native recursion.

Dump diff (capacity checks `cmp ...,0x2000`):

| body | baseline checks | kept checks | removed |
| --- | ---: | ---: | ---: |
| `fib` | 2 | 1 | re-descend (call-2) |
| `rec_mutual` (mf+mg) | 4 | 2 | both members' re-descends |

`fib` body shrank 0x649 -> 0x639. The re-descend region is now a clean in-place
`mov [base+rcx*8],id` / `mov [base+rcx*8+8],payload` with no `cmp/jbe`.

## Counters (`-r 5`, load ~7-8)

| workload | metric | baseline | kept | delta | note |
| --- | --- | ---: | ---: | ---: | --- |
| `fib:fib/1 37` | instructions:u | 3.769B | 3.691B | -2.07% | var 0.00% |
| `fib:fib/1 37` | cycles:u | 902.2M | 904.8M | +0.29% | var 0.2-0.9% (flat) |
| `rec_mutual:mf/1 40` | instructions:u | 16.368B | 15.931B | -2.67% | var 0.00% |
| `rec_mutual:mf/1 40` | cycles:u | 3.600B | 3.459B | -3.90% | var 0.37-0.39% (clean) |
| `jit_tailchain:run/1 100000000` | instructions:u | 2.2644B | 2.2644B | -0.003% | untouched (no cont traffic) |

## Wall (interleaved, 7 rounds, load ~7-8 -- corroborating, contaminated)

| workload | baseline min/median | kept min/median | delta (min) |
| --- | ---: | ---: | ---: |
| `rec_mutual:mf/1 40` | 710 / 727 ms | 678 / 700 ms | -4.5% |
| `fib:fib/1 37` | 184 / 188 ms | 183 / 185 ms | -0.5% |

## Per-item decisions

**L1a (in-place frame update): KEPT (as the re-descend hoist).** The slot reuse
already existed; the removable residue was the re-descend's capacity check,
kept together with L1b below.

**L1b re-descend capacity check: KEEP.** Clear win on `mf` (the weak row --
recursion-rows.md pins mutual's +28% instructions as the whole remaining gap):
instructions -2.67%, cycles -3.90% (clean), wall -4.5%. Neutral on the already-
winning `fib` (instructions -2.07%, cycles+wall flat -- `fib` is not
instruction-bound at IPC 4.2, so it banks the instructions without a cycle move
but never regresses). Unaffected `tailchain`. No cycle regression anywhere;
this is the opposite of the select-fold failure (that one made cycles worse).
Provably safe by the local slot-reuse argument; full jit-cranelift suite green
including `recursion_live` (deep-recursion, 20s) and `reduction_accounting`.

**L1b growth (initial-descend) capacity check: REJECT.** It is PROVABLY DEAD on
the production driver path: the driver clamps `fcalls <= burst`, each descend
charges >= 1 reduction before its check, and the spent-check (`fcalls <= 0`
-> yield) sits BEFORE the capacity check, so the budget exhausts at depth
`<= burst = capacity/2` and the capacity check is never reached in a driver
burst. It fires only for direct `execute_jit` callers with `fcalls > burst`
(the reduction test, which uses shallow recursion). Removing it safely needs
either a two-body split (fresh checkless vs resume checked -- but fresh and
resume share the one fused body) or a doubled-capacity + entry-gate scheme that
trusts every caller to clamp `fcalls` (a latent overflow footgun). Clamping
`fcalls` inside `execute_jit` breaks the reduction test's contract that a huge
budget runs the whole shallow recursion to completion (`fib` consumes millions
of reductions at depth <= 25; a frame-shaped clamp would spuriously yield). A
never-reached check does not justify weakening the overflow-safety contract.

**L1c aggregated reduction charge: REJECT (no instruction to save).** The resume
charges are already fused into the register-move `lea`s that thread the budget
between the CPS forward edge (`esi`) and return edge (`r12`): cont-1 resume's
`-4` is the displacement of `lea esi,[r12-0x4]` (the r12->esi move the descend
needs anyway); cont-2 resume's `-2` rides `add r12d`; the base->pop `-4` rides
the `lea r12d,[rsi...]` move. Consolidating the charge amount into the descend
leaves those moves in place and removes zero instructions. The descend's own
2-instr charge (`mov eax,-7; lea esi,[rsi+rax-2]`) is a flag-preserving
materialization (the following `test/jle` wants clean flags), a Cranelift
lowering artifact (item 5), not a charge-site-count issue. Redistributing
charges would also charge resume weights AHEAD of the recursion, perturbing the
#207 CFG-exact contract, for no codegen gain.

**L1d frequency-ordered dispatch: REJECT.** `fib` has 2 ids hit 50/50 (each node
pushes+pops both once), so any order averages 1.5 compares -- a provable no-op.
`mf`/`mg` have 4 ids; ordering them needs per-id pop-frequency profiling, and
recursion-rows.md already assessed the compare chain as near-floor. Reordering
a correctly-predicted compare chain is the select-fold anti-pattern; no lever
worth a measured attempt.

## Net

One kept change (re-descend capacity-check hoist = L1a in-place + L1b
re-descend): mutual recursion, the weak row, drops -2.67% instructions /
-3.90% cycles / -4.5% wall; `fib` banks -2.07% instructions at flat cycles;
`tailchain` untouched. The three rejects are principled: dead-in-production
(growth check), no-op-by-construction (charge fusion into register moves), and
select-fold risk (dispatch reorder).
