# Recursion-admission W3: Y-register tuple ops + swap, 2026-07-11

Lane BW, increment 2 (#45). The corpus sizing (#31,
`admission-corpus-sizing-2026-07-10.md`) named the Y-register tuple ops as the
single highest-value next lever: the sole blocker on 189 body-recursive OTP
functions (`get_tuple_element` 111, `put_tuple2` 81, `swap` 10), the tuple analog
of the list saved-head cons that lane S already admitted. W3 admits them.

## Part (a) -- Y-register get_tuple_element / put_tuple2 / swap: DONE

The identical shim-spill mechanic `get_list`/`put_list` already ship:

- **get_tuple_element / put_tuple2**: a Y-register src / element decodes directly
  (`encode_process_operand` -> the shim's `decode_operand` reads a Y slot); a
  Y-register dst is built into a per-call-site scratch X slot then copied to its
  Y slot with `shim_move_x_y` (the same mechanic the BIF Y-dst path ships).
  Admitted in leaf, recursion, and process regions (the shared lowering handles
  all three). More permissive than `get_list`/`put_list`, which each widened only
  one direction -- W3 admits BOTH the Y src and the Y dst.
- **swap**: a Y operand routes through two scratch X slots (1019/1020) + the move
  shims, uniformly for X<->Y / Y<->X / Y<->Y (there is no `move_y_y`).

### Corpus unlock (static model, confirmed)

`docs/perf/rigs/admission_corpus_analyze.escript` updated to admit the Y operand
on those three opcodes, re-run over the 8-app OTP-29.0.1 corpus (stdlib, kernel,
compiler, ssl, public_key, syntax_tools, parsetools, runtime_tools):

| metric | pre-W3 | post-W3 |
|--------|-------:|--------:|
| accepted body-recursive | 209 | **389** |
| -- newly_accepted | 173 | 353 |
| rejected | 5,574 | 5,394 |
| `yreg` = sole blocker (% of rejected) | 79.4% | 47.5% |

**+180 functions (209 -> 389, an 86% jump)** -- nearly the corpus doc's predicted
189, confirming the sizing. The small shortfall is functions co-blocked by
`is_tuple`/`test_arity` on a Y operand (a Y-saved tuple destructured via a guard,
e.g. the `keywalk` shape), which stay rejected -- a separate, out-of-scope
blocker.

### Correctness

Real OTP-compiled shapes (`jit_ytuple` fixture), all now admit + byte-identical
to the interpreter (`tests/w3_ytuple`):
- `firstsum/1` -- `get_tuple_element` Y-src.
- `pairbuild/1` -- `put_tuple2` Y-source.
- `nest/1` -- `put_tuple2` Y-dest + Y-source.
Constructed-IR `w3_swap` covers X<->Y and Y<->Y swap. Full
`dreamvm-jit-cranelift` suite (162 tests) green both build configs; the pre-W3
`swap_with_y_reg_operand_deopts` test is retargeted to assert compilation now
succeeds.

### No-regression on already-admitted recursion rows (counters)

The widening only ADDS admission arms + the Y-dst lowering; for X-only functions
the generated code is byte-identical (the `encode_process_operand`/`encode_cmp_operand`
outputs are identical for X/literal operands, and the `move_x_y` is emitted only
`if dst is Y`). Proven, not assumed -- branch vs a rebuild of main `761ff12d`,
boot-subtracted `instructions:u`, REPEAT=6, +S1:

| row | branch | baseline | delta |
|-----|-------:|---------:|------:|
| fib(32) (non-tail recursion mode) | 0.3164B | 0.3164B | **+0.01%** |
| sieve(30000) (self-tail + call-out) | 1.8160B | 1.8159B | **+0.00%** |

Both within the ~0.02% `instructions:u` noise floor -> zero regression. `fib`
covers the recursion-mode member-call path a mutual recursion (ev/od) also takes,
which W3 does not touch, so mutual is covered transitively.

## Part (b) -- never-returning cross-module call-out (erlang:error/1, nif_error/1): DEFERRED

The corpus doc pairs W3(a) with a narrow follow-on: treat a never-returning
`call_ext` to `erlang:error/1` / `erlang:nif_error/1` as an admissible single-shot
call-out (it can only raise; the existing deopt/unwind handles the raise),
capturing ~170 compiler-generated `-lc$`/`-fun` helpers whose SOLE blocker is that
cold error tail. This is a separable `CallExt` admission + lowering feature (admit
a `CallExt`/`CallExtOnly` whose target is one of those two error BIFs; lower it
like an UNGUARDED `shim_bif1` that sets `JITFRAME_EXCEPTION` and routes to the
deopt/exception block -- `shim_bif2`/`shim_bif1` already implement exactly that
`Except` path). It is deferred rather than half-landed (the lane brief: do not
half-land). Recipe for the follow-up:
1. `unsupported_name`: admit `CallExt { module=erlang, function in {error,nif_error}, arity=1 }`
   / `CallExtOnly` likewise (a new `is_never_returning_error_call` predicate,
   analogous to `is_static_append_call_ext`).
2. Lowering: flush the lattice, `shim_bif1(error_bif, arg, guarded=0)` (the BIF
   only ever returns `Except`), then route to `deopt_block` (which returns
   `JITFRAME_EXCEPTION`, reclaimed at `execute_jit`). No fail label (the call
   never returns).
3. `branch_target_labels` / `recursion_terminates_block`: a never-returning
   call-out TERMINATES its block (like `Raise`).
4. Fixture: a `-lc$`-style helper with an `erlang:error(bad_generator)` tail, or a
   hand-written recursion whose base clause is `error(badarg)`.

## Commits (branch `agent-slot-3`, not pushed)

1. `perf(jit): recursion-admission W3 -- Y-register get_tuple_element / put_tuple2 / swap`
2. `test(perf): model W3 Y-register tuple/swap admission in the corpus analyzer`
