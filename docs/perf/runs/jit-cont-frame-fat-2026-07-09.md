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

## L1e: hardware overflow flag for lattice-active fixnum Add/Sub -- KEEP

The lattice-active i64 overflow check in `emit_fixnum_arith` emitted a 4-op
xor-sign chain (`bxor, bxor, band, icmp`) + branch per `Add`/`Sub`. Cranelift
0.131's `sadd_overflow`/`ssub_overflow` return `(result, of)` and lower to
`add`/`sub` + `seto` on x64, so the check collapses to `add; seto al; test al;
jne deopt`. Identical semantics (both detect signed i64 over/underflow -> deopt
so the interpreter builds the bignum); `Mul` keeps its `smulhi` pattern. Dump:
`fib`'s cont-2 add went `lea;xor;xor;and;test;jl` (6) -> `add;seto;test;jne`
(4); the xor-sign chain is gone.

Counters (`-r 5`, vs the L1a/b commit, low load, both counters improve, branches
flat):

| workload | instructions | cycles | branches |
| --- | ---: | ---: | ---: |
| `jit_tailchain:run/1 100000000` | -17.7% | -9.3% | flat |
| `fib:fib/1 37` | -4.24% | -3.69% | flat |
| `rec_mutual:mf/1 40` | -4.53% | -6.1% | flat |

`tailchain` is dominated by one checked `Acc+1` per iteration, hence the -17.7%.
Overflow->bignum deopt preserved (`unboxed_lattice_overflow_deopts_to_bignum` +
`tier2_fixnum_add_result_promotes_to_bignum` + full suite green). **KEEP** --
the broadest win of the batch, both counters improve on every row.

## L1f: generalize HotBudget SSA charging to generic bodies -- REJECT

The generic reduction charge (`charge_reductions`) lowers to a single fused
`add DWORD PTR [frame+FCALLS], imm` (a memory RMW, NOT the load/iadd/store the
premise assumed). Threading `fcalls` as a register-resident SSA value through
generic CFGs would replace those memory RMWs -- BUT the hot generic bodies are
the call-per-iteration class (`callext_bif_loop`: a self-tail loop with a
`call_ext erlang:++/2` that disqualifies it from the fixnum SSA-budget paths).
And the shims READ AND WRITE `frame.fcalls`: `charge_raw_reductions`
(shims.rs) applies the called BIF's reported cost via
`frame.fcalls.saturating_sub(cost)`, and the spill/yield shims require it
current (shims.rs:644). So a register-resident budget MUST flush before and
reload after EVERY call -- and callext calls twice per iteration. For the
target workloads the SSA budget therefore buys nothing over the in-memory
charge, which is the correct design across a shim that mutates the budget in
memory. The only class the SSA version helps -- CALL-FREE generic loops --
barely exists, because pure loops already compile through the typed-hot
(`typed_budget`) or raw-tail (`raw_tail_budget`) SSA paths.

The one residual: two adjacent `add [mem],-1` charges (dump 0xb3/0xba) that
Cranelift did not coalesce (it is conservative about same-address memory RMW).
Empirical ceiling on `callext_bif_loop:run/2 5000000`: the body has SIX charge
RMWs, of which exactly ONE pair (0xb3/0xba) is coalesceable -- the rest are
separated by branches or `call_ext`s and cannot batch. At ~120 instructions per
iteration (598.2M ins / 5M iters, the shim-side BIF resolution + `erlang:++/2`
dominating), the whole realizable win is ~1 instruction/iteration, well under
1%. A pending-accumulate peephole to capture it carries the same
flush-before-every-observer discipline the SSA version does, against the
safety-relevant reduction contract, and the `call_ext`-in-loop shape is not in
`reduction_accounting` -- so it wants full-workspace validation, not a tail-end
lane add. **REJECT** for this lane; recommended as a focused follow-on only if
that <1% ever justifies the coverage work. This also confirms L1c's reject
generalizes: the in-memory charge is not fat where the budget is mutated by
callees.

## Net

Two kept changes, three rejects, one deferred.

- **KEEP** L1a+L1b re-descend hoist: mutual (the weak row) -2.67% ins / -3.90%
  cycles / -4.5% wall; fib -2.07% ins at flat cycles; tailchain untouched.
- **KEEP** L1e hardware overflow flag: tailchain -17.7% ins / -9.3% cycles,
  fib -4.24%/-3.69%, mutual -4.53%/-6.1%; both counters improve everywhere.
- **REJECT** L1b growth check (dead-in-production), L1c charge consolidation
  (fused into register-move leas), L1d dispatch reorder (select-fold risk),
  L1f generic SSA budget (shims mutate fcalls in memory -> no win on the
  call-heavy target loops).
