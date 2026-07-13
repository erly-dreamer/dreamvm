# JIT bit-syntax decode: bs_get_binary2 admission + native-decode analysis, 2026-07-11

Lane JR, increments 1 + 2 of the consolidated compiler.rs residuals (#61). What
shipped (bs_get_binary2 admission), and the honest scoping of the native
per-field decode (increment 1) after grounding it in the real hot shape.

## Shipped: standalone bs_get_binary2 admission (increment 2)

The `bitsyntax_equiv` `tail_lens` shape (`<<Len:8, Chunk:Len/binary,
Rest/binary>>`) compiles to a standalone `bs_get_binary2` (a register-sized
sub-binary extract) that the JIT rejected, forcing the whole length-prefixed
walk onto the interpreter. `shim_bs_get_binary2` now mirrors the interpreter's
`dispatch::binary::get_binary2` exactly: resolve the bit-count (register size *
unit, or all-remaining), advance the context in `ms`, and commit-on-success
(write the advanced context back to `ms` and the sub-binary to `dst`). The
lowering packs `dst`/`unit`/`size_all` into one shim arg; the sub-binary is built
in safe Rust inside the shim (`Term::bitstring`, no native term-building).
Returns 0 (matched -> continue), 1 (length shortfall / negative size -> fail
label), 2 (not a context / non-integer size -> deopt). `bs_get_binary2`'s fail
label is added to `branch_target_labels` for the recursion depth-join analysis.

`tail_lens` now ADMITS (JIT-compiled) and is byte-identical to the interpreter
over the extract path, the empty subject, and the length-shortfall fail branch
(`tests/bitsyntax_equiv`, updated `expect_compiled` false -> true). Length-prefixed
binary parsing (TLV, protocol headers) runs native.

### Deferred: standalone bs_get_tail (needs the position-ops bundle)

`bs_get_tail` (the position-PRESERVING standalone tail bind, the HTTP/2 P0
semantics) was scoped alongside bs_get_binary2, but a probe of the OTP-29
codegen shows it NEVER appears alone: a failable sub-byte clause emits
`bs_get_position` -> `bs_match` -> `bs_set_position` -> `bs_get_tail` (the
save/restore of the match position). `bs_get_position` / `bs_set_position` are
NOT admitted, so any function carrying a standalone `bs_get_tail` is rejected on
those first -- admitting `bs_get_tail` alone would be unreachable, untested dead
code. It needs the trio (`bs_get_position` + `bs_set_position` + `bs_get_tail`)
admitted as a bundle. Recipe: two tiny context-op shims (get_position reads
`ctx.bit_pos()` -> boxes an int -> writes dst; set_position reads the saved int
-> `ctx.set_bit_pos()`), then `bs_get_tail` via the same
`into_repr_owned`-independent-context pattern the interpreter's `get_tail` uses.
Fixture: the `splitpair(<<_:4, T/binary>>) -> T` shape.

## Increment 1 (native per-field decode): analysis + honest defer

The target was `binary_parse` 17.66x -> single digits by lowering the `bs_match`
field decode to native loads/shifts instead of the per-field `shim_bs_match`
call. Grounding it in the real IR (dumped from the `jit_bitmatch` /
`subsys_binparse` fixtures) reshaped the problem:

- The hot `walk`/`sum32` shape (`<<F:32, Rest/binary>>`) is `bs_match
  [EnsureAtLeast{32,8}, Integer{32 -> X2}]` with **NO tail-build** -- `Rest` is
  just the match context threaded forward via `bs_start_match3 x -> x` (resume in
  place). So the per-field decode is only an ensure + an aligned integer extract
  + one fixnum write; there is no sub-binary allocation per field.
- Self-tail recursion compiles to an S3b loop **back-edge** (one Cranelift
  function), not a per-field re-entry. The context lives in a register threaded
  as a PHI across the back-edge; its `base`/`bit_len` are loop-invariant, only
  `bit_pos` advances.

So the decode itself is cheap to lower natively. The wall is the CONTEXT
BOUNDARY: the match-context bytes live behind an `Arc<[u8]>`, and getting the
byte pointer natively requires an `Arc::as_ptr` deref whose offset is std's
internal `ArcInner` layout -- NOT stable, and reckless to hardcode in Cranelift
IR (doubly so with the term-model change #40 in flight). So the byte pointer
MUST come from a safe Rust call, which means at least one C-ABI call per
`bs_match`. The residual analysis (`jit-bitsyntax-2026-07-11.md`) attributes the
18x to "the per-field `shim_bs_match` CALL itself" -- i.e. the fixed C-ABI
boundary cost. A safe native-decode-with-thin-borrow keeps that per-field call
(only thins its body), so it cannot reach single digits; only ELIMINATING the
per-field call does.

**Eliminating the call safely needs a structural piece, not a residual:** an
"unboxed match-context lattice" analogous to the fixnum `UnboxedLattice` --
borrow the context's `(base_ptr, bit_len)` ONCE at the S3b loop header (via one
safe shim), thread `bit_pos` as a loop-carried SSA value, decode each field
natively against the cached byte pointer, and re-box / commit the `bit_pos` only
at yield / deopt / loop-exit points (where the boxed context Term must stay in
sync for the interpreter). This is a feature-sized effort with the same
delicacy as the fixnum lattice (yield/deopt materialisation, GC-safepoint
correctness), not a compiler.rs residual. Deferred with this recipe rather than
shipping a fragile partial or hardcoding the Arc layout (ADR 0009: safe Rust is
the default; unsafe needs a feature gate + benchmark evidence).

Baseline for the follow-up: `binary_parse` 18.6x OTP (per
`jit-bitsyntax-2026-07-11.md`; the DREAM numerator 48.1B instructions is
boot-robust).

## No-regression on already-admitted compute rows (measured)

Combined over BOTH this lane's commits (W3b admission + bs_get_binary2), the
release binary before (main) vs after (HEAD), boot-subtracted `instructions:u`,
REPEAT=6, `dreamvm run` on the compiled fixtures:

| row | before net | after net | ratio |
|-----|-----------:|----------:|------:|
| fib(37)   | 2,808,604,479 | 2,808,700,573 | **1.0000** |
| mutual(40) | 12,330,997,551 | 12,331,011,646 | **1.0000** |
| sieve(5000) | 121,322,199 | 121,381,291 | 1.0005 |

fib / mutual are byte-identical; sieve's +0.05% is run-to-run noise on its small
121M boot-subtracted net. Boot itself is unchanged (90.711M -> 90.707M). Zero
regression: the increments only ADD admission arms / a shim reached exclusively
for the newly-admitted shapes, none of which these compute rows contain.

## Commits (branch agent-slot-3, not pushed)

1. `perf(jit): admit standalone bs_get_binary2 -- native length-prefixed sub-binary extract`
