# JIT the bit-syntax match walk (bs_start_match3/4 + bs_match), 2026-07-11

Lane BW, increment 1 (#38). Target: the `binary_parse` residual the interpreter
de-boxing lane (`binparse-unboxed-context-2026-07-10.md`) left at ~22x OTP,
which that lane attributed to per-opcode interpreter dispatch -- `walk/2` (the
`<<F:32, Rest/binary>>` field walk) was never JIT-compiled because
`bs_start_match3` / `bs_match` were rejected by the JIT, so every field paid full
interpreter dispatch (~440 ins/opcode x 5 opcodes/field).

## Result

Same-box before/after (branch binary vs a rebuild of main `761ff12d`),
`subsys_binparse:run(1048576, Iters)` via `dreamvm erl +S1 -eval`, boot-subtracted
`instructions:u`, REPEAT=6, vs OTP `+S1 +sbwt none`. The answer
`{1048576,33816576,4096,4097,1044480}` is byte-identical to OTP.

The rig default was resized to `BINPARSE_ITERS=200` (the re-baseline found the
old size 12 boot-dominated the OTP side, ~71% boot share, overstating OTP cost);
the DREAM-side halving is size-invariant, and at the honest size the OTP-relative
ratio is meaningful.

| row @ Iters=200 | DREAM net ins | OTP-relative |
|-----------------|---------------|--------------|
| baseline (main `761ff12d`, walk interpreted) | 97.19B | 37.6x |
| + this lane (bs-JIT + native band/bor/bxor)  | 48.13B | 18.6x |

**DREAM binary_parse instructions HALVED: 97.19B -> 48.13B (-50.48%), a 2.02x row
speedup; 37.6x -> 18.6x OTP** (the two levers, isolated at Iters=12 on the same
box: bs-JIT alone 36.4x -> 23.4x, then native band/bor/bxor 23.4x -> 18.1x --
the band fast path is load-bearing, see below). Boot-subtracted `instructions:u`
is the determination; the DREAM numerator (48B) is boot-robust.

`walk/2` is confirmed running fully native (traced: 12 native `Ran` outcomes for
Iters=12, zero deopts, ~1.63M reductions/run), not interpreted.

## Two levers, why both were needed

### 1. Admit the bs-match walk into the JIT

`bs_start_match3` (resume the context in place, the linear-threaded hot path)
and `bs_match` (extract one field per step) are now admitted. The context box
lives in a frame register (the rootset), advanced IN PLACE via
`match_context_mut_unique` -- no per-field re-box -- through the interpreter's
own `run_bs_match_commands` core (extracted to a shared function so a native
field walk decodes byte-identically). `bs_get_tail` and the standalone
`bs_get_binary2` stay rejected (their own increment). This alone took the row
from 36x to 23x by killing the per-opcode `run_slot` dispatch trampoline.

### 2. Native band/bor/bxor (the sting in the tail)

With the walk native, `(Acc + F) band 16#FFFFFFFF`'s `band` REGRESSED: the JIT's
`shim_bif2` routed it through the generic `BifTable::dispatch`, whereas the
interpreter (post the de-boxing lane's increment B) does `band` via its fast
`IntFastOp` path. So the JIT gave back on `band` exactly what it won on dispatch,
and the row stalled at ~23x -- indistinguishable from the interpreted baseline.

Admitting `band`/`bor`/`bxor` into `emit_fixnum_arith` as native
`band`/`bor`/`bxor` (no overflow check -- a bitwise op never grows beyond i64,
and two sign-extended i61 operands yield an i61 result; a lattice-active operand
in `(i61, i64]` stays exact and promotes to a bignum on flush, byte-identical to
`IntFastOp::eval`) took it 23x -> 18x. `bsl`/`bsr` stay generic (a shift can grow
without bound -- the same line the interpreter's `IntFastOp` drew).

**Lesson for the next JIT-admission lane: going native is only a win if the
arithmetic in the loop is ALSO native. A generic BIF shim in a hot loop can fully
cancel the dispatch savings.**

## What remains (honest)

18x is still far from OTP's tight C loop (~99 ins/field). The residual is the
per-field `shim_bs_match` CALL itself: a C-ABI call into the shim, which runs the
command-list interpreter (`ensure_at_least` + `get_integer`) and applies the
extracted write. OTP inlines the 32-bit big-endian decode with native loads.
Getting to single digits needs the field decode INLINED into the native code
(specialising `bs_match` for the concrete command shape -- native `ensure` +
native big-endian load + native fixnum box), eliminating the per-field call.
That is a follow-up increment; this lane took the "native loop + per-field helper
call" first cut the task scoped, which halves the row.

## Correctness

- `tests/bitsyntax_equiv` (real `jit_bitmatch` fixture): `sum32` (aligned 32-bit)
  and `sum_bits` (unaligned 3+5-bit, multi-extract command list) admit and are
  byte-identical to the interpreter over aligned / unaligned / partial-tail
  (fail-branch mid-walk) subjects; `tail_lens` (a register-sized sub-binary ->
  standalone `bs_get_binary2`) correctly stays interpreter-only; a 4000-field
  walk under a real preemptible `Dispatcher` on a tiny slot budget yields across
  many slots (a mid-walk slot-boundary GC) and stays byte-identical (the match
  context survives in the X-bank rootset).
- `native_bitwise_ops_match_interpreter_edge_vectors`: `band`/`bor`/`bxor` over
  sign/width edge vectors (negatives, masks, near-fixnum-boundary magnitudes).
- Full `dreamvm-jit-cranelift` suite (159 tests) + `dreamvm-interp` (607 flip-ON
  / 603 flip-OFF) green. Both build configs (default `unsafe-jit` and the opt-out
  `--no-default-features`) build + clippy clean.

## Commits (branch `agent-slot-3`, not pushed)

1. `refactor(interp): extract run_bs_match_commands as the shared bs_match core`
2. `test(fixtures): jit_bitmatch -- bit-syntax admission differential fixture`
3. `perf(jit): compile the bit-syntax match walk (bs_start_match3/4 + bs_match)`
4. `perf(jit): native band/bor/bxor in the Tier-2 fixnum fast path`
