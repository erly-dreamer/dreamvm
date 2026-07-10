# binary_parse: de-boxed match-context walk + bitwise int-fast path, 2026-07-10

Lane P. Target: the worst subsystem row -- `binary_parse` at 28.8x vs OTP 29.0.1
(`docs/perf/runs/subsystem-baselines-2026-07-10.md`, FAIL row #1). The workload
(`subsys_binparse:run/2`) walks a 1 MiB binary field-by-field via
`<<F:32, Rest/binary>>` (262144 extractions per pass, 12 passes) and masks each
field with `band 16#FFFFFFFF`.

## Result

| stage | ins ratio | ins/field | cyc ratio | net DREAM ins |
|-------|-----------|-----------|-----------|---------------|
| baseline (main `ec63a693`) | 28.80x | 2862 | 24.18x | 9.002B |
| + A: in-place bs_match context | 26.67x | 2654 | 21.54x | 8.348B |
| + B: band/bor/bxor int-fast path | 23.73x | 2356 | 17.92x | 7.412B |
| + C: stack-inline extract writes | 22.29x | 2213 | 17.83x | 6.962B |

Boot-subtracted `instructions:u`, `+S1`, REPEAT=6, vs OTP `+S1 +sbwt none`.
`instructions:u` is the determination (load-robust, ~0.02%); the committed-state
recheck reproduced 29.03x baseline vs 22.27x final on the same run (cycles drift
under concurrent box load, so read instructions). Net: **28.8x -> 22.3x, a 1.29x
row speedup; 2862 -> 2213 ins/field (-22.7%).**

The DREAM answer `{1048576,33816576,4096,4097,1044480}` is byte-identical to OTP
at every stage (the rig row is also a differential).

OTP does this walk in a tight C loop at ~99 ins/field. We are still ~22x off:
**the de-boxing lever the baseline doc flagged is real but modest (~7%)** -- most
of the per-field cost is interpreter per-opcode dispatch, not boxing. See "What
remains".

## Commits (branch `agent-slot-3`, not pushed)

1. `perf(interp,term): advance bs_match context in place; inline extract writes`
   -- increments A + C. Files: `crates/dreamvm-term/src/term.rs`,
   `crates/dreamvm-interp/src/lib.rs`, `crates/dreamvm-interp/src/dispatch/binary.rs`.
2. `perf(bif-erlang): int-fast path for band/bor/bxor` -- increment B. File:
   `crates/dreamvm-bif-erlang/src/int_fast.rs`.

## What each increment did, and why the profile mis-weighted the levers

The OTP compiler threads the match context LINEARLY through the recursive walk
(`beam +to_asm`): `x0` is annotated `accepts_match_context`, `bs_start_match3
x0 -> x0` resumes it, `bs_match x0` advances it, and the tail call `walk(x0, x1)`
carries the context ITSELF -- there is no `Rest` sub-binary. So the per-field
churn was entirely in re-boxing the context, not in sub-binary allocation.

### A. In-place bs_match context advance (-208 ins/field, ~7%)

`bs_match` used to clone the register's context, advance the clone, re-box the
advanced copy (a fresh `Rc::new`/malloc), and drop the previous box -- one
malloc + one free + one inner-context `Arc` bump per field. Now it advances the
context IN PLACE when the register uniquely owns it.

**Single-ownership proof.** New `Term::match_context_mut_unique(&mut self) ->
Option<&mut BinaryMatchContext>` returns the mutable borrow iff the term is a
boxed match context whose OUTER box has strong count == 1
(`tagged::boxed_strong_count`). Under the ADR-0009 `unsafe-arena` flip a boxed
`Term` is a refcounted `Rc`/`Arc<Boxed>`; a shared box (a compiler-emitted
register copy bumped it) would alias the mutation into the sibling, so it returns
`None` and `bs_match` falls back to the clone path -- always correct. In flip-OFF
(`Box`-RAII) `boxed_strong_count` is always 1 and sharing is impossible, so the
fast path is unconditionally safe there too. The linear-threaded walk hits count
== 1 every field, so the fast path always fires.

**Fail-safety.** Every `bs_match` command mutates ONLY `bit_pos`
(`base: Arc<[u8]>` and `bit_len` are invariant across a match -- verified by
reading all of `match_context.rs`'s command methods). So saving `bit_pos` before
the command list and restoring it on a mismatch reproduces BEAM's
commit-nothing-on-failure contract byte-for-byte. Extract writes are buffered and
applied only on success, discarded on failure -- identical ordering to the clone
path (context committed, then extracted values).

### B. band/bor/bxor int-fast path (-298 ins/field, ~10%)

`IntFastOp` (the inline `Int op Int` path that skips `BifTable::dispatch`)
covered `+`/`-`/`*`/`div`/`rem`/comparisons but NOT the bitwise ops, so the
walk's `band 16#FFFFFFFF` fell through to the full generic dispatch (operand
slice build + indirect `fn(&[Term])` + the `#[bif]` shim's second clone) -- this
is the profile's `BifTable::dispatch` 14.4%. Added `Band`/`Bor`/`Bxor`: bitwise
ops on two `i64`s never overflow the `i64` and `Term::from` demotes/promotes to
bignum exactly as `bif_band`/`bif_bor`/`bif_bxor`, so the fast path is
byte-identical to the BIF body (the differential `fast_path_matches_bif_bodies`
test now covers all three). The shifts `bsl`/`bsr` are deliberately left generic:
a left shift grows without bound (OTP `system_limit`) and a negative count flips
direction, so they are NOT trivially fixnum-safe. **This was the single biggest
lever -- the baseline profile filed it under "match-context" cost but it is
arithmetic dispatch.**

### C. Stack-inline extract writes (-143 ins/field, ~5%)

`bs_match` buffered the deferred register writes in a `Vec<(Register, Term)>`,
which malloc'd on the first push every field. Switched to
`SmallVec<[(Register, Term); 4]>` (`MatchWrites`) -- writes stay on the stack for
the common <=4-field match; a >4-field match spills once (correct, rare). Kills
the last per-field malloc on the walk.

## fp profile (after; `perf record -F 2999 -g`, self%, `--percent-limit 1.0`)

```
21.60%  Dispatcher::run_slot                        <- interpreter dispatch loop
 7.49%  dispatch::binary::run_command
 6.44%  tagged::view
 5.81%  Dispatcher::op_gc_bif2
 5.33%  drop_in_place<DispatchStep>
 3.70%  BinaryMatchContext::get_integer
 2.94%  malloc
 2.39%  <Term as Drop>::drop
 2.36%  dispatch::binary::start_match
 2.18%  dispatch::binary::bs_match
```

Before (from the baseline doc's `--call-graph fp`): `bs_match` advance 30.1%
total, `op_gc_bif2` 20.8%, `BifTable::dispatch` 14.4%, boxed drop/alloc churn
~24%. After: `BifTable::dispatch` is GONE from the top (band no longer dispatches),
`bs_match`/`start_match` shrank, and `malloc` fell to 2.94% (the residual
`get_tail` sub-binary allocs + non-walk paths). The row is now dominated by
`run_slot` (the interpreter's per-opcode dispatch trampoline) at 21.6%.

## What remains (honest)

The 22x that is left is NOT boxing -- it is interpreter dispatch. Per field the
walk runs ~5 opcodes (`bs_start_match3` resume, `bs_match`, `gc_bif '+'`,
`gc_bif 'band'`, `call_only`) at ~2213 ins / ~5 = ~440 ins/opcode. `walk/2` is
NOT JIT-compiled in this run (no JIT symbols in the profile), so every field pays
full interpreter dispatch. Getting to single digits needs the JIT to compile the
bit-syntax loop (inline the fixnum arithmetic and the `bs_match` integer
extract) -- that is the JIT lane, not this one. A 3-5x cut from de-boxing alone
was not achievable because de-boxing was only ~7% of the row.

## Leads observed (out of this lane's scope; for the interpreter/dispatch lane)

- **`drop_in_place<DispatchStep>` 5.33% self.** `DispatchStep` (the per-opcode
  handler return) carries `Term`/`Vec<Term>` variants, so its drop glue is
  non-trivial and runs on EVERY opcode even for the common `Continue`. This is a
  cross-cutting interpreter cost (all rows), not binparse-specific -- worth a
  look at making `Continue` a zero-drop discriminant or splitting the payload
  variants behind a box.
- **`tagged::view` 6.44%.** `op_gc_bif2`'s `peek_int_operand` and `start_match`'s
  type probes re-`view()` per opcode; a cached classification could shave it.
- **`bs_start_match3` resume clones x0 then stores it back** even when src==dst
  (the walk's `x0 -> x0`). A src==dst resume no-op would save 2 Rc RMW/field
  (~0.3%); not worth a commit alone, but free if the dispatch lane touches
  start_match.

## Correctness validation

- `dreamvm-term` + `dreamvm-interp` + `dreamvm-bif-erlang`: 3396 tests, BOTH flip
  modes (default flip-OFF and `--features unsafe-arena` flip-ON). Green.
- `dreamvm-gc`: 50 (flip-OFF) + 60 (flip-ON). Green.
- `dreamvm` integration crate (flip-ON default, real `.beam` fixtures incl.
  binary-heavy TFTP / HTTPS / TLS / ETF / systools): 538 tests. Green.
- `cargo nextest run --workspace --no-run`: clean (no test-target break).
- Controls: fib(30) and sieve(30000) net-ins are BYTE-IDENTICAL baseline vs
  final (0.1244B / 7.6939B) -- zero regression, since neither touches the changed
  paths (bit-syntax opcodes / band-bor-bxor).

### Edge shapes -- covered by existing differential fixtures (no new fixtures needed)

The reachable bit-syntax edge shapes the change could disturb are already pinned
by committed `.beam` oracles, all green in both flip modes:

- **failed-match backtrack / partial-match-then-fail**: `bs_match_fail_restore`
  (`partial_then_fail`, `two_clause_size`) -- the exact fail-safety the saved-pos
  rollback must preserve.
- **unaligned fields + non-8-bit-multiple sizes** (3-bit lead straddle,
  24/48/56/63-bit): `bs_u64_fastpath`.
- **shared sub-binaries / sub-byte tails re-matched**: `bs_match_fail_restore`
  (`nested`, `hpack_shape`).
- **extraction matrix** (signed/endian/width): `match_context_property`.
- **"context escaping to a closure"** is impossible by construction: a match
  context is an internal interpreter value that never becomes a user-visible term
  (it cannot enter a mailbox, ETF, or a closure env), so no real `.beam` can share
  one that way. The shared-box fallback path exists purely as a flip-ON aliasing
  safety net; it is defensively correct and cheap, though hard to reach from real
  bytecode.

## Integration risks

- Low. The changes are localized: one additive `pub` method on `Term`
  (`match_context_mut_unique`), one private interp helper (`register_slot_mut`),
  the `bs_match` fast-path branch, and three enum arms in `IntFastOp`. No layer
  edges crossed (`check-layers: ok`), no `unsafe` added (the `&mut` projection
  reuses the existing `view_mut` machinery gated on the proven strong count).
- The in-place path is correct in both flip modes; the flip-ON exclusivity check
  is the load-bearing safety gate and is exercised by the full test surface in
  `--features unsafe-arena`.
