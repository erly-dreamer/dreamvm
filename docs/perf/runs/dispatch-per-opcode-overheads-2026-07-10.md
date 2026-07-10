# Interpreter per-opcode dispatch overheads: DispatchStep drop glue, view over-classification, bs_start_match3 resume no-op, 2026-07-10

Lane DISP. Target: the cross-cutting per-opcode interpreter overheads Lane P
surfaced (task #39) in the LEADS section of
`docs/perf/runs/binparse-unboxed-context-2026-07-10.md` -- fresh
frame-pointer attribution that post-dates ADR 0018's dispatch-lever audit.
These tax EVERY interpreted row (binparse, the compat-tree, erl_scan/erl_parse,
mix compile), so the gauge is the binparse row (22.3x, dispatch-dominated,
after Lane P's de-boxing) with the JIT-native rows fib/mutual as controls that
must stay flat and sieve as a mixed control.

Branch `agent-slot-4`, base main `02628de3` (Lane P's binparse work --
int-fast path + in-place bs_match + stack-inline writes -- is already on main,
so this is the post-Lane-P interpreter, and the LEADS' attributions reproduce).

## Result (boot-subtracted `instructions:u`, `+S1`, REPEAT=5)

| stage | binparse net ins | binparse ratio | fib (JIT ctl) | mutual (JIT ctl) | sieve (mixed) |
|-------|------------------|----------------|---------------|------------------|---------------|
| base `02628de3`        | 7.7150B | 24.66x | 3.4417B | 15.1171B | 3.9957B |
| + #2 DispatchStep drop-free | 7.2727B | 23.30x | 3.4432B | 15.1235B | 3.9625B |
| + #3 small_int probe   | 7.0395B | 22.53x | 3.4430B | 15.1227B | 3.9435B |
| + #4 bs_start_match3 no-op | 6.8632B | 22.00x | 3.4430B | 15.1227B | 3.9435B |

Net: **binparse 7.715B -> 6.863B net instructions (-11.0%), 24.66x -> 22.00x
vs OTP 29.0.1.** The JIT-native controls fib/mutual are flat within noise
(+0.04%) at every stage -- these changes touch only the interpreter dispatch
path, so the type-specializing JIT rows are provably untouched. sieve (mixed)
-1.3%. Every stage's binparse answer is byte-identical to OTP
(`{1048576,33816576,4096,4097,1044480}`); fib(37)=24157817 and sieve(16000)
length match OTP.

`instructions:u` is the determination (load-robust, ~0.02% under the box's
sibling-lane load); cycles tracked alongside and moved the same direction.

**Cross-cutting confirmation (pingpong escript, a message-passing row -- not
bit-syntax).** base vs after binaries, `+S1`, boot(N=0)-subtracted,
instructions:u, REPEAT=5: pingpong(300000) **7.3325B -> 7.1753B net (-2.14%)**.
This is #2's territory: pingpong's send / receive / self / tuple-build / tail
call all return through canonical dispatch, so the drop-free `DispatchStep`
helps them; the `N-1` decrement also hits #3's fast path. #4 does not apply
(no bit-syntax). The win is smaller than binparse's because a larger share of
pingpong's cost is scheduler/mailbox work, not per-opcode dispatch -- but the
sign and mechanism confirm the change is cross-cutting, not binparse-local.

## Fresh-profile verification (the LEADS' attributions survived wave-4a)

`perf record -F 2999 --call-graph fp` on a `-Cforce-frame-pointers=yes`
release build of the binparse row, self%:

| symbol | before (self%) | after (self%) |
|--------|----------------|---------------|
| `run_slot`                       | 21.6 (Lane P) / here folds drop glue | 18.7 |
| `drop_in_place<DispatchStep>`    | 5.33 (Lane P) / 2.34 (here, base) | **0 -- symbol eliminated** |
| `tagged::view`                   | 6.44 (Lane P) / 7.50 (here, base) | ~1.6 (only the start_match probe path left) |
| `op_gc_bif2`                     | 5.81 | 4.83 |

The `drop_in_place<dreamvm_interp::DispatchStep>` symbol is GONE from the
binary (`nm` confirms) and from the profile (0 samples). The `op_gc_bif2 ->
view` edge (2.65% of view's total) is gone -- the int-fast path no longer
classifies through `view`. The residual `view` is the `start_match` type
probe, which is not this lane's target.

## Increments (each interleaved-measured; all KEEP)

### #2 -- DispatchStep drop-free (KEEP: binparse -5.7%)

`DispatchStep` (the per-opcode dispatch return) carried `Term` (Halt/HaltCaller)
and `Vec<Term>` (Hibernate) / an `Arc`-backed atom (ModuleNotLoaded), so the
enum had non-trivial drop glue. `dispatch_instr` inlines into `run_slot`, so a
`DispatchStep` local going out of scope on the common `Continue` path compiled
to a `drop_in_place<DispatchStep>` call at every canonical-handler return -- a
cross-cutting per-opcode tax (2.34% self on the base FP profile; a hot
out-of-line symbol called from `run_slot`).

Made the enum payload-free (Copy, no drop glue): Halt/HaltCaller drop their
Term (the halt result already lives in `x_regs[0]`; `finalize_step` reads it
back -- and the HaltCaller term was unused by `finalize_step` entirely, three
needless clones removed); Hibernate and ModuleNotLoaded return
`Err(InterpError::_)` directly instead of riding a `DispatchStep` to
`finalize_step` (`do_hibernate3` already sets cur_module + dispatch_module +
ip, and the autoload site already saves dispatch_module, so the generic
scheduler-error arm is equivalent to the old finalize arms; ModuleNotLoaded
already had direct-`Err` siblings). A `const needs_drop` assert + the `Copy`
derive pin the invariant.

### #3 -- dedicated small-int tag probe (KEEP: binparse -3.2%)

`peek_int_operand` (the gc_bif int-fast path's per-operand probe) went through
`Term::view` -> the non-`#[inline]` cross-crate `tagged::view`; with LTO off
that is an out-of-line call that builds a full `ReprView`, even though the
caller only wants the `Int` arm. It was the hottest `view` caller (op_gc_bif2
-> view 2.65% self). Added `tagged::small_int` -- an `#[inline]` probe that
returns the fixnum iff the word carries `TAG_SMALL` -- routed `Term::as_int`
through it (a win for every `as_int` caller) and switched `peek_int_operand`
from `match term.view()` to `as_int()`. Byte-identical by construction (same
`TAG_SMALL` word).

### #4 -- bs_start_match3 src==dst resume no-op (KEEP: binparse -2.5%)

The compiler threads a match context linearly through the SAME register
(`bs_start_match3 x -> x`), so every field resumed a context already held:
`eval_operand` cloned the register's Term (Arc bump on the boxed context) and
`store_register` wrote the clone back into the same slot -- two refcount RMW +
a needless `as_match_context` re-check that leave the register unchanged.
Detect `src == dst` and, via a no-clone peek, confirm a live context, then
advance the IP. The lead estimated ~0.3% (2 RMW/field); the measured win is
larger because the resume also skips the whole `eval_operand` Arc clone +
`store_register` drop. A fresh (non-resume) start on the same register falls
through to the seeding paths unchanged; the OOB error is raised identically.

## Relationship to ADR 0018 (amendment to the factual premise, not the decision)

ADR 0018 deferred JIT Tier 2. Its Ground 1 held that the *ungated-per-opcode
bookkeeping* sub-arc (the A-series gating wins) was exhausted, while explicitly
naming three further un-pulled interpreter/IR-side dispatch levers (threaded
dispatch, superinstructions/operand pre-resolution, IR instruction-count).

These three increments are new evidence the ADR's audit base (the A4/A5
profiles) lacked: a frame-pointer self-attribution profile of the
binparse/interpreted rows -- which post-dates the ADR -- surfaces
`drop_in_place<DispatchStep>` (2.34-5.33% self) and `view` over-classification
(6.44% self) as per-opcode bookkeeping costs the A-series did not catch. So the
"bookkeeping sub-arc is exhausted" premise was not quite complete: two more
bookkeeping-class levers existed and were pulled here for a measured ~11% on
binparse (and #3 is adjacent to the ADR's own "operand pre-resolution" lever).

This does NOT contradict ADR 0018's DECISION. Ground 2's math is untouched:
binparse remains 22.0x after these wins -- far past the 1.5x bar -- and the
residual is still per-opcode interpreter dispatch that a template JIT would
recover only ~2-4x of. The type-specializing JIT / bit-syntax JIT (task #38)
remains the lever for the rest. This is an amendment note; the steward decides
on any ADR text change.

## Correctness validation

- `dreamvm-interp` (603) + `dreamvm-term` (417) suites -- differential oracles
  (`interp_oracle`, `string_differential_oracle`), bit-syntax fixtures
  (`bs_u64_fastpath`, `bs_match_fail_restore`), hibernate/autoload
  (`apply_intercept_dispatch`) -- green.
- `dreamvm` integration crate, 538 real-`.beam` fixtures (tftp / tls / https /
  etf / systools -- binary-heavy, exercise start_match + Halt + hibernate +
  autoload) -- green (one TLS-acceptor liveness test load-flaked under full
  parallel networking load, passed 3/3 isolated + on a clean re-run; unrelated
  to the interpreter dispatch path).
- `cargo nextest run --workspace --no-run` -- all test targets compile clean.
- flip-ON (`--features unsafe-arena`) interp build + `dreamvm-jit-cranelift`
  build -- clean.
- `just gate` (fmt-check + clippy on changed crates + check-layers) -- clean.
- Reduction accounting unchanged: no per-IR cost charge was touched (the
  changes are control-flow plumbing + a classifier fast path + a redundant-copy
  elision; `P::CostModel::cost` and `charge_reductions` are untouched).

## What is NOT done / integration risks / leads

- **Not done:** the `view` residual under `start_match` (~1.6%) and the
  `dispatch_cold` binary-command path (bs_match/run_command, ~14% total) are
  the next interpreted-row costs but are bit-syntax-specific, not general
  dispatch -- they belong to the bit-syntax JIT lane (task #38), not here.
- **Integration risk: low.** All changes are interp-internal (`DispatchStep`
  is not referenced outside `dreamvm-interp` except the JIT's Continue/Wait/
  WaitTimeout construction, which are unchanged) plus one additive
  `tagged::small_int` and a re-pointed `Term::as_int` body. No layer edges, no
  `unsafe`, no reduction-cost change. Cross-cutting by design: the drop-free
  return type helps every canonical-handler opcode on every interpreted row,
  and `as_int`/small_int helps every fixnum classification.
- **Lead:** `run_command`/`bs_match` in `dispatch_cold` is now the top binary
  cost (~14% total). The `dispatch_cold` match over the full 592-variant
  `Instruction` enum for the bs_* opcodes (which are NOT in the hot
  `dispatch_instr` inline set) pays a wide-match dispatch per binary opcode --
  promoting the hot bs_* opcodes into the `dispatch_instr` fast set (as the
  arithmetic/guard opcodes already are) could shave the `dispatch_cold` entry
  cost on binary-heavy rows. Sizing/ownership: the bit-syntax JIT lane or a
  follow-on dispatch increment.
